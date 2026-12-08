//! End-to-end tests of the ACP adapter against the real `forge-fake-agent`
//! binary. No real harness, no network; every agent runs in a fresh temp dir.
//!
//! The binary is taken from `FORGE_FAKE_AGENT_BIN` when set, otherwise built
//! once with `cargo build -p forge-fake-agent`.

#![allow(clippy::expect_used, clippy::unwrap_used)] // test helpers panic on setup failure

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use forge_agents::status::AgentStatus;
use forge_agents::{
    AcpAdapter, Adapter, AgentCommand, AgentEvent, AgentHandle, ExitInfo, LaunchSpec, NoPtyHost,
    PermissionPayload,
};
use forge_protocol::agent::{AgentId, AgentUpdate, ToolCallStatus, ToolContent, ToolKind};
use forge_protocol::inbox::InboxOptionKind;
use tokio::sync::mpsc;

const STEP: Duration = Duration::from_secs(20);

fn fake_agent_bin() -> &'static Path {
    static BIN: OnceLock<PathBuf> = OnceLock::new();
    BIN.get_or_init(|| {
        if let Some(p) = std::env::var_os("FORGE_FAKE_AGENT_BIN") {
            return PathBuf::from(p);
        }
        let cargo = std::env::var_os("CARGO")
            .or_else(|| option_env!("CARGO").map(OsString::from))
            .unwrap_or_else(|| OsString::from("cargo"));
        let out = Command::new(cargo)
            .args([
                "build",
                "--quiet",
                "-p",
                "forge-fake-agent",
                "--bin",
                "forge-fake-agent",
                "--message-format=json",
            ])
            .current_dir(env!("CARGO_MANIFEST_DIR"))
            .output()
            .expect("run cargo build for forge-fake-agent");
        assert!(
            out.status.success(),
            "building forge-fake-agent failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout)
            .lines()
            .filter_map(|l| serde_json::from_str::<serde_json::Value>(l).ok())
            .filter(|v| {
                v["reason"] == "compiler-artifact" && v["target"]["name"] == "forge-fake-agent"
            })
            .find_map(|v| v["executable"].as_str().map(PathBuf::from))
            .expect("cargo reported no forge-fake-agent executable")
    })
}

struct Running {
    handle: AgentHandle,
    events: mpsc::Receiver<AgentEvent>,
    dir: tempfile::TempDir,
    seen: Vec<AgentEvent>,
}

fn launch_with(program: PathBuf, args: &[&str], prompt: Option<&str>) -> Running {
    launch_opts(program, args, prompt, None, 1024)
}

/// Launch with a separate process cwd and an event channel of `queue`.
fn launch_opts(
    program: PathBuf,
    args: &[&str],
    prompt: Option<&str>,
    process_cwd: Option<PathBuf>,
    queue: usize,
) -> Running {
    let dir = tempfile::tempdir().expect("tempdir");
    let (tx, rx) = mpsc::channel(queue);
    let spec = LaunchSpec {
        agent_id: AgentId::from("test-agent"),
        program,
        args: args.iter().map(OsString::from).collect(),
        env: vec![],
        cwd: dir.path().to_path_buf(),
        process_cwd,
        initial_prompt: prompt.map(str::to_owned),
    };
    let handle = AcpAdapter::new()
        .launch(spec, Arc::new(NoPtyHost), tx)
        .expect("launch");
    Running {
        handle,
        events: rx,
        dir,
        seen: Vec::new(),
    }
}

fn launch(args: &[&str], prompt: Option<&str>) -> Running {
    let mut a = vec!["--speed", "0"];
    a.extend_from_slice(args);
    launch_with(fake_agent_bin().to_path_buf(), &a, prompt)
}

impl Running {
    async fn send(&self, c: AgentCommand) {
        self.handle
            .cmd
            .send(c)
            .await
            .expect("agent command channel");
    }

    /// Waits for the first event matching `pred`, recording everything.
    async fn wait_for(&mut self, what: &str, pred: impl Fn(&AgentEvent) -> bool) -> AgentEvent {
        loop {
            let ev = tokio::time::timeout(STEP, self.events.recv())
                .await
                .unwrap_or_else(|_| panic!("timed out waiting for {what}; seen: {:#?}", self.seen))
                .unwrap_or_else(|| {
                    panic!("event stream ended before {what}; seen: {:#?}", self.seen)
                });
            self.seen.push(ev.clone());
            if pred(&ev) {
                return ev;
            }
        }
    }

    async fn wait_status(&mut self, want: AgentStatus) -> Option<String> {
        match self
            .wait_for(
                &format!("status {want:?}"),
                |e| matches!(e, AgentEvent::Status(s, _) if *s == want),
            )
            .await
        {
            AgentEvent::Status(_, a) => a,
            _ => unreachable!(),
        }
    }

    async fn wait_permission(&mut self) -> PermissionPayload {
        match self
            .wait_for("permission request", |e| {
                matches!(e, AgentEvent::PermissionRequested(_))
            })
            .await
        {
            AgentEvent::PermissionRequested(p) => p,
            _ => unreachable!(),
        }
    }

    async fn wait_exit(&mut self) -> ExitInfo {
        match self
            .wait_for("exit", |e| matches!(e, AgentEvent::Exited(_)))
            .await
        {
            AgentEvent::Exited(x) => x,
            _ => unreachable!(),
        }
    }

    async fn stop(&mut self) -> ExitInfo {
        self.send(AgentCommand::Stop { force: false }).await;
        let exit = self.wait_exit().await;
        assert!(exit.stopped);
        assert_eq!(self.last_status(), Some(AgentStatus::Done));
        exit
    }

    fn last_status(&self) -> Option<AgentStatus> {
        self.seen.iter().rev().find_map(|e| match e {
            AgentEvent::Status(s, _) => Some(*s),
            _ => None,
        })
    }

    /// Updates seen so far, without stderr noise.
    fn updates(&self) -> Vec<&AgentUpdate> {
        self.seen
            .iter()
            .filter_map(|e| match e {
                AgentEvent::Update(AgentUpdate::Stderr { .. }) => None,
                AgentEvent::Update(u) => Some(u),
                _ => None,
            })
            .collect()
    }
}

fn option_id(p: &PermissionPayload, kind: InboxOptionKind) -> String {
    p.options
        .iter()
        .find(|o| o.kind == kind)
        .map(|o| o.option_id.clone())
        .expect("option kind offered")
}

fn label(u: &AgentUpdate) -> String {
    match u {
        AgentUpdate::UserMessage { .. } => "user".into(),
        AgentUpdate::AgentMessageChunk { .. } => "chunk".into(),
        AgentUpdate::ThoughtChunk { .. } => "thought".into(),
        AgentUpdate::ToolCall(t) => format!("tool:{}:{:?}", t.tool_call_id, t.status),
        AgentUpdate::ToolCallUpdate(t) => format!("update:{}:{:?}", t.tool_call_id, t.status),
        AgentUpdate::Plan { .. } => "plan".into(),
        AgentUpdate::FilesChanged { .. } => "files".into(),
        AgentUpdate::Usage(_) => "usage".into(),
        AgentUpdate::Stderr { .. } => "stderr".into(),
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn demo_scenario_updates_in_order_with_allow() {
    let mut a = launch(&[], Some("show me the demo"));
    let perm = a.wait_permission().await;
    assert_eq!(perm.tool_call.command.as_deref(), Some("make test"));
    assert_eq!(perm.tool_call.tool_kind, Some(ToolKind::Execute));
    // The status change follows the request event.
    a.wait_status(AgentStatus::WaitingApproval).await;
    a.send(AgentCommand::RespondPermission {
        req: perm.req,
        option_id: option_id(&perm, InboxOptionKind::AllowOnce),
    })
    .await;
    a.wait_status(AgentStatus::Idle).await;

    let labels: Vec<String> = a.updates().into_iter().map(label).collect();
    assert_eq!(
        labels,
        [
            "user",
            "plan",
            "thought",
            "chunk",
            "chunk",
            "chunk",
            "tool:read-1:InProgress",
            "update:read-1:Some(Completed)",
            "plan",
            "tool:edit-1:InProgress",
            "update:edit-1:Some(Completed)",
            "plan",
            "tool:exec-1:Pending",
            "update:exec-1:Some(Completed)",
            "chunk",
            "plan",
            "usage",
        ]
    );
    // The edit carries a diff for DEMO.md inside the (canonical) cwd.
    let root = a.dir.path().canonicalize().expect("canonical tempdir");
    let diff = a
        .updates()
        .into_iter()
        .find_map(|u| match u {
            AgentUpdate::ToolCallUpdate(t) => t.content.as_ref().and_then(|c| {
                c.iter().find_map(|c| match c {
                    ToolContent::Diff(d) => Some(d.clone()),
                    _ => None,
                })
            }),
            _ => None,
        })
        .expect("diff update");
    assert_eq!(PathBuf::from(&diff.path), root.join("DEMO.md"));
    assert!(diff.old_text.is_none());
    assert!(root.join("DEMO.md").is_file());

    // Status went Starting -> Idle -> Working -> ... -> WaitingApproval -> Working -> Idle.
    let statuses: Vec<AgentStatus> = a
        .seen
        .iter()
        .filter_map(|e| match e {
            AgentEvent::Status(s, _) => Some(*s),
            _ => None,
        })
        .collect();
    assert_eq!(statuses.first(), Some(&AgentStatus::Starting));
    assert!(statuses.contains(&AgentStatus::WaitingApproval));
    assert_eq!(statuses.last(), Some(&AgentStatus::Idle));

    let exit = a.stop().await;
    assert_eq!(exit.code, Some(0));
    assert!(exit.stderr_tail.contains("forge-fake-agent: ready"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn permission_reject_round_trip() {
    let mut a = launch(&["--scenario", "permission"], Some("go"));
    let perm = a.wait_permission().await;
    a.send(AgentCommand::RespondPermission {
        req: perm.req,
        option_id: option_id(&perm, InboxOptionKind::RejectOnce),
    })
    .await;
    a.wait_status(AgentStatus::Idle).await;
    let labels: Vec<String> = a.updates().into_iter().map(label).collect();
    assert_eq!(
        labels,
        [
            "user",
            "tool:exec-1:Pending",
            "update:exec-1:Some(Failed)",
            "chunk"
        ]
    );
    assert!(a.updates().iter().any(|u| matches!(
        u,
        AgentUpdate::AgentMessageChunk { text } if text.contains("rejected")
    )));
    a.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn unknown_option_is_ignored_then_allow_works() {
    let mut a = launch(&["--scenario", "permission"], Some("go"));
    let perm = a.wait_permission().await;
    a.send(AgentCommand::RespondPermission {
        req: perm.req,
        option_id: "not-offered".to_owned(),
    })
    .await;
    a.send(AgentCommand::RespondPermission {
        req: perm.req,
        option_id: option_id(&perm, InboxOptionKind::AllowAlways),
    })
    .await;
    a.wait_status(AgentStatus::Idle).await;
    assert!(a.updates().iter().any(|u| matches!(
        u,
        AgentUpdate::ToolCallUpdate(t) if t.status == Some(ToolCallStatus::Completed)
    )));
    a.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cancel_gives_cancelled() {
    let mut a = launch(&[], Some("cancel"));
    a.wait_for(
        "long tool call",
        |e| matches!(e, AgentEvent::Update(AgentUpdate::ToolCall(t)) if t.tool_call_id == "long-1"),
    )
    .await;
    a.send(AgentCommand::Cancel).await;
    let activity = a.wait_status(AgentStatus::Idle).await;
    assert_eq!(activity.as_deref(), Some("cancelled"));
    // The agent is still usable after a cancelled turn.
    a.send(AgentCommand::Prompt("#multi-turn hello".to_owned()))
        .await;
    a.wait_status(AgentStatus::Working).await;
    a.wait_status(AgentStatus::Idle).await;
    a.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cancel_withdraws_pending_permission() {
    let mut a = launch(&["--scenario", "permission"], Some("go"));
    let perm = a.wait_permission().await;
    a.send(AgentCommand::Cancel).await;
    let req = perm.req;
    a.wait_for(
        "permission cancelled",
        |e| matches!(e, AgentEvent::PermissionCancelled(id) if *id == req),
    )
    .await;
    let activity = a.wait_status(AgentStatus::Idle).await;
    assert_eq!(activity.as_deref(), Some("cancelled"));
    a.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn error_scenario_sets_error_status() {
    let mut a = launch(&[], Some("error"));
    let exit = a.wait_exit().await;
    assert_eq!(exit.code, Some(3));
    assert!(!exit.stopped);
    let err = exit.error.expect("error message");
    assert!(err.contains("simulated crash"), "{err}");
    assert_eq!(a.last_status(), Some(AgentStatus::Error));
    assert!(a.seen.iter().any(|e| matches!(
        e,
        AgentEvent::Update(AgentUpdate::Stderr { text }) if text.contains("simulated crash")
    )));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn multi_turn_keeps_history() {
    let mut a = launch(&["--scenario", "multi-turn"], None);
    a.wait_status(AgentStatus::Idle).await;
    a.send(AgentCommand::Prompt("first".to_owned())).await;
    a.wait_status(AgentStatus::Working).await;
    a.wait_status(AgentStatus::Idle).await;
    a.send(AgentCommand::Prompt("second".to_owned())).await;
    a.wait_status(AgentStatus::Working).await;
    a.wait_status(AgentStatus::Idle).await;
    let last = a
        .updates()
        .into_iter()
        .rev()
        .find_map(|u| match u {
            AgentUpdate::AgentMessageChunk { text } => Some(text.clone()),
            _ => None,
        })
        .expect("answer");
    assert!(
        last.contains("Turn 2") && last.contains("\"first\""),
        "{last}"
    );
    a.stop().await;
}

/// Reads `pgid=<n>` that the wrapper shell prints to stderr (stderr is
/// forwarded in coalesced chunks, so look at every line).
async fn wait_pgid(a: &mut Running) -> i32 {
    fn pgid_line(text: &str) -> Option<&str> {
        text.lines().find_map(|l| l.strip_prefix("pgid="))
    }
    let ev = a
        .wait_for("pgid line", |e| {
            matches!(e, AgentEvent::Update(AgentUpdate::Stderr { text }) if pgid_line(text).is_some())
        })
        .await;
    let AgentEvent::Update(AgentUpdate::Stderr { text }) = ev else {
        unreachable!()
    };
    pgid_line(&text)
        .expect("pgid line")
        .trim()
        .parse()
        .expect("pgid")
}

fn group_alive(pgid: i32) -> bool {
    let pid = rustix::process::Pid::from_raw(pgid).expect("pid");
    rustix::process::test_kill_process_group(pid).is_ok()
}

/// A shell that leaves a background grandchild in the agent's process group,
/// then becomes the fake agent (same pid, so pid = pgid).
fn launch_with_grandchild(prompt: Option<&str>) -> Running {
    let script = format!(
        "echo \"pgid=$$\" >&2; sleep 300 </dev/null >/dev/null 2>&1 & exec '{}' --speed 0",
        fake_agent_bin().display()
    );
    launch_with(PathBuf::from("/bin/sh"), &["-c", &script], prompt)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stop_leaves_no_orphans_in_process_group() {
    let mut a = launch_with_grandchild(None);
    let pgid = wait_pgid(&mut a).await;
    a.wait_status(AgentStatus::Idle).await;
    assert!(group_alive(pgid));
    let exit = a.stop().await;
    assert_eq!(exit.code, Some(0), "agent exits cleanly when stdin closes");
    // The leader is reaped and the sleeping grandchild got SIGTERM. It is
    // reparented to init, so allow a moment for it to be reaped there.
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while group_alive(pgid) && std::time::Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(!group_alive(pgid), "process group {pgid} still has members");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn force_stop_mid_turn_kills_group() {
    let mut a = launch_with_grandchild(Some("cancel"));
    let pgid = wait_pgid(&mut a).await;
    a.wait_status(AgentStatus::Working).await;
    a.send(AgentCommand::Stop { force: true }).await;
    let exit = a.wait_exit().await;
    assert!(exit.stopped);
    assert_eq!(exit.signal, Some(9));
    assert_eq!(a.last_status(), Some(AgentStatus::Done));
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while group_alive(pgid) && std::time::Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(!group_alive(pgid));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn dropping_the_handle_stops_the_agent() {
    let Running {
        handle,
        mut events,
        dir: _dir,
        ..
    } = launch(&[], None);
    drop(handle);
    let exit = tokio::time::timeout(STEP, async {
        while let Some(e) = events.recv().await {
            if let AgentEvent::Exited(x) = e {
                return x;
            }
        }
        panic!("no exit event");
    })
    .await
    .expect("exit in time");
    assert!(exit.stopped);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn missing_program_fails_to_launch() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (tx, _rx) = mpsc::channel(8);
    let spec = LaunchSpec {
        agent_id: AgentId::from("x"),
        program: dir.path().join("does-not-exist"),
        args: vec![],
        env: vec![],
        cwd: dir.path().to_path_buf(),
        process_cwd: None,
        initial_prompt: None,
    };
    let err = AcpAdapter::new()
        .launch(spec, Arc::new(NoPtyHost), tx)
        .expect_err("spawn must fail");
    assert!(matches!(err, forge_agents::AgentError::Spawn(_)));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn non_acp_program_fails_handshake() {
    // `true` exits at once without speaking ACP.
    let mut a = launch_with(PathBuf::from("/usr/bin/env"), &["true"], None);
    let exit = a.wait_exit().await;
    assert!(!exit.stopped);
    assert_eq!(exit.code, Some(0));
    // Exiting before the handshake completes is an error even with code 0.
    assert_eq!(a.last_status(), Some(AgentStatus::Error));
    let err = exit.error.expect("error message");
    assert!(err.contains("ACP"), "{err}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn commands_flow_while_events_are_not_read() {
    // The daemon may block sending commands while it is not reading events.
    // With a one-slot event channel that nobody reads, the actor must keep
    // taking commands instead of waiting for room.
    let mut a = launch_opts(
        fake_agent_bin().to_path_buf(),
        &["--speed", "0"],
        None,
        None,
        1,
    );
    let sent = tokio::time::timeout(STEP, async {
        for _ in 0..300 {
            a.handle.cmd.send(AgentCommand::Cancel).await.expect("cmd");
        }
        a.handle
            .cmd
            .send(AgentCommand::Stop { force: false })
            .await
            .expect("cmd");
    })
    .await;
    assert!(sent.is_ok(), "actor stopped taking commands");
    let exit = a.wait_exit().await;
    assert!(exit.stopped);
    assert!(
        matches!(
            a.seen.first(),
            Some(AgentEvent::Status(AgentStatus::Starting, _))
        ),
        "{:?}",
        a.seen.first()
    );
    // Nothing after Exited.
    let late = tokio::time::timeout(Duration::from_millis(300), a.events.recv()).await;
    assert!(matches!(late, Ok(None)), "{late:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stderr_flood_is_coalesced() {
    let script = format!(
        "i=0; while [ $i -lt 3000 ]; do echo \"noise line $i\" >&2; i=$((i+1)); done; \
         echo last-line >&2; exec '{}' --speed 0",
        fake_agent_bin().display()
    );
    let mut a = launch_with(PathBuf::from("/bin/sh"), &["-c", &script], None);
    a.wait_status(AgentStatus::Idle).await;
    let exit = a.stop().await;
    let chunks: Vec<&String> = a
        .seen
        .iter()
        .filter_map(|e| match e {
            AgentEvent::Update(AgentUpdate::Stderr { text }) => Some(text),
            _ => None,
        })
        .collect();
    // ~90 KiB of stderr in a burst: a handful of updates, not 3000.
    assert!(!chunks.is_empty());
    assert!(chunks.len() < 30, "{} stderr updates", chunks.len());
    assert!(chunks.iter().all(|c| c.len() <= 8 * 1024 + 64));
    let all: String = chunks
        .iter()
        .map(|c| c.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(all.contains("last-line"), "the newest stderr is kept");
    assert!(exit.stderr_tail.contains("last-line"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn process_cwd_is_separate_from_the_session_cwd() {
    // npx-style launch: the process runs in a neutral directory, the agent
    // still works in its own directory (ACP session/new cwd).
    let neutral = tempfile::tempdir().expect("tempdir");
    let script = format!(
        "echo \"proc-cwd=$(pwd -P)\" >&2; exec '{}' --speed 0",
        fake_agent_bin().display()
    );
    let mut a = launch_opts(
        PathBuf::from("/bin/sh"),
        &["-c", &script],
        Some("demo"),
        Some(neutral.path().to_path_buf()),
        1024,
    );
    let ev = a
        .wait_for("tool call", |e| {
            matches!(e, AgentEvent::Update(AgentUpdate::ToolCall(t)) if !t.locations.is_empty())
        })
        .await;
    let AgentEvent::Update(AgentUpdate::ToolCall(t)) = ev else {
        unreachable!()
    };
    let session_dir = a.dir.path().canonicalize().expect("canonical");
    assert!(
        PathBuf::from(&t.locations[0].path).starts_with(&session_dir),
        "{t:?}"
    );
    let neutral_dir = neutral.path().canonicalize().expect("canonical");
    let want = format!("proc-cwd={}", neutral_dir.display());
    let is_cwd_line = |e: &AgentEvent| matches!(e, AgentEvent::Update(AgentUpdate::Stderr { text }) if text.lines().any(|l| l == want));
    // The stderr line may arrive before or after the tool call.
    if !a.seen.iter().any(is_cwd_line) {
        a.wait_for("process cwd line", is_cwd_line).await;
    }
    let p = a.wait_permission().await;
    a.send(AgentCommand::RespondPermission {
        req: p.req,
        option_id: option_id(&p, InboxOptionKind::RejectOnce),
    })
    .await;
    a.wait_status(AgentStatus::Idle).await;
    assert!(!neutral.path().join("DEMO.md").exists());
    a.stop().await;
}

/// Diffs reported by the completed update of tool call `id`.
fn diffs_of<'a>(updates: &[&'a AgentUpdate], id: &str) -> Vec<&'a forge_protocol::agent::FileDiff> {
    updates
        .iter()
        .filter_map(|u| match u {
            AgentUpdate::ToolCallUpdate(t)
                if t.tool_call_id == id && t.status == Some(ToolCallStatus::Completed) =>
            {
                t.content.as_ref()
            }
            _ => None,
        })
        .flatten()
        .filter_map(|c| match c {
            ToolContent::Diff(d) => Some(d),
            _ => None,
        })
        .collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn long_scenario_makes_numbered_edits() {
    let started = std::time::Instant::now();
    let mut a = launch(&[], Some("#long steps=3"));
    a.wait_status(AgentStatus::Working).await;
    a.wait_status(AgentStatus::Idle).await;
    // Fixed 200 ms floor per step, even at speed 0.
    assert!(started.elapsed() >= Duration::from_millis(600));

    let labels: Vec<String> = a.updates().into_iter().map(label).collect();
    let mut want = vec!["user".to_owned()];
    for n in 1..=3 {
        want.extend([
            "thought".to_owned(),
            format!("tool:long-{n:02}:InProgress"),
            format!("update:long-{n:02}:Some(Completed)"),
            "chunk".to_owned(),
        ]);
    }
    assert_eq!(labels, want);

    let root = a.dir.path().canonicalize().expect("canonical tempdir");
    let updates = a.updates();
    for n in 1..=3 {
        let call = updates
            .iter()
            .find_map(|u| match u {
                AgentUpdate::ToolCall(t) if t.tool_call_id == format!("long-{n:02}") => Some(t),
                _ => None,
            })
            .expect("tool call");
        assert_eq!(call.tool_kind, ToolKind::Edit);
        let step = root.join(format!("forge-long/step-{n:02}.txt"));
        assert_eq!(PathBuf::from(&call.locations[0].path), step);
        let diffs = diffs_of(&updates, &format!("long-{n:02}"));
        assert_eq!(diffs.len(), 2, "step {n}");
        assert_eq!(PathBuf::from(&diffs[0].path), step);
        assert!(diffs[0].old_text.is_none());
        assert_eq!(
            PathBuf::from(&diffs[1].path),
            root.join("forge-long/log.md")
        );
        assert_eq!(diffs[1].old_text.is_some(), n > 1);
        assert!(step.is_file());
    }
    let log = std::fs::read_to_string(root.join("forge-long/log.md")).expect("log.md");
    assert_eq!(
        log.lines().collect::<Vec<_>>(),
        [
            "step 01: forge-long/step-01.txt",
            "step 02: forge-long/step-02.txt",
            "step 03: forge-long/step-03.txt"
        ]
    );
    a.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn demo_alt_echoes_primer_then_continues_numbering() {
    use forge_agents::{DetectConfig, Registry, ResolveOptions};

    // Explicit, empty PATH: only the configured Demo binary can resolve.
    let empty_path = tempfile::tempdir().expect("tempdir");
    let reg = Registry::new(
        DetectConfig::new(empty_path.path().as_os_str().to_owned())
            .with_demo_program(Some(fake_agent_bin().to_path_buf())),
    );
    let resolved = reg
        .resolve("demo-alt", &ResolveOptions::default())
        .await
        .expect("demo-alt resolves to the fake agent");
    assert_eq!(resolved.plan.program, fake_agent_bin());

    let dir = tempfile::tempdir().expect("tempdir");
    // A rewound worktree: eight steps already on disk.
    std::fs::create_dir(dir.path().join("forge-long")).expect("mkdir");
    for n in 1..=8 {
        std::fs::write(dir.path().join(format!("forge-long/step-{n:02}.txt")), "x").expect("seed");
    }
    std::fs::write(dir.path().join("forge-long/log.md"), "step 08\n").expect("seed log");

    let primer = "Forked from run r1 of Demo agent at step 8.\n\nContext follows.";
    let mut spec = resolved.plan.launch_spec(
        AgentId::from("alt-agent"),
        dir.path().to_path_buf(),
        Some(primer.to_owned()),
    );
    spec.args.extend(["--speed", "0"].map(OsString::from));
    let (tx, rx) = mpsc::channel(1024);
    let handle = resolved
        .adapter
        .launch(spec, Arc::new(NoPtyHost), tx)
        .expect("launch");
    let mut a = Running {
        handle,
        events: rx,
        dir,
        seen: Vec::new(),
    };
    a.wait_status(AgentStatus::Working).await;
    a.wait_status(AgentStatus::Idle).await;
    let reply: String = a
        .updates()
        .into_iter()
        .filter_map(|u| match u {
            AgentUpdate::AgentMessageChunk { text } => Some(text.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(
        reply,
        "Primer: Forked from run r1 of Demo agent at step 8.\nResuming from step 8.\n"
    );
    // The primer alone selects no scenario: nothing was written.
    assert!(
        !a.updates()
            .iter()
            .any(|u| matches!(u, AgentUpdate::ToolCall(_)))
    );

    a.send(AgentCommand::Prompt("#long steps=2".to_owned()))
        .await;
    a.wait_status(AgentStatus::Working).await;
    a.wait_status(AgentStatus::Idle).await;
    let root = a.dir.path().to_path_buf();
    assert!(root.join("forge-long/alt-09.txt").is_file());
    assert!(root.join("forge-long/alt-10.txt").is_file());
    assert_eq!(
        std::fs::read_to_string(root.join("forge-long/log.md")).expect("log"),
        "step 08\nalt: step 09: forge-long/alt-09.txt\nalt: step 10: forge-long/alt-10.txt\n"
    );
    a.stop().await;
}
