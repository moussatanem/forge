//! Golden fixtures shared with `packages/protocol-ts` (vitest decodes the same
//! files). Every fixture must decode into its typed form and re-encode to the
//! identical JSON value.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::BTreeSet;
use std::path::PathBuf;

use forge_protocol::agent::HarnessUnavailableData;
use forge_protocol::event::{EVENT_METHOD, Event, Topic};
use forge_protocol::frame::{Frame, FrameDecoder};
use forge_protocol::methods::{self, METHODS, Method};
use forge_protocol::rpc::{ErrorCode, RpcFailure, RpcNotification, RpcRequest, RpcSuccess};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::Value;

fn dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures")
}

fn load(name: &str) -> Value {
    let path = dir().join(format!("{name}.json"));
    let text = std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{path:?}: {e}"));
    serde_json::from_str(&text).unwrap_or_else(|e| panic!("{path:?}: {e}"))
}

/// Decode `value` as `T` and check it re-encodes identically.
fn roundtrip<T: Serialize + DeserializeOwned>(what: &str, value: &Value) -> T {
    let typed: T =
        serde_json::from_value(value.clone()).unwrap_or_else(|e| panic!("{what}: decode: {e}"));
    let back = serde_json::to_value(&typed).unwrap();
    assert_eq!(&back, value, "{what}: re-encoded value differs");
    typed
}

fn check_method<M: Method>(seen: &mut BTreeSet<String>) {
    let req_name = format!("{}.request", M::NAME);
    let req_value = load(&req_name);
    let req: RpcRequest = roundtrip(&req_name, &req_value);
    assert_eq!(req.method, M::NAME);
    let params = req.params.clone().unwrap_or(Value::Null);
    let typed = M::parse_params(req.params).unwrap_or_else(|e| panic!("{req_name}: {e}"));
    assert_eq!(serde_json::to_value(&typed).unwrap(), params, "{req_name}");

    let res_name = format!("{}.result", M::NAME);
    let res_value = load(&res_name);
    let res: RpcSuccess = roundtrip(&res_name, &res_value);
    assert_eq!(res.id, req.id, "{res_name}: id must match its request");
    let result = M::parse_result(res.result.clone()).unwrap_or_else(|e| panic!("{res_name}: {e}"));
    assert_eq!(
        serde_json::to_value(&result).unwrap(),
        res.result,
        "{res_name}"
    );

    seen.insert(req_name);
    seen.insert(res_name);
}

#[test]
fn method_fixtures_roundtrip() {
    let mut seen = BTreeSet::new();
    check_method::<methods::SystemHello>(&mut seen);
    check_method::<methods::SystemPing>(&mut seen);
    check_method::<methods::SessionCreate>(&mut seen);
    check_method::<methods::SessionList>(&mut seen);
    check_method::<methods::SessionAttach>(&mut seen);
    check_method::<methods::SessionDetach>(&mut seen);
    check_method::<methods::SessionResize>(&mut seen);
    check_method::<methods::SessionWrite>(&mut seen);
    check_method::<methods::SessionClose>(&mut seen);
    check_method::<methods::Subscribe>(&mut seen);
    check_method::<methods::Unsubscribe>(&mut seen);
    check_method::<methods::UiStateGet>(&mut seen);
    check_method::<methods::UiStateSet>(&mut seen);
    check_method::<methods::AgentHarnesses>(&mut seen);
    check_method::<methods::AgentCreate>(&mut seen);
    check_method::<methods::AgentList>(&mut seen);
    check_method::<methods::AgentGet>(&mut seen);
    check_method::<methods::AgentPrompt>(&mut seen);
    check_method::<methods::AgentCancel>(&mut seen);
    check_method::<methods::AgentStop>(&mut seen);
    check_method::<methods::AgentRemove>(&mut seen);
    check_method::<methods::InboxList>(&mut seen);
    check_method::<methods::InboxRespond>(&mut seen);
    check_method::<methods::WorkspaceDetect>(&mut seen);
    check_method::<methods::WorkspaceProjectsList>(&mut seen);
    check_method::<methods::WorkspaceProjectsAdd>(&mut seen);
    check_method::<methods::WorkspaceProjectsRemove>(&mut seen);
    check_method::<methods::WorkspaceWorktreesList>(&mut seen);
    check_method::<methods::WorkspaceWorktreesCreate>(&mut seen);
    check_method::<methods::WorkspaceWorktreesRemove>(&mut seen);
    check_method::<methods::WorkspaceDiff>(&mut seen);
    check_method::<methods::RecorderRuns>(&mut seen);
    check_method::<methods::RecorderSteps>(&mut seen);
    check_method::<methods::RecorderStep>(&mut seen);
    check_method::<methods::RecorderStepDiff>(&mut seen);
    check_method::<methods::RecorderRewindPreview>(&mut seen);
    check_method::<methods::RecorderRewind>(&mut seen);
    check_method::<methods::RecorderFork>(&mut seen);
    check_method::<methods::RecorderBlame>(&mut seen);
    check_method::<methods::RecorderExport>(&mut seen);
    check_method::<methods::RecorderGc>(&mut seen);
    for m in METHODS {
        assert!(seen.contains(&format!("{m}.request")), "{m} not covered");
    }
}

/// Extra request fixtures beyond the one pair per method.
const EXTRA_REQUESTS: &[&str] = &[
    "agent.create.custom.request",
    "session.create.workspace.request",
];

/// Decode an extra request fixture as method `M`'s params.
fn extra_request<M: Method>(name: &str) -> M::Params {
    let value = load(name);
    let req: RpcRequest = roundtrip(name, &value);
    assert_eq!(req.method, M::NAME, "{name}");
    let params = req.params.clone().unwrap_or(Value::Null);
    let p = M::parse_params(req.params).unwrap();
    assert_eq!(serde_json::to_value(&p).unwrap(), params, "{name}");
    p
}

#[test]
fn extra_request_fixtures_roundtrip() {
    let p = extra_request::<methods::AgentCreate>(EXTRA_REQUESTS[0]);
    assert_eq!(p.harness_id, "custom");
    assert_eq!(
        p.command.as_deref(),
        Some(&["my-agent".to_owned(), "--acp".to_owned()][..])
    );
    let p = extra_request::<methods::SessionCreate>(EXTRA_REQUESTS[1]);
    assert_eq!(p.cwd, None);
    assert_eq!(
        p.workspace.as_deref(),
        Some("/home/user/.local/share/forge/worktrees/3f2a9c1e/fix-login-01938c10")
    );
}

/// Every event kind; each has an `event.<kind>` fixture.
const EVENT_KINDS: &[(&str, Option<Topic>)] = &[
    ("sessionCreated", Some(Topic::Sessions)),
    ("sessionExited", Some(Topic::Sessions)),
    ("sessionClosed", Some(Topic::Sessions)),
    ("sessionTitleChanged", Some(Topic::Sessions)),
    ("sessionCwdChanged", Some(Topic::Sessions)),
    ("sessionDetached", Some(Topic::Sessions)),
    ("agentCreated", Some(Topic::Agents)),
    ("agentStatusChanged", Some(Topic::Agents)),
    ("agentUpdate", Some(Topic::Agents)),
    ("agentRemoved", Some(Topic::Agents)),
    ("inboxItemAdded", Some(Topic::Inbox)),
    ("inboxItemResolved", Some(Topic::Inbox)),
    ("projectAdded", Some(Topic::Workspace)),
    ("projectRemoved", Some(Topic::Workspace)),
    ("worktreeAdded", Some(Topic::Workspace)),
    ("worktreeUpdated", Some(Topic::Workspace)),
    ("worktreeRemoved", Some(Topic::Workspace)),
    ("recorderRunChanged", Some(Topic::Recorder)),
    ("recorderStepAdded", Some(Topic::Recorder)),
    ("recorderStepUpdated", Some(Topic::Recorder)),
    ("resync", None),
];

/// Every error fixture (`error.<name>`) with its code.
const ERROR_CASES: &[(&str, ErrorCode)] = &[
    ("parseError", ErrorCode::ParseError),
    ("unauthorized", ErrorCode::Unauthorized),
    ("incompatibleVersion", ErrorCode::IncompatibleVersion),
    ("sessionNotFound", ErrorCode::SessionNotFound),
    ("agentNotFound", ErrorCode::AgentNotFound),
    ("harnessUnavailable", ErrorCode::HarnessUnavailable),
    ("projectNotFound", ErrorCode::ProjectNotFound),
    ("worktreeNotFound", ErrorCode::WorktreeNotFound),
    ("worktreeBusy", ErrorCode::WorktreeBusy),
    ("notARepository", ErrorCode::NotARepository),
    ("runNotFound", ErrorCode::RunNotFound),
    ("stepNotFound", ErrorCode::StepNotFound),
    ("snapshotUnavailable", ErrorCode::SnapshotUnavailable),
    ("rewindConflict", ErrorCode::RewindConflict),
    ("recorderError", ErrorCode::RecorderError),
];

#[test]
fn event_fixtures_roundtrip() {
    for &(kind, topic) in EVENT_KINDS {
        let name = format!("event.{kind}");
        let value = load(&name);
        let note: RpcNotification = roundtrip(&name, &value);
        assert_eq!(note.method, EVENT_METHOD);
        let params = note.params.unwrap_or(Value::Null);
        let event: Event = roundtrip(&name, &params);
        assert_eq!(params["kind"], kind);
        assert_eq!(event.topic(), topic, "{name}");
    }
}

#[test]
fn error_fixtures_roundtrip() {
    for &(name, code) in ERROR_CASES {
        let name = format!("error.{name}");
        let value = load(&name);
        let failure: RpcFailure = roundtrip(&name, &value);
        assert_eq!(failure.error.error_code(), Some(code), "{name}");
    }
    // Typed `data` of the errors that define one.
    let value = load("error.harnessUnavailable");
    let failure: RpcFailure = serde_json::from_value(value).unwrap();
    let data = failure.error.data.unwrap();
    let typed: HarnessUnavailableData = roundtrip("error.harnessUnavailable data", &data);
    assert_eq!(typed.harness_id, "claude-acp");
    assert_eq!(typed.alternative.as_deref(), Some("claude-cli"));
}

#[test]
fn frame_vectors_decode_and_encode() {
    let value = load("frames");
    let frames = value["frames"].as_array().unwrap();
    assert!(!frames.is_empty());
    for f in frames {
        let name = f["name"].as_str().unwrap();
        let bytes = hex(f["hex"].as_str().unwrap());
        let mut dec = FrameDecoder::new();
        dec.extend(&bytes);
        let frame = dec.decode().unwrap().unwrap_or_else(|| panic!("{name}"));
        assert_eq!(dec.buffered(), 0, "{name}");
        let expected = match f["kind"].as_u64().unwrap() {
            0 => Frame::Rpc(f["text"].as_str().unwrap().to_owned()),
            k => {
                let channel = u32::try_from(f["channel"].as_u64().unwrap()).unwrap();
                let data = hex(f["dataHex"].as_str().unwrap());
                if k == 1 {
                    Frame::PtyOutput { channel, data }
                } else {
                    Frame::PtyInput { channel, data }
                }
            }
        };
        assert_eq!(frame, expected, "{name}");
        assert_eq!(expected.encode().unwrap(), bytes, "{name}");
    }
}

#[test]
fn every_fixture_file_is_checked() {
    let mut expected: BTreeSet<String> = BTreeSet::new();
    for m in METHODS {
        expected.insert(format!("{m}.request"));
        expected.insert(format!("{m}.result"));
    }
    for (kind, _) in EVENT_KINDS {
        expected.insert(format!("event.{kind}"));
    }
    for (name, _) in ERROR_CASES {
        expected.insert(format!("error.{name}"));
    }
    expected.insert("frames".to_owned());
    for name in EXTRA_REQUESTS {
        expected.insert((*name).to_owned());
    }
    let mut found = BTreeSet::new();
    for entry in std::fs::read_dir(dir()).unwrap() {
        let path = entry.unwrap().path();
        if path.extension().is_some_and(|e| e == "json") {
            found.insert(path.file_stem().unwrap().to_string_lossy().into_owned());
        }
    }
    assert_eq!(found, expected);
}

fn hex(s: &str) -> Vec<u8> {
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
        .collect()
}
