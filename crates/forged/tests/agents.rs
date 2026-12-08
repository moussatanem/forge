//! End-to-end agent tests: the real `forged` binary on a temp runtime dir,
//! driving the real `forge-fake-agent` (Demo agent) over the socket.
//!
//! The fake agent binary is taken from `FORGE_FAKE_AGENT_BIN` when set,
//! otherwise built with `cargo build -p forge-fake-agent
//! --message-format=json` (cargo's own `CARGO_BIN_EXE_*` only covers this
//! package's binaries). The daemon gets `FORGE_FAKE_AGENT_ARGS=--speed 0` so
//! every scenario runs instantly and deterministically.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::OnceLock;
use std::time::Duration;

use forge_protocol::PROTOCOL_VERSION;
use forge_protocol::agent::{AgentStatus, AgentUpdate, ToolCallStatus, ToolContent, ToolKind};
use forge_protocol::event::{EVENT_METHOD, Event};
use forge_protocol::frame::{Frame, FrameDecoder};
use forge_protocol::inbox::{InboxDecision, InboxOutcome, InboxResolvedBy};
use forge_protocol::rpc::{ErrorCode, RpcError, ServerMessage};
use forge_protocol::system::DaemonReady;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;
use tokio::process::{Child, Command};

const TIMEOUT: Duration = Duration::from_secs(20);

/// Path of the fake agent binary, built once per test process.
fn fake_agent_bin() -> &'static Path {
    static BIN: OnceLock<PathBuf> = OnceLock::new();
    BIN.get_or_init(|| {
        if let Some(p) = std::env::var_os("FORGE_FAKE_AGENT_BIN").filter(|v| !v.is_empty()) {
            return PathBuf::from(p);
        }
        let cargo = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
        let out = std::process::Command::new(cargo)
            .args([
                "build",
                "-p",
                "forge-fake-agent",
                "--bin",
                "forge-fake-agent",
                "--message-format=json",
            ])
            .current_dir(env!("CARGO_MANIFEST_DIR"))
            .stderr(Stdio::inherit())
            .output()
            .expect("run cargo build");
        assert!(out.status.success(), "building forge-fake-agent failed");
        String::from_utf8_lossy(&out.stdout)
            .lines()
            .filter_map(|l| serde_json::from_str::<Value>(l).ok())
            .filter(|v| {
                v["reason"] == "compiler-artifact" && v["target"]["name"] == "forge-fake-agent"
            })
            .find_map(|v| v["executable"].as_str().map(PathBuf::from))
            .expect("cargo reported no forge-fake-agent executable")
    })
}

struct Daemon {
    child: Child,
    ready: DaemonReady,
    _dir: tempfile::TempDir,
}

impl Daemon {
    async fn start() -> Self {
        Self::start_with(None).await
    }

    /// `harness_path`: detection PATH (`FORGE_HARNESS_PATH`) instead of the
    /// minimal one, for tests that bring their own fake harnesses.
    async fn start_with(harness_path: Option<&Path>) -> Self {
        let bin = fake_agent_bin().to_path_buf();
        let dir = tempfile::Builder::new()
            .prefix("forged-agents")
            .tempdir()
            .unwrap();
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_forged"));
        common::isolate_path(&mut cmd, dir.path());
        if let Some(p) = harness_path {
            cmd.env("FORGE_HARNESS_PATH", p);
        }
        let mut child = common::tie_to_test(&mut cmd)
            .env("FORGE_RUNTIME_DIR", dir.path())
            .env_remove("FORGE_DATA_DIR")
            .env("FORGE_FAKE_AGENT_BIN", bin)
            .env("FORGE_FAKE_AGENT_ARGS", "--speed 0")
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let stdout = child.stdout.take().unwrap();
        let mut lines = BufReader::new(stdout).lines();
        let line = tokio::time::timeout(TIMEOUT, lines.next_line())
            .await
            .unwrap()
            .unwrap()
            .expect("forged printed no ready line");
        Self {
            ready: serde_json::from_str(&line).unwrap(),
            child,
            _dir: dir,
        }
    }

    async fn client(&self) -> Client {
        let token = std::fs::read_to_string(&self.ready.token_path).unwrap();
        let mut c = Client {
            stream: UnixStream::connect(&self.ready.socket_path).await.unwrap(),
            decoder: FrameDecoder::new(),
            next_id: 1,
            events: Vec::new(),
            seen: Vec::new(),
        };
        c.call(
            "system.hello",
            json!({"protocolVersion": PROTOCOL_VERSION, "client": {"name": "agents-test", "version": "0"}, "token": token}),
        )
        .await
        .unwrap();
        c.call("subscribe", json!({"topics": ["agents", "inbox"]}))
            .await
            .unwrap();
        c
    }

    async fn stop(mut self) {
        let pid = self.child.id().unwrap();
        let _ = std::process::Command::new("kill")
            .arg("-TERM")
            .arg(pid.to_string())
            .status();
        let status = tokio::time::timeout(TIMEOUT, self.child.wait())
            .await
            .unwrap()
            .unwrap();
        assert!(status.success(), "forged exited with {status}");
    }
}

impl Drop for Daemon {
    fn drop(&mut self) {
        common::reap(&mut self.child);
    }
}

struct Client {
    stream: UnixStream,
    decoder: FrameDecoder,
    next_id: i64,
    /// Events not yet consumed by `wait_event`.
    events: Vec<Event>,
    /// Every event received, in order.
    seen: Vec<Event>,
}

impl Client {
    async fn pump(&mut self) -> Option<ServerMessage> {
        loop {
            if let Some(frame) = self.decoder.decode().unwrap() {
                let Frame::Rpc(text) = frame else {
                    panic!("unexpected binary frame")
                };
                let msg: ServerMessage = serde_json::from_str(&text).unwrap();
                if let ServerMessage::Notification(n) = &msg {
                    assert_eq!(n.method, EVENT_METHOD);
                    let ev: Event = serde_json::from_value(n.params.clone().unwrap()).unwrap();
                    self.events.push(ev.clone());
                    self.seen.push(ev);
                    return None;
                }
                return Some(msg);
            }
            let mut buf = vec![0u8; 64 * 1024];
            let n = tokio::time::timeout(TIMEOUT, self.stream.read(&mut buf))
                .await
                .expect("timed out waiting for the daemon")
                .unwrap();
            assert!(n > 0, "daemon closed the connection");
            self.decoder.extend(&buf[..n]);
        }
    }

    async fn call(&mut self, method: &str, params: Value) -> Result<Value, RpcError> {
        let id = self.next_id;
        self.next_id += 1;
        let req = json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params});
        let bytes = Frame::Rpc(req.to_string()).encode().unwrap();
        self.stream.write_all(&bytes).await.unwrap();
        loop {
            if let Some(ServerMessage::Response(r)) = self.pump().await {
                let r = serde_json::to_value(r).unwrap();
                assert_eq!(r["id"], json!(id));
                if let Some(e) = r.get("error") {
                    return Err(serde_json::from_value(e.clone()).unwrap());
                }
                return Ok(r["result"].clone());
            }
        }
    }

    async fn wait_event(&mut self, pred: impl Fn(&Event) -> bool) -> Event {
        loop {
            if let Some(pos) = self.events.iter().position(&pred) {
                // Consume everything up to the match so later waits look
                // only at newer events.
                let ev = self.events.remove(pos);
                self.events.drain(..pos);
                return ev;
            }
            assert!(self.pump().await.is_none(), "unexpected response");
        }
    }

    async fn wait_status(&mut self, id: &str, want: AgentStatus) {
        self.wait_event(|e| {
            matches!(e, Event::AgentStatusChanged { id: i, status, .. } if i.0 == id && *status == want)
        })
        .await;
    }

    /// Waits for the next inbox item of agent `id`; returns its id.
    async fn wait_item(&mut self, id: &str) -> String {
        match self
            .wait_event(|e| matches!(e, Event::InboxItemAdded { item } if item.agent_id.0 == id))
            .await
        {
            Event::InboxItemAdded { item } => item.id.0,
            _ => unreachable!(),
        }
    }

    /// Creates a Demo agent in `dir` and waits until it is idle.
    async fn create_demo(&mut self, dir: &Path) -> String {
        let info = self
            .call(
                "agent.create",
                json!({"harnessId": "demo", "location": {"kind": "dir", "path": dir}}),
            )
            .await
            .unwrap();
        assert_eq!(info["status"], "starting");
        assert_eq!(info["harnessId"], "demo");
        let id = info["id"].as_str().unwrap().to_owned();
        self.wait_status(&id, AgentStatus::Idle).await;
        id
    }

    async fn prompt(&mut self, id: &str, text: &str) {
        self.call("agent.prompt", json!({"id": id, "text": text}))
            .await
            .unwrap();
    }

    async fn respond(&mut self, item: &str, decision: &str) -> Result<Value, RpcError> {
        self.call(
            "inbox.respond",
            json!({"itemId": item, "decision": decision}),
        )
        .await
    }

    /// Updates of agent `id` seen so far, in order.
    fn updates(&self, id: &str) -> Vec<(u32, AgentUpdate)> {
        self.seen
            .iter()
            .filter_map(|e| match e {
                Event::AgentUpdate {
                    id: i, seq, update, ..
                } if i.0 == id => Some((*seq, update.clone())),
                _ => None,
            })
            .collect()
    }
}

fn code(r: Result<Value, RpcError>) -> Option<ErrorCode> {
    r.unwrap_err().error_code()
}

fn workdir() -> tempfile::TempDir {
    let dir = tempfile::Builder::new()
        .prefix("forge-agent-work")
        .tempdir()
        .unwrap();
    std::fs::write(dir.path().join("README.md"), "# scratch\n").unwrap();
    dir
}

fn resolution(e: &Event) -> Option<(&str, InboxOutcome, InboxResolvedBy)> {
    match e {
        Event::InboxItemResolved {
            item_id,
            resolution,
        } => Some((item_id.0.as_str(), resolution.outcome, resolution.by)),
        _ => None,
    }
}

#[tokio::test]
async fn demo_turn_allow_once() {
    let d = Daemon::start().await;
    let mut c = d.client().await;
    let harnesses = c.call("agent.harnesses", json!({})).await.unwrap();
    let list = harnesses.as_array().unwrap();
    let demo = list.iter().find(|h| h["id"] == "demo").unwrap();
    assert_eq!(demo["available"], true);
    assert_eq!(demo["kind"], "demo");
    assert!(
        list.iter()
            .filter(|h| h["available"] == false)
            .all(|h| h["missingReason"].is_string())
    );
    // A refresh re-runs detection and lists the same harnesses.
    let again = c
        .call("agent.harnesses", json!({"refresh": true}))
        .await
        .unwrap();
    assert_eq!(again.as_array().unwrap().len(), list.len());

    let work = workdir();
    let id = c.create_demo(work.path()).await;
    c.prompt(&id, "demo").await;
    let item = c.wait_item(&id).await;
    c.wait_status(&id, AgentStatus::WaitingApproval).await;

    // Before the approval: plan, chunks, read and edit tool calls, DEMO.md.
    let demo_md = std::fs::read_to_string(work.path().join("DEMO.md")).unwrap();
    assert!(demo_md.contains("Demo agent"));
    let ups = c.updates(&id);
    let seqs: Vec<u32> = ups.iter().map(|(s, _)| *s).collect();
    assert_eq!(seqs, (1..=seqs.len() as u32).collect::<Vec<_>>());
    let pos = |f: &dyn Fn(&AgentUpdate) -> bool| ups.iter().position(|(_, u)| f(u));
    let user = pos(&|u| matches!(u, AgentUpdate::UserMessage { text } if text == "demo")).unwrap();
    let plan = pos(&|u| matches!(u, AgentUpdate::Plan { entries } if entries.len() == 3)).unwrap();
    let chunk = pos(&|u| matches!(u, AgentUpdate::AgentMessageChunk { .. })).unwrap();
    let read =
        pos(&|u| matches!(u, AgentUpdate::ToolCall(t) if t.tool_kind == ToolKind::Read)).unwrap();
    let edit =
        pos(&|u| matches!(u, AgentUpdate::ToolCall(t) if t.tool_kind == ToolKind::Edit)).unwrap();
    let diff = pos(&|u| {
        matches!(u, AgentUpdate::ToolCallUpdate(t) if t.content.as_ref().is_some_and(|c|
            c.iter().any(|c| matches!(c, ToolContent::Diff(d) if d.path.ends_with("DEMO.md")))))
    })
    .unwrap();
    assert!(user < plan && plan < chunk && chunk < read && read < edit && edit < diff);

    let items = c.call("inbox.list", json!({})).await.unwrap();
    assert_eq!(items.as_array().unwrap().len(), 1);
    assert_eq!(items[0]["id"], item.as_str());
    assert_eq!(items[0]["kind"], "permission");
    assert_eq!(items[0]["toolKind"], "execute");
    assert_eq!(items[0]["command"], "make test");

    c.respond(&item, "allowOnce").await.unwrap();
    let r = c
        .wait_event(|e| resolution(e).is_some_and(|(i, ..)| i == item))
        .await;
    assert_eq!(
        resolution(&r).unwrap().1,
        InboxOutcome::Decision {
            decision: InboxDecision::AllowOnce
        }
    );
    assert_eq!(resolution(&r).unwrap().2, InboxResolvedBy::User);
    c.wait_status(&id, AgentStatus::Idle).await;
    let ups = c.updates(&id);
    assert!(
        ups.iter()
            .any(|(_, u)| matches!(u, AgentUpdate::ToolCallUpdate(t)
        if t.tool_call_id == "exec-1" && t.status == Some(ToolCallStatus::Completed)))
    );
    assert!(ups.iter().any(|(_, u)| matches!(u, AgentUpdate::Usage(_))));

    // agent.get returns the same transcript; sinceSeq filters it.
    let got = c.call("agent.get", json!({"id": id})).await.unwrap();
    assert_eq!(got["info"]["status"], "idle");
    let n = got["updates"].as_array().unwrap().len();
    assert!(n >= ups.len());
    let tail = c
        .call("agent.get", json!({"id": id, "sinceSeq": 2}))
        .await
        .unwrap();
    assert_eq!(tail["updates"][0]["seq"], 3);
    assert_eq!(got["more"], false);
    assert_eq!(got["nextSeq"], got["updates"][n - 1]["seq"]);
    // Paged with a small limit: the same updates, in order.
    let mut paged = Vec::new();
    let mut since = 0;
    loop {
        let page = c
            .call(
                "agent.get",
                json!({"id": id, "sinceSeq": since, "limit": 2}),
            )
            .await
            .unwrap();
        let ups = page["updates"].as_array().unwrap();
        assert!(ups.len() <= 2);
        paged.extend(ups.iter().cloned());
        since = page["nextSeq"].as_u64().unwrap();
        if page["more"] == false {
            break;
        }
    }
    assert_eq!(&paged, got["updates"].as_array().unwrap());
    assert!(c.call("inbox.list", json!({})).await.unwrap() == json!([]));

    // Stop and remove.
    c.call("agent.stop", json!({"id": id})).await.unwrap();
    c.wait_status(&id, AgentStatus::Done).await;
    c.call("agent.remove", json!({"id": id})).await.unwrap();
    c.wait_event(|e| matches!(e, Event::AgentRemoved { id: i } if i.0 == id))
        .await;
    assert_eq!(c.call("agent.list", json!({})).await.unwrap(), json!([]));
    d.stop().await;
}

#[tokio::test]
async fn demo_turn_reject() {
    let d = Daemon::start().await;
    let mut c = d.client().await;
    let work = workdir();
    let id = c.create_demo(work.path()).await;
    c.prompt(&id, "demo").await;
    let item = c.wait_item(&id).await;
    c.respond(&item, "reject").await.unwrap();
    c.wait_status(&id, AgentStatus::Idle).await;
    assert!(
        c.updates(&id)
            .iter()
            .any(|(_, u)| matches!(u, AgentUpdate::ToolCallUpdate(t)
        if t.tool_call_id == "exec-1" && t.status == Some(ToolCallStatus::Failed)))
    );
    // The answered item is gone.
    assert_eq!(
        code(c.respond(&item, "allowOnce").await),
        Some(ErrorCode::InvalidAgentState)
    );
    d.stop().await;
}

#[tokio::test]
async fn allow_always_answers_identical_requests() {
    let d = Daemon::start().await;
    let mut c = d.client().await;
    let work = workdir();
    let id = c.create_demo(work.path()).await;
    c.prompt(&id, "permission").await;
    let item = c.wait_item(&id).await;
    c.respond(&item, "allowAlways").await.unwrap();
    c.wait_status(&id, AgentStatus::Idle).await;

    c.prompt(&id, "permission").await;
    let second = c.wait_item(&id).await;
    let r = c
        .wait_event(|e| resolution(e).is_some_and(|(i, ..)| i == second))
        .await;
    assert_eq!(resolution(&r).unwrap().2, InboxResolvedBy::Rule);
    c.wait_status(&id, AgentStatus::Idle).await;
    assert_eq!(c.call("inbox.list", json!({})).await.unwrap(), json!([]));
    assert!(
        c.updates(&id)
            .iter()
            .filter(|(_, u)| matches!(u, AgentUpdate::AgentMessageChunk { text } if text.contains("granted")))
            .count()
            == 2
    );
    // Never shown as waiting for approval during the second turn.
    let last_user = c
        .seen
        .iter()
        .rposition(|e| {
            matches!(
                e,
                Event::AgentUpdate {
                    update: AgentUpdate::UserMessage { .. },
                    ..
                }
            )
        })
        .unwrap();
    assert!(!c.seen[last_user..].iter().any(|e| matches!(
        e,
        Event::AgentStatusChanged {
            status: AgentStatus::WaitingApproval,
            ..
        }
    )));
    d.stop().await;
}

#[tokio::test]
async fn cancel_resolves_pending_item() {
    let d = Daemon::start().await;
    let mut c = d.client().await;
    let work = workdir();
    let id = c.create_demo(work.path()).await;
    // Cancelling an idle agent is refused.
    assert_eq!(
        code(c.call("agent.cancel", json!({"id": id})).await),
        Some(ErrorCode::InvalidAgentState)
    );
    c.prompt(&id, "demo").await;
    let item = c.wait_item(&id).await;
    c.call("agent.cancel", json!({"id": id})).await.unwrap();
    let r = c
        .wait_event(|e| resolution(e).is_some_and(|(i, ..)| i == item))
        .await;
    assert_eq!(
        resolution(&r).map(|(_, o, b)| (o, b)),
        Some((InboxOutcome::Cancelled, InboxResolvedBy::Cancel))
    );
    c.wait_status(&id, AgentStatus::Idle).await;
    assert_eq!(c.call("inbox.list", json!({})).await.unwrap(), json!([]));
    assert_eq!(
        code(c.respond(&item, "allowOnce").await),
        Some(ErrorCode::InvalidAgentState)
    );
    // The agent takes the next prompt.
    c.prompt(&id, "permission").await;
    let item = c.wait_item(&id).await;
    c.respond(&item, "allowOnce").await.unwrap();
    c.wait_status(&id, AgentStatus::Idle).await;
    d.stop().await;
}

#[tokio::test]
async fn two_agents_at_once() {
    let d = Daemon::start().await;
    let mut c = d.client().await;
    let (w1, w2) = (workdir(), workdir());
    let a = c.create_demo(w1.path()).await;
    let b = c.create_demo(w2.path()).await;
    c.prompt(&a, "permission").await;
    let ia = c.wait_item(&a).await;
    c.prompt(&b, "permission").await;
    let ib = c.wait_item(&b).await;
    let items = c.call("inbox.list", json!({})).await.unwrap();
    let ids: Vec<&str> = items
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["id"].as_str().unwrap())
        .collect();
    assert_eq!(ids, [ia.as_str(), ib.as_str()], "sorted by blockedSince");
    let list = c.call("agent.list", json!({})).await.unwrap();
    assert_eq!(list.as_array().unwrap().len(), 2);
    assert_eq!(list[0]["id"], a.as_str());

    // Answer b first; a stays blocked.
    c.respond(&ib, "allowOnce").await.unwrap();
    c.wait_status(&b, AgentStatus::Idle).await;
    let got = c.call("agent.get", json!({"id": a})).await.unwrap();
    assert_eq!(got["info"]["status"], "waitingApproval");
    c.respond(&ia, "reject").await.unwrap();
    c.wait_status(&a, AgentStatus::Idle).await;
    d.stop().await;
}

#[tokio::test]
async fn agent_survives_client_disconnect() {
    let d = Daemon::start().await;
    let work = workdir();
    let id = {
        let mut c = d.client().await;
        let id = c.create_demo(work.path()).await;
        c.prompt(&id, "demo").await;
        c.wait_item(&id).await;
        id
        // Connection dropped here.
    };
    let mut c = d.client().await;
    let list = c.call("agent.list", json!({})).await.unwrap();
    assert_eq!(list[0]["id"], id.as_str());
    assert_eq!(list[0]["status"], "waitingApproval");
    let got = c.call("agent.get", json!({"id": id})).await.unwrap();
    assert!(got["updates"].as_array().unwrap().len() > 5);
    let items = c.call("inbox.list", json!({})).await.unwrap();
    let item = items[0]["id"].as_str().unwrap().to_owned();
    c.respond(&item, "allowOnce").await.unwrap();
    c.wait_status(&id, AgentStatus::Idle).await;
    // Shutdown stops the running agent and still exits cleanly.
    d.stop().await;
}

#[tokio::test]
async fn limits_and_errors() {
    let d = Daemon::start().await;
    let mut c = d.client().await;
    let work = workdir();
    let big = "x".repeat(256 * 1024 + 1);
    assert_eq!(
        code(
            c.call(
                "agent.create",
                json!({"harnessId": "demo", "location": {"kind": "dir", "path": work.path()}, "prompt": big}),
            )
            .await
        ),
        Some(ErrorCode::LimitExceeded)
    );
    assert_eq!(
        code(
            c.call(
                "agent.create",
                json!({"harnessId": "demo", "location": {"kind": "worktree", "repo": work.path()}}),
            )
            .await
        ),
        Some(ErrorCode::GitError)
    );
    // Only an unknown id here: installed harnesses (terminal presets
    // included) must never be launched by tests.
    for harness in ["no-such-harness"] {
        let e = c
            .call(
                "agent.create",
                json!({"harnessId": harness, "location": {"kind": "dir", "path": work.path()}}),
            )
            .await
            .unwrap_err();
        assert_eq!(
            e.error_code(),
            Some(ErrorCode::HarnessUnavailable),
            "{harness}"
        );
        assert_eq!(e.data.unwrap()["harnessId"], harness);
    }
    assert_eq!(
        code(
            c.call(
                "agent.create",
                json!({"harnessId": "demo", "location": {"kind": "dir", "path": work.path().join("missing")}}),
            )
            .await
        ),
        Some(ErrorCode::InvalidParams)
    );
    assert_eq!(
        code(c.call("agent.get", json!({"id": "nope"})).await),
        Some(ErrorCode::AgentNotFound)
    );
    assert_eq!(
        code(c.respond("nope", "allowOnce").await),
        Some(ErrorCode::InvalidAgentState)
    );

    // A first prompt given at creation runs once the agent is ready.
    let info = c
        .call(
            "agent.create",
            json!({"harnessId": "demo", "name": "first", "location": {"kind": "dir", "path": work.path()}, "prompt": "permission"}),
        )
        .await
        .unwrap();
    assert_eq!(info["name"], "first");
    let id = info["id"].as_str().unwrap().to_owned();
    let item = c.wait_item(&id).await;
    assert_eq!(
        code(c.call("agent.prompt", json!({"id": id, "text": big})).await),
        Some(ErrorCode::LimitExceeded)
    );
    // Prompting while a turn waits for approval is refused.
    assert_eq!(
        code(
            c.call("agent.prompt", json!({"id": id, "text": "again"}))
                .await
        ),
        Some(ErrorCode::InvalidAgentState)
    );
    // Stopping resolves the pending item and leaves the agent listed as done.
    c.call("agent.stop", json!({"id": id, "force": true}))
        .await
        .unwrap();
    let r = c
        .wait_event(|e| resolution(e).is_some_and(|(i, ..)| i == item))
        .await;
    assert_eq!(resolution(&r).unwrap().1, InboxOutcome::Cancelled);
    c.wait_status(&id, AgentStatus::Done).await;
    assert_eq!(
        code(c.call("agent.prompt", json!({"id": id, "text": "x"})).await),
        Some(ErrorCode::InvalidAgentState)
    );
    c.call("agent.stop", json!({"id": id})).await.unwrap();
    d.stop().await;
}

// ---------------------------------------------------------------------------
// Worktrees and filesChanged (temp-dir repositories only)
// ---------------------------------------------------------------------------

/// Runs git for test setup: fixed identity, no user or system config.
fn git(dir: &Path, args: &[&str]) -> String {
    let out = std::process::Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_AUTHOR_NAME", "t")
        .env("GIT_AUTHOR_EMAIL", "t@example.invalid")
        .env("GIT_COMMITTER_NAME", "t")
        .env("GIT_COMMITTER_EMAIL", "t@example.invalid")
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).into_owned()
}

/// A temp dir holding `repo/` (one commit on `main`). Returns the dir and
/// the canonical repo path.
fn temp_repo() -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::Builder::new()
        .prefix("forge-agent-repo")
        .tempdir()
        .unwrap();
    let repo = dir.path().join("repo");
    std::fs::create_dir(&repo).unwrap();
    git(&repo, &["init", "-q", "-b", "main"]);
    std::fs::write(repo.join("README.md"), "# repo\n").unwrap();
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-q", "-m", "init"]);
    let canon = std::fs::canonicalize(&repo).unwrap();
    (dir, canon)
}

impl Client {
    /// Waits for a `filesChanged` of agent `id` containing `path`; returns
    /// the snapshot.
    async fn wait_files(&mut self, id: &str, path: &Path) -> Vec<String> {
        let want = path.display().to_string();
        match self
            .wait_event(|e| {
                matches!(e, Event::AgentUpdate { id: i, update: AgentUpdate::FilesChanged { paths }, .. }
                    if i.0 == id && paths.contains(&want))
            })
            .await
        {
            Event::AgentUpdate {
                update: AgentUpdate::FilesChanged { paths },
                ..
            } => paths,
            _ => unreachable!(),
        }
    }

    /// Runs one Demo turn: prompt, the DEMO.md snapshot shows up *before*
    /// the approval, approve, idle. Returns the snapshot.
    async fn demo_turn(&mut self, id: &str, cwd: &Path) -> Vec<String> {
        self.prompt(id, "demo").await;
        let files = self.wait_files(id, &cwd.join("DEMO.md")).await;
        let item = self.wait_item(id).await;
        self.respond(&item, "allowOnce").await.unwrap();
        self.wait_status(id, AgentStatus::Idle).await;
        files
    }
}

#[tokio::test]
async fn worktree_agent_files_changed_and_remove() {
    let d = Daemon::start().await;
    let mut c = d.client().await;
    let (_tmp, repo) = temp_repo();

    let info = c
        .call(
            "agent.create",
            json!({"harnessId": "demo", "name": "Fix the Bug!", "location": {"kind": "worktree", "repo": repo}}),
        )
        .await
        .unwrap();
    let id = info["id"].as_str().unwrap().to_owned();
    let wt = PathBuf::from(info["worktree"]["path"].as_str().unwrap());
    let branch = info["worktree"]["branch"].as_str().unwrap().to_owned();
    assert_eq!(info["worktree"]["repo"], json!(repo));
    assert_eq!(info["cwd"], json!(wt));
    // <data>/worktrees/<repo-hash>/<short>, data under the runtime dir.
    let data = std::fs::canonicalize(d._dir.path())
        .unwrap()
        .join("data/worktrees");
    assert!(
        wt.starts_with(&data),
        "{} not under {}",
        wt.display(),
        data.display()
    );
    let short = wt.file_name().unwrap().to_string_lossy().into_owned();
    assert_eq!(short.len(), 8);
    assert!(id.ends_with(&short), "{id} / {short}");
    assert_eq!(branch, format!("forge/fix-the-bug-{short}"));
    assert!(wt.join("README.md").is_file());
    c.wait_status(&id, AgentStatus::Idle).await;

    let files = c.demo_turn(&id, &wt).await;
    assert_eq!(files, [wt.join("DEMO.md").display().to_string()]);
    assert!(wt.join("DEMO.md").is_file());
    assert!(
        !repo.join("DEMO.md").exists(),
        "the agent wrote outside its worktree"
    );
    // Snapshots are only sent on change: the end-of-turn git scan agrees
    // with the edit, so there is exactly one.
    let snapshots = c
        .updates(&id)
        .into_iter()
        .filter(|(_, u)| matches!(u, AgentUpdate::FilesChanged { .. }))
        .count();
    assert_eq!(snapshots, 1);

    // Dirty: refused with the file list, the agent stays.
    let e = c
        .call("agent.remove", json!({"id": id, "removeWorktree": true}))
        .await
        .unwrap_err();
    assert_eq!(e.error_code(), Some(ErrorCode::GitError));
    let dirty = e.data.as_ref().unwrap()["dirty"]
        .as_array()
        .unwrap()
        .clone();
    assert_eq!(dirty, [json!(wt.join("DEMO.md"))]);
    assert_eq!(
        c.call("agent.list", json!({}))
            .await
            .unwrap()
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert!(wt.exists());

    // Forced: agent and worktree go, the branch stays.
    c.call(
        "agent.remove",
        json!({"id": id, "removeWorktree": true, "force": true}),
    )
    .await
    .unwrap();
    assert!(!wt.exists());
    assert!(
        c.call("agent.list", json!({}))
            .await
            .unwrap()
            .as_array()
            .unwrap()
            .is_empty()
    );
    assert!(git(&repo, &["branch", "--list", &branch]).contains(&branch));
    assert!(!git(&repo, &["worktree", "list"]).contains(&short));
    d.stop().await;
}

#[tokio::test]
async fn worktree_branch_rules() {
    let d = Daemon::start().await;
    let mut c = d.client().await;
    let (tmp, repo) = temp_repo();
    let create = |branch: Option<&str>| {
        let mut loc = json!({"kind": "worktree", "repo": repo});
        if let Some(b) = branch {
            loc["branch"] = json!(b);
        }
        json!({"harnessId": "demo", "location": loc})
    };

    // A new branch with the given name.
    let a = c
        .call("agent.create", create(Some("feature-x")))
        .await
        .unwrap();
    assert_eq!(a["worktree"]["branch"], "feature-x");
    // ... cannot be checked out twice.
    let e = c
        .call("agent.create", create(Some("feature-x")))
        .await
        .unwrap_err();
    assert_eq!(e.error_code(), Some(ErrorCode::GitError));
    assert!(e.message.contains("already checked out"), "{}", e.message);
    // Nor can the main worktree's branch.
    let e = c
        .call("agent.create", create(Some("main")))
        .await
        .unwrap_err();
    assert_eq!(e.error_code(), Some(ErrorCode::GitError));
    // An existing branch that is free is reused.
    git(&repo, &["branch", "spare"]);
    let b = c.call("agent.create", create(Some("spare"))).await.unwrap();
    assert_eq!(b["worktree"]["branch"], "spare");
    // Bad names and non-repositories.
    assert_eq!(
        code(c.call("agent.create", create(Some("bad..name"))).await),
        Some(ErrorCode::InvalidParams)
    );
    let plain = tmp.path().join("plain");
    std::fs::create_dir(&plain).unwrap();
    if !std::process::Command::new("git")
        .arg("-C")
        .arg(&plain)
        .args(["rev-parse", "--git-dir"])
        .stderr(Stdio::null())
        .stdout(Stdio::null())
        .status()
        .unwrap()
        .success()
    {
        let e = c
            .call(
                "agent.create",
                json!({"harnessId": "demo", "location": {"kind": "worktree", "repo": plain}}),
            )
            .await
            .unwrap_err();
        assert_eq!(e.error_code(), Some(ErrorCode::GitError));
    }
    // Only the two good agents exist; clean worktrees go without force.
    let list = c.call("agent.list", json!({})).await.unwrap();
    assert_eq!(list.as_array().unwrap().len(), 2);
    for agent in [&a, &b] {
        let path = PathBuf::from(agent["worktree"]["path"].as_str().unwrap());
        c.call(
            "agent.remove",
            json!({"id": agent["id"], "removeWorktree": true}),
        )
        .await
        .unwrap();
        assert!(!path.exists());
    }
    // Removing without `removeWorktree` keeps the tree.
    let k = c.call("agent.create", create(None)).await.unwrap();
    let kept = PathBuf::from(k["worktree"]["path"].as_str().unwrap());
    c.call("agent.remove", json!({"id": k["id"]}))
        .await
        .unwrap();
    assert!(kept.join("README.md").is_file());
    d.stop().await;
}

/// macOS temp dirs sit behind `/var -> /private/var`; paths reported back
/// must be canonical whatever form the client used. A symlink reproduces
/// that on Linux.
#[tokio::test]
async fn symlinked_paths_are_canonical() {
    let d = Daemon::start().await;
    let mut c = d.client().await;
    let (tmp, repo) = temp_repo();
    let link = tmp.path().join("link");
    std::os::unix::fs::symlink(&repo, &link).unwrap();

    // Plain directory inside a repo: filesChanged still works.
    let info = c
        .call(
            "agent.create",
            json!({"harnessId": "demo", "location": {"kind": "dir", "path": link}}),
        )
        .await
        .unwrap();
    let id = info["id"].as_str().unwrap().to_owned();
    assert_eq!(info["cwd"], json!(repo));
    assert!(info.get("worktree").is_none());
    c.wait_status(&id, AgentStatus::Idle).await;
    let files = c.demo_turn(&id, &repo).await;
    assert_eq!(files, [repo.join("DEMO.md").display().to_string()]);
    c.call("agent.remove", json!({"id": id})).await.unwrap();

    // Worktree of a repo given through the symlink, from a subdirectory.
    std::fs::create_dir(repo.join("sub")).unwrap();
    std::fs::write(repo.join("sub/x.txt"), "x\n").unwrap();
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-q", "-m", "sub"]);
    let info = c
        .call(
            "agent.create",
            json!({"harnessId": "demo", "location": {"kind": "worktree", "repo": link.join("sub")}}),
        )
        .await
        .unwrap();
    assert_eq!(info["worktree"]["repo"], json!(repo));
    let wt = PathBuf::from(info["worktree"]["path"].as_str().unwrap());
    assert_eq!(std::fs::canonicalize(&wt).unwrap(), wt);
    assert_eq!(info["cwd"], json!(wt.join("sub")));
    c.call(
        "agent.remove",
        json!({"id": info["id"], "removeWorktree": true}),
    )
    .await
    .unwrap();
    d.stop().await;
}

/// Long requests run on their own tasks: a slow harness detection does not
/// hold up the connection's other requests, and replies match by id.
#[tokio::test]
async fn slow_detection_does_not_block_the_connection() {
    use std::os::unix::fs::PermissionsExt;
    // Our own fakes (not real harnesses): every probe takes two seconds.
    // Probes run with the detection PATH, so `sleep` is named in full.
    let sleep = ["/bin/sleep", "/usr/bin/sleep"]
        .into_iter()
        .find(|p| Path::new(p).exists())
        .unwrap();
    let fakes = tempfile::tempdir().unwrap();
    for name in ["claude", "codex", "gemini", "opencode", "goose", "aider"] {
        let p = fakes.path().join(name);
        std::fs::write(&p, format!("#!/bin/sh\n{sleep} 2\necho 1.0.0\n")).unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let d = Daemon::start_with(Some(fakes.path())).await;
    let mut c = d.client().await;
    for (id, method, params) in [
        (100, "agent.harnesses", json!({"refresh": true})),
        (101, "system.ping", json!({})),
        (102, "agent.list", json!({})),
    ] {
        let req = json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params});
        let bytes = Frame::Rpc(req.to_string()).encode().unwrap();
        c.stream.write_all(&bytes).await.unwrap();
    }
    let mut order = Vec::new();
    let started = std::time::Instant::now();
    while order.len() < 3 {
        if let Some(ServerMessage::Response(r)) = c.pump().await {
            let r = serde_json::to_value(r).unwrap();
            assert!(r.get("result").is_some(), "{r}");
            order.push((r["id"].as_i64().unwrap(), started.elapsed()));
        }
    }
    let ids: Vec<i64> = order.iter().map(|(i, _)| *i).collect();
    assert_eq!(ids, [101, 102, 100], "{order:?}");
    assert!(order[1].1 < Duration::from_secs(1), "{order:?}");
    // The detection really was slow (the fakes were probed).
    assert!(order[2].1 >= Duration::from_secs(2), "{order:?}");
    d.stop().await;
}
