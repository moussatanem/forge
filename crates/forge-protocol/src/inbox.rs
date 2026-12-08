//! `inbox.*` methods: things agents are blocked on (permission requests and
//! prompts that need the user's attention), kept in daemon memory (D-042).

use serde::{Deserialize, Serialize};

use crate::agent::{AgentId, FileDiff, ToolKind};

/// Inbox item identifier: a UUIDv7 string.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(transparent)]
pub struct InboxItemId(pub String);

impl std::fmt::Display for InboxItemId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl From<&str> for InboxItemId {
    fn from(s: &str) -> Self {
        InboxItemId(s.to_owned())
    }
}

/// What an inbox item asks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub enum InboxKind {
    /// A structured permission request; answer with `inbox.respond`.
    Permission,
    /// A PTY agent appears to wait for an answer in its terminal; the user
    /// answers there (D-040). `inbox.respond` is refused for these.
    Attention,
}

/// Kind of a permission option offered by the harness (mirrors ACP
/// `PermissionOptionKind`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub enum InboxOptionKind {
    /// Allow this once.
    AllowOnce,
    /// Allow this and remember it.
    AllowAlways,
    /// Reject this once.
    RejectOnce,
    /// Reject this and remember it.
    RejectAlways,
}

/// A permission option offered by the harness.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct InboxOption {
    /// Id chosen by the harness.
    pub option_id: String,
    /// Label shown to the user.
    pub name: String,
    /// Kind.
    pub kind: InboxOptionKind,
}

/// The user's answer to a permission item. The daemon maps it onto the
/// harness's options: `allowAlways` also stores a daemon-side rule and answers
/// the harness with its allow-once option (D-042).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub enum InboxDecision {
    /// Allow this request.
    AllowOnce,
    /// Allow this and identical future requests from the same agent.
    AllowAlways,
    /// Reject this request.
    Reject,
}

/// A pending inbox item.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct InboxItem {
    /// Item id.
    pub id: InboxItemId,
    /// Agent that is blocked.
    pub agent_id: AgentId,
    /// What it asks for.
    pub kind: InboxKind,
    /// When the agent became blocked, milliseconds since the Unix epoch.
    pub blocked_since: f64,
    /// Human-readable summary.
    pub title: String,
    /// Harness tool call the request is about, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub tool_call_id: Option<String>,
    /// Category of the requested tool call.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub tool_kind: Option<ToolKind>,
    /// Command to be run, for `execute` requests.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub command: Option<String>,
    /// Paths the request touches.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub paths: Option<Vec<String>>,
    /// Proposed file change, for edit requests.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub diff: Option<FileDiff>,
    /// Options offered by the harness (empty for `attention` items). The
    /// daemon removes `allowAlways` options when it cannot key a rule on
    /// the request (no command, no paths, no input digest); `inbox.respond`
    /// then refuses `allowAlways` for the item.
    #[serde(default)]
    pub options: Vec<InboxOption>,
    /// For `attention` items: the last terminal lines around the detected
    /// prompt (ANSI-stripped), so the user sees the question without
    /// opening the terminal.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub excerpt: Option<String>,
    /// `true` when the daemon cut the item's content to
    /// [`UPDATE_MAX_TEXT_BYTES`](crate::agent::UPDATE_MAX_TEXT_BYTES): long
    /// strings end with a marker, and a diff that did not fit was dropped
    /// (`diff` absent although the harness sent one). Absent otherwise.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub truncated: Option<bool>,
}

/// How an item ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum InboxOutcome {
    /// Answered.
    Decision {
        /// The answer.
        decision: InboxDecision,
    },
    /// Withdrawn without an answer (turn cancelled, agent stopped or gone,
    /// attention prompt no longer shown).
    Cancelled,
}

/// Who resolved an item.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub enum InboxResolvedBy {
    /// The user, via `inbox.respond`.
    User,
    /// A stored `allowAlways` rule.
    Rule,
    /// A cancellation (turn cancel, stop, exit).
    Cancel,
}

/// How and by whom an item was resolved.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct InboxResolution {
    /// How it ended.
    pub outcome: InboxOutcome,
    /// Who ended it.
    pub by: InboxResolvedBy,
}

/// `inbox.respond` parameters.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct InboxRespondParams {
    /// Item to answer.
    pub item_id: InboxItemId,
    /// The answer.
    pub decision: InboxDecision,
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn resolution_shape() {
        let r = InboxResolution {
            outcome: InboxOutcome::Decision {
                decision: InboxDecision::AllowAlways,
            },
            by: InboxResolvedBy::User,
        };
        let v = serde_json::to_value(r).unwrap();
        assert_eq!(
            v,
            json!({"outcome":{"kind":"decision","decision":"allowAlways"},"by":"user"})
        );
        assert_eq!(serde_json::from_value::<InboxResolution>(v).unwrap(), r);
        assert_eq!(
            serde_json::to_value(InboxOutcome::Cancelled).unwrap(),
            json!({"kind":"cancelled"})
        );
    }
}
