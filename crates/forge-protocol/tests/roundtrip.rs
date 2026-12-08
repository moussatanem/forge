//! Serde round-trips for types not fully covered by the golden fixtures.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use forge_protocol::event::{Event, Topic};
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
