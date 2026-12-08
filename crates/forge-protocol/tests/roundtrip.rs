//! Serde round-trips for types not fully covered by the golden fixtures.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use forge_protocol::agent::{AgentId, AgentLocation, AgentStopParams};
use forge_protocol::event::{Event, Topic};
use forge_protocol::inbox::{
    InboxItem, InboxItemId, InboxOutcome, InboxResolution, InboxResolvedBy,
};
use forge_protocol::rpc::{ErrorCode, RpcError, RpcNotification, RpcResponse, ServerMessage};
use forge_protocol::session::{SessionCloseParams, SessionId, SessionState};
use forge_protocol::system::DaemonReady;
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

fn rt<T: Serialize + DeserializeOwned + PartialEq + std::fmt::Debug>(v: &T) -> Value {
    let json = serde_json::to_value(v).unwrap();
    let back: T = serde_json::from_value(json.clone()).unwrap();
    assert_eq!(&back, v);
    json
}

#[test]
fn daemon_ready_line() {
    let ready = DaemonReady {
        event: "ready".into(),
        socket_path: "/run/user/1000/forge/forged.sock".into(),
        token_path: "/run/user/1000/forge/forged.token".into(),
        pid: 1234,
        protocol_version: 1,
        daemon_version: "0.0.0".into(),
    };
    let v = rt(&ready);
    assert_eq!(v["socketPath"], "/run/user/1000/forge/forged.sock");
    assert_eq!(v["protocolVersion"], 1);
}

#[test]
fn server_message_distinguishes_kinds() {
    let ok = ServerMessage::Response(RpcResponse::success(1.into(), json!({"a": 1})));
    let err = ServerMessage::Response(RpcResponse::failure(
        Some("x".to_owned().into()),
        RpcError::new(ErrorCode::SessionNotFound, "nope").with_data(json!({"id": "s"})),
    ));
    let note = ServerMessage::Notification(RpcNotification::new(
        "event",
        serde_json::to_value(Event::SessionClosed {
            id: SessionId("s".into()),
        })
        .unwrap(),
    ));
    for m in [ok, err, note] {
        rt(&m);
    }
}

#[test]
fn session_state_shapes() {
    assert_eq!(rt(&SessionState::Running), json!({"kind": "running"}));
    assert_eq!(rt(&SessionState::Ended), json!({"kind": "ended"}));
    assert_eq!(
        rt(&SessionState::Exited {
            code: Some(-1),
            signal: None
        }),
        json!({"kind": "exited", "code": -1})
    );
}

#[test]
fn close_force_defaults_false_and_topic_casing() {
    let p: SessionCloseParams = serde_json::from_value(json!({"id": "s"})).unwrap();
    assert!(!p.force);
    assert_eq!(rt(&Topic::Sessions), json!("sessions"));
    assert_eq!(rt(&SessionId("abc".into())), json!("abc"));
}

#[test]
fn agent_and_inbox_topics() {
    assert_eq!(rt(&Topic::Agents), json!("agents"));
    assert_eq!(rt(&Topic::Inbox), json!("inbox"));
    let e = Event::AgentRemoved {
        id: AgentId("a".into()),
    };
    assert_eq!(e.topic(), Some(Topic::Agents));
}

#[test]
fn inbox_resolved_is_flat_and_cancel_roundtrips() {
    let e = Event::InboxItemResolved {
        item_id: InboxItemId("i".into()),
        resolution: InboxResolution {
            outcome: InboxOutcome::Cancelled,
            by: InboxResolvedBy::Cancel,
        },
    };
    assert_eq!(
        rt(&e),
        json!({"kind": "inboxItemResolved", "itemId": "i",
            "outcome": {"kind": "cancelled"}, "by": "cancel"})
    );
    assert_eq!(e.topic(), Some(Topic::Inbox));
    // A missing `by` is rejected, not defaulted.
    assert!(
        serde_json::from_value::<Event>(json!({"kind": "inboxItemResolved", "itemId": "i",
            "outcome": {"kind": "cancelled"}}))
        .is_err()
    );
}

#[test]
fn agent_location_and_optional_flags() {
    assert_eq!(
        rt(&AgentLocation::Dir { path: "/p".into() }),
        json!({"kind": "dir", "path": "/p"})
    );
    let p: AgentStopParams = serde_json::from_value(json!({"id": "a"})).unwrap();
    assert_eq!(p.force, None);
    assert_eq!(rt(&p), json!({"id": "a"}));
    let p: InboxItem = serde_json::from_value(json!({
        "id": "i", "agentId": "a", "kind": "attention", "blockedSince": 1.5, "title": "t"
    }))
    .unwrap();
    assert!(p.options.is_empty());
}

#[test]
fn new_error_codes() {
    for (c, n) in [
        (ErrorCode::AgentNotFound, -32010),
        (ErrorCode::HarnessUnavailable, -32011),
        (ErrorCode::InvalidAgentState, -32012),
        (ErrorCode::GitError, -32013),
    ] {
        assert_eq!(c.code(), n);
        assert_eq!(ErrorCode::from_code(n), Some(c));
    }
}

#[test]
fn resync_has_no_topic_and_new_optionals_default() {
    let e = Event::Resync {
        topics: vec![Topic::Agents, Topic::Inbox],
    };
    assert_eq!(e.topic(), None);
    assert_eq!(
        rt(&e),
        json!({"kind": "resync", "topics": ["agents", "inbox"]})
    );
    // Optional fields added later stay absent on the wire when unset.
    let s: Event =
        serde_json::from_value(json!({"kind": "agentStatusChanged", "id": "a", "status": "idle"}))
            .unwrap();
    assert!(matches!(
        s,
        Event::AgentStatusChanged {
            last_error: None,
            ..
        }
    ));
    let p: forge_protocol::agent::AgentGetParams =
        serde_json::from_value(json!({"id": "a"})).unwrap();
    assert_eq!((p.since_seq, p.limit), (None, None));
}

#[test]
fn workspace_topic_codes_and_tags() {
    use forge_protocol::session::{SessionCreateParams, SessionInfo};
    use forge_protocol::workspace::{WorktreeEntry, WorktreeState};

    assert_eq!(rt(&Topic::Workspace), json!("workspace"));
    for (c, n) in [
        (ErrorCode::ProjectNotFound, -32014),
        (ErrorCode::WorktreeNotFound, -32015),
        (ErrorCode::WorktreeBusy, -32016),
        (ErrorCode::NotARepository, -32017),
    ] {
        assert_eq!(c.code(), n);
        assert!(ErrorCode::ALL.contains(&c));
        assert_eq!(ErrorCode::from_code(n), Some(c));
    }
    let e = Event::WorktreeRemoved {
        project: "/p".into(),
        path: "/w".into(),
    };
    assert_eq!(e.topic(), Some(Topic::Workspace));
    assert_eq!(
        rt(&e),
        json!({"kind": "worktreeRemoved", "project": "/p", "path": "/w"})
    );
    let wt = WorktreeEntry {
        project: "/p".into(),
        path: "/w".into(),
        branch: None,
        head: None,
        is_main: false,
        managed: true,
        base_ref: None,
        state: WorktreeState::Removing,
        op_id: None,
        error: None,
        changed_files: None,
        locked: None,
        prunable: None,
    };
    assert_eq!(
        rt(&wt),
        json!({"project": "/p", "path": "/w", "isMain": false, "managed": true,
            "state": "removing"})
    );
    // The workspace tag is optional and absent on the wire when unset.
    let p: SessionCreateParams =
        serde_json::from_value(json!({"size": {"cols": 80, "rows": 24}})).unwrap();
    assert_eq!(p.workspace, None);
    let s: SessionInfo = serde_json::from_value(json!({
        "id": "s", "title": "t", "size": {"cols": 80, "rows": 24},
        "state": {"kind": "running"}, "createdAtMs": 1.0
    }))
    .unwrap();
    assert_eq!(s.workspace, None);
    assert!(rt(&s).get("workspace").is_none());
}

#[test]
fn recorder_topic_codes_and_tags() {
    use forge_protocol::agent::{AgentInfo, ToolCallUpdate};
    use forge_protocol::recorder::{RunId, StepDetail, StepInfo, StepKind};

    assert_eq!(rt(&Topic::Recorder), json!("recorder"));
    for (c, n) in [
        (ErrorCode::RunNotFound, -32020),
        (ErrorCode::StepNotFound, -32021),
        (ErrorCode::SnapshotUnavailable, -32022),
        (ErrorCode::RewindConflict, -32023),
        (ErrorCode::RecorderError, -32024),
    ] {
        assert_eq!(c.code(), n);
        assert!(ErrorCode::ALL.contains(&c));
        assert_eq!(ErrorCode::from_code(n), Some(c));
    }
    let step = StepInfo {
        seq: 1,
        at: 1.5,
        end_at: None,
        kind: StepKind::Baseline,
        turn: 0,
        title: "Baseline".into(),
        detail: StepDetail::Baseline,
        snapshot: None,
        paths: vec![],
        attribution: None,
        covered_seqs: None,
        prompt_seq: None,
        truncated: None,
    };
    let e = Event::RecorderStepAdded {
        run_id: RunId("r".into()),
        step,
    };
    assert_eq!(e.topic(), Some(Topic::Recorder));
    assert_eq!(
        rt(&e),
        json!({"kind": "recorderStepAdded", "runId": "r", "step": {"seq": 1, "at": 1.5,
            "kind": "baseline", "turn": 0, "title": "Baseline",
            "detail": {"type": "baseline"}, "paths": []}})
    );
    // `runId` and `command` are optional and absent on the wire when unset.
    let a: AgentInfo = serde_json::from_value(json!({
        "id": "a", "name": "n", "harnessId": "demo", "status": "idle", "cwd": "/w",
        "capabilities": {"acp": false, "permissions": false, "structuredUpdates": false,
            "liveTerminal": false, "cancel": false, "loadSession": false, "resume": false,
            "mcpHttp": false, "mcpOverAcp": false, "usage": false, "cost": false,
            "contextWindow": false},
        "createdAt": 1.0
    }))
    .unwrap();
    assert_eq!(a.run_id, None);
    assert!(rt(&a).get("runId").is_none());
    let u: ToolCallUpdate = serde_json::from_value(json!({"toolCallId": "t"})).unwrap();
    assert_eq!(u.command, None);
    assert_eq!(rt(&u), json!({"toolCallId": "t"}));
}
