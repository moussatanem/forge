//! Pure mapping from ACP v1 schema types to forge protocol types.

use agent_client_protocol::v1::schema as acp;
use forge_protocol::agent::{
    AgentUpdate, Cost, FileDiff, PlanEntry, PlanEntryPriority, PlanEntryStatus, ToolCall,
    ToolCallLocation, ToolCallStatus, ToolCallUpdate, ToolContent, ToolKind, Usage,
};
use forge_protocol::inbox::{InboxOption, InboxOptionKind};

use crate::adapter::{PermReqId, PermissionPayload, PermissionToolCall};

/// Text of a content block; non-text blocks become a short placeholder.
pub(crate) fn block_text(b: &acp::ContentBlock) -> String {
    match b {
        acp::ContentBlock::Text(t) => t.text.clone(),
        acp::ContentBlock::Image(_) => "[image]".to_owned(),
        acp::ContentBlock::Audio(_) => "[audio]".to_owned(),
        acp::ContentBlock::ResourceLink(l) => format!("[link: {}]", l.uri),
        acp::ContentBlock::Resource(r) => match &r.resource {
            acp::EmbeddedResourceResource::TextResourceContents(t) => t.text.clone(),
            _ => "[resource]".to_owned(),
        },
        _ => "[unsupported content]".to_owned(),
    }
}

fn tool_kind(k: acp::ToolKind) -> ToolKind {
    match k {
        acp::ToolKind::Read => ToolKind::Read,
        acp::ToolKind::Edit => ToolKind::Edit,
        acp::ToolKind::Delete => ToolKind::Delete,
        acp::ToolKind::Move => ToolKind::Move,
        acp::ToolKind::Search => ToolKind::Search,
        acp::ToolKind::Execute => ToolKind::Execute,
        acp::ToolKind::Think => ToolKind::Think,
        acp::ToolKind::Fetch => ToolKind::Fetch,
        acp::ToolKind::SwitchMode => ToolKind::SwitchMode,
        _ => ToolKind::Other,
    }
}

fn tool_status(s: acp::ToolCallStatus) -> ToolCallStatus {
    match s {
        acp::ToolCallStatus::Pending => ToolCallStatus::Pending,
        acp::ToolCallStatus::InProgress => ToolCallStatus::InProgress,
        acp::ToolCallStatus::Completed => ToolCallStatus::Completed,
        // Failed, and any status a newer schema adds.
        _ => ToolCallStatus::Failed,
    }
}

fn location(l: &acp::ToolCallLocation) -> ToolCallLocation {
    ToolCallLocation {
        path: l.path.to_string_lossy().into_owned(),
        line: l.line,
    }
}

fn content(c: &acp::ToolCallContent) -> Option<ToolContent> {
    match c {
        acp::ToolCallContent::Content(c) => Some(ToolContent::Text {
            text: block_text(&c.content),
        }),
        acp::ToolCallContent::Diff(d) => Some(ToolContent::Diff(FileDiff {
            path: d.path.to_string_lossy().into_owned(),
            old_text: d.old_text.clone(),
            new_text: d.new_text.clone(),
        })),
        acp::ToolCallContent::Terminal(t) => Some(ToolContent::Text {
            text: format!("[terminal {}]", t.terminal_id.0),
        }),
        _ => None,
    }
}

fn contents(cs: &[acp::ToolCallContent]) -> Vec<ToolContent> {
    cs.iter().filter_map(content).collect()
}

fn plan_entry(e: &acp::PlanEntry) -> PlanEntry {
    PlanEntry {
        content: e.content.clone(),
        priority: match e.priority {
            acp::PlanEntryPriority::High => PlanEntryPriority::High,
            acp::PlanEntryPriority::Low => PlanEntryPriority::Low,
            _ => PlanEntryPriority::Medium,
        },
        status: match e.status {
            acp::PlanEntryStatus::InProgress => PlanEntryStatus::InProgress,
            acp::PlanEntryStatus::Completed => PlanEntryStatus::Completed,
            _ => PlanEntryStatus::Pending,
        },
    }
}

fn clamp_u32(v: u64) -> u32 {
    u32::try_from(v).unwrap_or(u32::MAX)
}

/// Command line of an execute-kind tool call, from its raw input
/// (`{"command": ...}`), for the recorder's `command` steps (D-059). Set on
/// a `tool_call` of kind execute, and on a `tool_call_update` that carries
/// raw input with a command and is not of another kind.
fn tool_command(u: &acp::SessionUpdate) -> Option<String> {
    match u {
        acp::SessionUpdate::ToolCall(t) if t.kind == acp::ToolKind::Execute => {
            command_of(t.raw_input.as_ref())
        }
        acp::SessionUpdate::ToolCallUpdate(t)
            if t.fields.kind.is_none_or(|k| k == acp::ToolKind::Execute) =>
        {
            command_of(t.fields.raw_input.as_ref())
        }
        _ => None,
    }
}

/// Maps one ACP `session/update` payload. Updates forge does not model yet
/// (modes, commands, session info, ...) return `None`.
pub(crate) fn map_update(u: &acp::SessionUpdate) -> Option<AgentUpdate> {
    Some(match u {
        acp::SessionUpdate::UserMessageChunk(c) => AgentUpdate::UserMessage {
            text: block_text(&c.content),
        },
        acp::SessionUpdate::AgentMessageChunk(c) => AgentUpdate::AgentMessageChunk {
            text: block_text(&c.content),
        },
        acp::SessionUpdate::AgentThoughtChunk(c) => AgentUpdate::ThoughtChunk {
            text: block_text(&c.content),
        },
        acp::SessionUpdate::ToolCall(t) => AgentUpdate::ToolCall(ToolCall {
            tool_call_id: t.tool_call_id.0.to_string(),
            title: t.title.clone(),
            tool_kind: tool_kind(t.kind),
            status: tool_status(t.status),
            locations: t.locations.iter().map(location).collect(),
            content: contents(&t.content),
            command: tool_command(u),
        }),
        acp::SessionUpdate::ToolCallUpdate(t) => AgentUpdate::ToolCallUpdate(ToolCallUpdate {
            tool_call_id: t.tool_call_id.0.to_string(),
            title: t.fields.title.clone(),
            tool_kind: t.fields.kind.map(tool_kind),
            status: t.fields.status.map(tool_status),
            locations: t
                .fields
                .locations
                .as_ref()
                .map(|l| l.iter().map(location).collect()),
            content: t.fields.content.as_deref().map(contents),
            command: tool_command(u),
        }),
        acp::SessionUpdate::Plan(p) => AgentUpdate::Plan {
            entries: p.entries.iter().map(plan_entry).collect(),
        },
        acp::SessionUpdate::UsageUpdate(u) => AgentUpdate::Usage(Usage {
            used: Some(clamp_u32(u.used)),
            size: Some(clamp_u32(u.size)),
            cost: u.cost.as_ref().map(|c| Cost {
                amount: c.amount,
                currency: c.currency.clone(),
            }),
        }),
        _ => return None,
    })
}

/// Best-effort command line from a tool call's raw input: `{"command": "..."}`
/// or `{"command": ["make", "test"]}`, the shapes ACP agents commonly use.
fn command_of(raw: Option<&serde_json::Value>) -> Option<String> {
    let cmd = raw?.get("command")?;
    if let Some(s) = cmd.as_str() {
        return Some(s.to_owned());
    }
    let parts: Option<Vec<&str>> = cmd.as_array()?.iter().map(|v| v.as_str()).collect();
    parts.map(|p| p.join(" "))
}

/// Writes `v` as canonical JSON: object keys sorted by their UTF-8 bytes,
/// no insignificant whitespace, strings and numbers as `serde_json` prints
/// them. Done by hand because `serde_json`'s `preserve_order` feature is on
/// in this workspace, so `Value` keeps the harness's key order.
fn write_canonical(v: &serde_json::Value, out: &mut String) {
    use serde_json::Value;
    match v {
        Value::Object(map) => {
            let mut entries: Vec<(&String, &Value)> = map.iter().collect();
            entries.sort_unstable_by(|a, b| a.0.as_bytes().cmp(b.0.as_bytes()));
            out.push('{');
            for (i, (k, val)) in entries.into_iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                // A string always serializes; the fallback is unreachable.
                out.push_str(&serde_json::to_string(k).unwrap_or_default());
                out.push(':');
                write_canonical(val, out);
            }
            out.push('}');
        }
        Value::Array(items) => {
            out.push('[');
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                write_canonical(item, out);
            }
            out.push(']');
        }
        // Scalars have a single compact form.
        scalar => out.push_str(&scalar.to_string()),
    }
}

/// Canonical JSON text of `v` (see [`write_canonical`]).
pub(crate) fn canonical_json(v: &serde_json::Value) -> String {
    let mut out = String::new();
    write_canonical(v, &mut out);
    out
}

/// Lowercase hex SHA-256 of the canonical JSON of a tool call's raw input.
pub(crate) fn input_digest(raw: &serde_json::Value) -> String {
    use sha2::{Digest, Sha256};
    let hash = Sha256::digest(canonical_json(raw).as_bytes());
    let mut hex = String::with_capacity(64);
    for b in hash.iter() {
        hex.push(char::from(HEX[usize::from(b >> 4)]));
        hex.push(char::from(HEX[usize::from(b & 0x0f)]));
    }
    hex
}

const HEX: &[u8; 16] = b"0123456789abcdef";

fn option_kind(k: acp::PermissionOptionKind) -> Option<InboxOptionKind> {
    Some(match k {
        acp::PermissionOptionKind::AllowOnce => InboxOptionKind::AllowOnce,
        acp::PermissionOptionKind::AllowAlways => InboxOptionKind::AllowAlways,
        acp::PermissionOptionKind::RejectOnce => InboxOptionKind::RejectOnce,
        acp::PermissionOptionKind::RejectAlways => InboxOptionKind::RejectAlways,
        _ => return None,
    })
}

/// Builds the harness-neutral payload for a permission request. Options of
/// unknown kinds are dropped (we cannot tell allow from reject).
pub(crate) fn permission_payload(
    req: &acp::RequestPermissionRequest,
    id: PermReqId,
) -> PermissionPayload {
    let f = &req.tool_call.fields;
    PermissionPayload {
        req: id,
        tool_call: PermissionToolCall {
            tool_call_id: req.tool_call.tool_call_id.0.to_string(),
            title: f.title.clone(),
            tool_kind: f.kind.map(tool_kind),
            command: command_of(f.raw_input.as_ref()),
            locations: f
                .locations
                .as_ref()
                .map(|l| l.iter().map(|l| location(l).path).collect())
                .unwrap_or_default(),
            content: f.content.as_deref().map(contents).unwrap_or_default(),
        },
        options: req
            .options
            .iter()
            .filter_map(|o| {
                Some(InboxOption {
                    option_id: o.option_id.0.to_string(),
                    name: o.name.clone(),
                    kind: option_kind(o.kind)?,
                })
            })
            .collect(),
        input_digest: f.raw_input.as_ref().map(input_digest),
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    /// The `command` of a mapped tool call or tool call update.
    fn command(v: serde_json::Value) -> Option<String> {
        match update(v)? {
            AgentUpdate::ToolCall(t) => t.command,
            AgentUpdate::ToolCallUpdate(t) => t.command,
            _ => None,
        }
    }

    #[test]
    fn execute_tool_calls_expose_their_command() {
        let u = update(json!({
            "sessionUpdate":"tool_call","toolCallId":"exec-1","title":"Run make test",
            "kind":"execute","status":"pending","rawInput":{"command":"make test"}
        }));
        let Some(AgentUpdate::ToolCall(t)) = u else {
            panic!("tool call expected: {u:?}");
        };
        assert_eq!(t.tool_kind, ToolKind::Execute);
        assert_eq!(t.command.as_deref(), Some("make test"));
        // Argument-vector form.
        assert_eq!(
            command(json!({
                "sessionUpdate":"tool_call","toolCallId":"exec-2","title":"Run",
                "kind":"execute","rawInput":{"command":["cargo","test","-q"]}
            }))
            .as_deref(),
            Some("cargo test -q")
        );
        // An update without a kind, carrying raw input.
        assert_eq!(
            command(json!({
                "sessionUpdate":"tool_call_update","toolCallId":"exec-2",
                "rawInput":{"command":"ls"}
            }))
            .as_deref(),
            Some("ls")
        );
        // Other kinds never yield a command, even with a `command` key.
        assert_eq!(
            command(json!({
                "sessionUpdate":"tool_call","toolCallId":"e","title":"Edit",
                "kind":"edit","rawInput":{"command":"not a shell command"}
            })),
            None
        );
        assert_eq!(
            command(json!({
                "sessionUpdate":"tool_call_update","toolCallId":"e","kind":"read",
                "rawInput":{"command":"x"}
            })),
            None
        );
        // Execute without raw input: no command.
        assert_eq!(
            command(json!({
                "sessionUpdate":"tool_call","toolCallId":"x","title":"Run","kind":"execute"
            })),
            None
        );
    }

    fn update(v: serde_json::Value) -> Option<AgentUpdate> {
        let n: acp::SessionNotification = serde_json::from_value(json!({
            "sessionId": "s",
            "update": v
        }))
        .unwrap();
        map_update(&n.update)
    }

    #[test]
    fn message_and_thought_chunks() {
        assert_eq!(
            update(
                json!({"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"hi"}})
            ),
            Some(AgentUpdate::AgentMessageChunk { text: "hi".into() })
        );
        assert_eq!(
            update(
                json!({"sessionUpdate":"agent_thought_chunk","content":{"type":"text","text":"hm"}})
            ),
            Some(AgentUpdate::ThoughtChunk { text: "hm".into() })
        );
        assert_eq!(
            update(
                json!({"sessionUpdate":"user_message_chunk","content":{"type":"image","data":"","mimeType":"image/png"}})
            ),
            Some(AgentUpdate::UserMessage {
                text: "[image]".into()
            })
        );
    }

    #[test]
    fn tool_call_with_diff() {
        let got = update(json!({
            "sessionUpdate":"tool_call","toolCallId":"edit-1","title":"Write DEMO.md",
            "kind":"edit","status":"in_progress",
            "locations":[{"path":"/w/DEMO.md","line":3}],
            "content":[{"type":"diff","path":"/w/DEMO.md","oldText":"a","newText":"b"},
                       {"type":"content","content":{"type":"text","text":"note"}}]
        }));
        assert_eq!(
            got,
            Some(AgentUpdate::ToolCall(ToolCall {
                tool_call_id: "edit-1".into(),
                title: "Write DEMO.md".into(),
                tool_kind: ToolKind::Edit,
                status: ToolCallStatus::InProgress,
                locations: vec![ToolCallLocation {
                    path: "/w/DEMO.md".into(),
                    line: Some(3)
                }],
                content: vec![
                    ToolContent::Diff(FileDiff {
                        path: "/w/DEMO.md".into(),
                        old_text: Some("a".into()),
                        new_text: "b".into()
                    }),
                    ToolContent::Text {
                        text: "note".into()
                    }
                ],
                command: None,
            }))
        );
    }

    #[test]
    fn tool_call_defaults_and_unknown_kind() {
        // Missing kind/status default to other/pending; an unknown kind is "other".
        let got = update(
            json!({"sessionUpdate":"tool_call","toolCallId":"t","title":"x","kind":"teleport"}),
        );
        let Some(AgentUpdate::ToolCall(t)) = got else {
            panic!("not a tool call: {got:?}");
        };
        assert_eq!(t.tool_kind, ToolKind::Other);
        assert_eq!(t.status, ToolCallStatus::Pending);
    }

    #[test]
    fn tool_call_update_keeps_absent_fields_absent() {
        let got =
            update(json!({"sessionUpdate":"tool_call_update","toolCallId":"t","status":"failed"}));
        assert_eq!(
            got,
            Some(AgentUpdate::ToolCallUpdate(ToolCallUpdate {
                tool_call_id: "t".into(),
                title: None,
                tool_kind: None,
                status: Some(ToolCallStatus::Failed),
                locations: None,
                content: None,
                command: None,
            }))
        );
    }

    #[test]
    fn plan_and_usage() {
        assert_eq!(
            update(json!({"sessionUpdate":"plan","entries":[
                {"content":"a","priority":"high","status":"completed"},
                {"content":"b","priority":"low","status":"in_progress"}]})),
            Some(AgentUpdate::Plan {
                entries: vec![
                    PlanEntry {
                        content: "a".into(),
                        priority: PlanEntryPriority::High,
                        status: PlanEntryStatus::Completed
                    },
                    PlanEntry {
                        content: "b".into(),
                        priority: PlanEntryPriority::Low,
                        status: PlanEntryStatus::InProgress
                    },
                ]
            })
        );
        assert_eq!(
            update(json!({"sessionUpdate":"usage_update","used":5000000000u64,"size":200000})),
            Some(AgentUpdate::Usage(Usage {
                used: Some(u32::MAX),
                size: Some(200_000),
                cost: None
            }))
        );
        assert_eq!(
            update(
                json!({"sessionUpdate":"usage_update","used":1,"size":2,"cost":{"amount":0.5,"currency":"USD"}})
            ),
            Some(AgentUpdate::Usage(Usage {
                used: Some(1),
                size: Some(2),
                cost: Some(Cost {
                    amount: 0.5,
                    currency: "USD".into()
                })
            }))
        );
    }

    #[test]
    fn unmodelled_updates_are_skipped() {
        assert_eq!(
            update(json!({"sessionUpdate":"current_mode_update","currentModeId":"ask"})),
            None
        );
    }

    #[test]
    fn permission_request_payload() {
        let req: acp::RequestPermissionRequest = serde_json::from_value(json!({
            "sessionId":"s",
            "toolCall":{"toolCallId":"exec-1","title":"Run `make test`","kind":"execute",
                        "status":"pending","rawInput":{"command":["make","test"]},
                        "locations":[{"path":"/w"}]},
            "options":[
                {"optionId":"a1","name":"Allow once","kind":"allow_once"},
                {"optionId":"a2","name":"Always","kind":"allow_always"},
                {"optionId":"r1","name":"Reject","kind":"reject_once"},
                {"optionId":"r2","name":"Never","kind":"reject_always"}]
        }))
        .unwrap();
        let p = permission_payload(&req, PermReqId(7));
        assert_eq!(p.req, PermReqId(7));
        assert_eq!(p.tool_call.tool_call_id, "exec-1");
        assert_eq!(p.tool_call.command.as_deref(), Some("make test"));
        assert_eq!(p.tool_call.tool_kind, Some(ToolKind::Execute));
        assert_eq!(p.tool_call.locations, vec!["/w".to_owned()]);
        let kinds: Vec<InboxOptionKind> = p.options.iter().map(|o| o.kind).collect();
        assert_eq!(
            kinds,
            [
                InboxOptionKind::AllowOnce,
                InboxOptionKind::AllowAlways,
                InboxOptionKind::RejectOnce,
                InboxOptionKind::RejectAlways
            ]
        );
    }

    #[test]
    fn canonical_json_sorts_keys_at_every_level() {
        let v: serde_json::Value =
            serde_json::from_str(r#"{"b":1,"a":{"z":[{"y":2,"x":"é\n"}],"c":null},"A":true}"#)
                .unwrap();
        assert_eq!(
            canonical_json(&v),
            r#"{"A":true,"a":{"c":null,"z":[{"x":"é\n","y":2}]},"b":1}"#
        );
        assert_eq!(canonical_json(&json!([3, 1.5, "s"])), r#"[3,1.5,"s"]"#);
    }

    #[test]
    fn input_digest_is_stable_across_key_order() {
        // `preserve_order` keeps parse order, so these two values differ in
        // iteration order but must hash the same.
        let a: serde_json::Value = serde_json::from_str(
            r#"{"command":["rm","-rf","b"],"cwd":"/w","env":{"A":"1","B":"2"}}"#,
        )
        .unwrap();
        let b: serde_json::Value = serde_json::from_str(
            r#"{ "env": {"B":"2", "A":"1"}, "cwd": "/w",
                 "command": ["rm", "-rf", "b"] }"#,
        )
        .unwrap();
        assert_eq!(input_digest(&a), input_digest(&b));
        assert_eq!(input_digest(&a).len(), 64);
        assert!(
            input_digest(&a)
                .chars()
                .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
        );
        // Any change to the arguments changes the digest; array order counts.
        let c = json!({"command":["rm","-rf","c"],"cwd":"/w","env":{"A":"1","B":"2"}});
        let d = json!({"command":["-rf","rm","b"],"cwd":"/w","env":{"A":"1","B":"2"}});
        assert_ne!(input_digest(&a), input_digest(&c));
        assert_ne!(input_digest(&a), input_digest(&d));
        // Pinned value: the digest must not drift between releases (stored
        // "always" rules depend on it). sha256 of `{"command":"ls"}`.
        assert_eq!(
            input_digest(&json!({"command": "ls"})),
            "4cf29611a66934862f29acfcc817e30b905c1ab73d5e65831413eb6b454d49db"
        );
    }

    #[test]
    fn permission_digest_present_only_with_raw_input() {
        let with: acp::RequestPermissionRequest = serde_json::from_value(json!({
            "sessionId":"s",
            "toolCall":{"toolCallId":"t","rawInput":{"b":1,"a":2}},
            "options":[{"optionId":"a1","name":"Allow","kind":"allow_once"}]
        }))
        .unwrap();
        let p = permission_payload(&with, PermReqId(1));
        assert_eq!(p.input_digest, Some(input_digest(&json!({"a":2,"b":1}))));
        let without: acp::RequestPermissionRequest = serde_json::from_value(json!({
            "sessionId":"s",
            "toolCall":{"toolCallId":"t"},
            "options":[{"optionId":"a1","name":"Allow","kind":"allow_once"}]
        }))
        .unwrap();
        assert_eq!(
            permission_payload(&without, PermReqId(2)).input_digest,
            None
        );
    }

    #[test]
    fn command_shapes() {
        assert_eq!(
            command_of(Some(&json!({"command":"ls -la"}))).as_deref(),
            Some("ls -la")
        );
        assert_eq!(command_of(Some(&json!({"cmd":"x"}))), None);
        assert_eq!(command_of(Some(&json!({"command":[1,2]}))), None);
        assert_eq!(command_of(None), None);
    }
}
