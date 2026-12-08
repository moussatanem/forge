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
