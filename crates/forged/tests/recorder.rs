//! Phase 5 exit test: the flight recorder end to end against a real
//! `forged` and the fake agent (never a real harness), in throwaway
//! repositories with no user or system git config.
//!
//! A Demo agent in a project worktree runs `#long` (20 edit steps); every
//! tool step gets its own snapshot. The worktree is rewound to step 8
//! (stale tokens and busy agents refused), forked at step 8 into a new
//! project worktree with the `demo-alt` agent (primed with the fork
//! summary), the fork continues with 5 more steps, blame tells the two runs
//! apart line by line, and the export's patches rebuild the source tree.
//! A terminal agent's OSC 133 marks become a `command` step.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use forge_protocol::PROTOCOL_VERSION;
use forge_protocol::event::{EVENT_METHOD, Event};
use forge_protocol::frame::{Frame, FrameDecoder};
use forge_protocol::rpc::{ErrorCode, RpcError, ServerMessage};
use forge_protocol::system::DaemonReady;
use forge_protocol::workspace::{WorktreeEntry, WorktreeState};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;
use tokio::process::{Child, Command};

const TIMEOUT: Duration = Duration::from_secs(30);
/// Longest wait for an agent turn.
const TURN: Duration = Duration::from_secs(60);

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

fn tempdir(prefix: &str) -> tempfile::TempDir {
    tempfile::Builder::new().prefix(prefix).tempdir().unwrap()
}

struct Daemon {
    child: Child,
    ready: DaemonReady,
    runtime: PathBuf,
}

impl Daemon {
    async fn start(runtime: &Path) -> Self {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_forged"));
        common::isolate_path(&mut cmd, runtime);
        let mut child = common::tie_to_test(&mut cmd)
            .env("FORGE_RUNTIME_DIR", runtime)
            .env_remove("FORGE_DATA_DIR")
            .env("FORGE_FAKE_AGENT_BIN", fake_agent_bin())
            .env("FORGE_FAKE_AGENT_ARGS", "--speed 0")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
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
            runtime: runtime.to_owned(),
        }
    }

    fn data_dir(&self) -> PathBuf {
        self.runtime.join("data")
    }

    async fn client(&self) -> Client {
        let token = std::fs::read_to_string(&self.ready.token_path).unwrap();
        let mut c = Client {
            stream: UnixStream::connect(&self.ready.socket_path).await.unwrap(),
            decoder: FrameDecoder::new(),
            next_id: 1,
            events: Vec::new(),
        };
        let hello = c
            .call(
                "system.hello",
                json!({"protocolVersion": PROTOCOL_VERSION, "client": {"name": "recorder-test", "version": "0"}, "token": token}),
            )
            .await
            .unwrap();
        assert!(
            hello["capabilities"]
                .as_array()
                .unwrap()
                .contains(&json!("recorder"))
        );
        c.call(
            "subscribe",
            json!({"topics": ["workspace", "agents", "recorder"]}),
        )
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
    events: Vec<Event>,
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
                    self.events.push(ev);
                    return None;
                }
                return Some(msg);
            }
            let mut buf = vec![0u8; 256 * 1024];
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

    async fn ok(&mut self, method: &str, params: Value) -> Value {
        match self.call(method, params.clone()).await {
            Ok(v) => v,
            Err(e) => panic!("{method} {params}: {e:?}"),
        }
    }

    /// Waits for an event already received or still to come.
    async fn wait_event(&mut self, pred: impl Fn(&Event) -> bool) -> Event {
        loop {
            if let Some(pos) = self.events.iter().position(&pred) {
                return self.events.remove(pos);
            }
            assert!(self.pump().await.is_none(), "unexpected response");
        }
    }

    /// Every step of a run, paging through `recorder.steps`.
    async fn steps(&mut self, run: &str) -> Vec<Value> {
        let mut out: Vec<Value> = Vec::new();
        loop {
            let since = out.last().map_or(0, |s| s["seq"].as_u64().unwrap());
            let page = self
                .ok(
                    "recorder.steps",
                    json!({"runId": run, "since": since, "limit": 50}),
                )
                .await;
            out.extend(page["steps"].as_array().unwrap().iter().cloned());
            if page["more"] != json!(true) {
                return out;
            }
        }
    }

    async fn status(&mut self, agent: &str) -> String {
        let info = self.ok("agent.get", json!({"id": agent, "limit": 1})).await;
        info["info"]["status"].as_str().unwrap().to_owned()
    }

    /// Polls until `f` holds (state read through requests).
    async fn until<F>(&mut self, what: &str, mut f: F)
    where
        F: AsyncFnMut(&mut Client) -> bool,
    {
        let deadline = Instant::now() + TURN;
        while !f(self).await {
            assert!(Instant::now() < deadline, "timed out waiting for {what}");
            tokio::time::sleep(Duration::from_millis(100)).await;
            // Keep the event backlog small.
            self.events.clear();
        }
    }

    /// Waits until `agent` is idle with `tools` completed tool steps whose
    /// snapshots are recorded in `run`.
    async fn wait_tools(&mut self, agent: &str, run: &str, tools: usize) -> Vec<Value> {
        let (agent, run) = (agent.to_owned(), run.to_owned());
        self.until(&format!("{tools} tool steps of {agent}"), async |c| {
            let steps = c.steps(&run).await;
            let done = tool_steps(&steps)
                .iter()
                .filter(|s| s["snapshot"]["state"] != "pending")
                .count();
            done >= tools && c.status(&agent).await == "idle"
        })
        .await;
        self.steps(run.as_str()).await
    }

    /// Transcript text of an agent's messages.
    async fn transcript(&mut self, agent: &str) -> String {
        let got = self.ok("agent.get", json!({"id": agent})).await;
        got["updates"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|u| u["update"]["kind"] == "agentMessageChunk")
            .map(|u| u["update"]["text"].as_str().unwrap_or("").to_owned())
            .collect()
    }
}

fn tool_steps(steps: &[Value]) -> Vec<Value> {
    steps
        .iter()
        .filter(|s| s["kind"] == "toolCall")
        .cloned()
        .collect()
}

fn code(r: Result<Value, RpcError>) -> Option<ErrorCode> {
    r.unwrap_err().error_code()
}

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
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

fn make_repo(dir: &Path) -> PathBuf {
    let root = dir.join("repo");
    std::fs::create_dir_all(root.join("src")).unwrap();
    git(&root, &["init", "-q", "-b", "main"]);
    std::fs::write(root.join("README.md"), "# demo\n").unwrap();
    std::fs::write(root.join("src/lib.txt"), "one\ntwo\n").unwrap();
    git(&root, &["add", "."]);
    git(&root, &["commit", "-q", "-m", "init"]);
    std::fs::canonicalize(root).unwrap()
}

/// Files under `dir` (relative, `.git` left out) with their contents.
fn tree(dir: &Path) -> std::collections::BTreeMap<String, String> {
    fn walk(root: &Path, d: &Path, out: &mut std::collections::BTreeMap<String, String>) {
        for e in std::fs::read_dir(d).unwrap() {
            let e = e.unwrap();
            let p = e.path();
            if e.file_name() == ".git" {
                continue;
            }
            if p.is_dir() {
                walk(root, &p, out);
            } else {
                let rel = p.strip_prefix(root).unwrap().to_string_lossy().into_owned();
                out.insert(rel, std::fs::read_to_string(&p).unwrap_or_default());
            }
        }
    }
    let mut out = std::collections::BTreeMap::new();
    walk(dir, dir, &mut out);
    out
}

fn long_files(dir: &Path) -> BTreeSet<String> {
    std::fs::read_dir(dir.join("forge-long"))
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect()
}

fn names(prefix: &str, range: std::ops::RangeInclusive<u32>) -> Vec<String> {
    range.map(|n| format!("{prefix}-{n:02}.txt")).collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn record_rewind_fork_blame_export() {
    let rt = tempdir("forged-rec");
    let scratch = tempdir("forge-rec-repo");
    let repo = make_repo(scratch.path());
    let d = Daemon::start(rt.path()).await;
    let mut c = d.client().await;

    // (1) A Demo agent in a project worktree runs `#long`.
    c.ok("workspace.projects.add", json!({"path": repo})).await;
    let entry = c
        .ok("workspace.worktrees.create", json!({"project": repo}))
        .await;
    let wt_path = entry["path"].as_str().unwrap().to_owned();
    let ready = c
        .wait_event(|e| {
            matches!(e, Event::WorktreeUpdated { worktree } if worktree.path == wt_path
                && worktree.state != WorktreeState::Creating)
        })
        .await;
    let Event::WorktreeUpdated { worktree } = ready else {
        unreachable!()
    };
    assert_eq!(worktree.state, WorktreeState::Ready);
    let wt = PathBuf::from(&wt_path);
    let info = c
        .ok(
            "agent.create",
            json!({"harnessId": "demo", "name": "Long", "location": {"kind": "dir", "path": wt},
                "prompt": "#long"}),
        )
        .await;
    let agent = info["id"].as_str().unwrap().to_owned();
    let run = info["runId"].as_str().expect("agent has a run").to_owned();
    let runs = c.ok("recorder.runs", json!({"agentId": agent})).await;
    assert_eq!(runs.as_array().unwrap().len(), 1);
    assert_eq!(runs[0]["id"], json!(run));
    assert_eq!(runs[0]["status"], "active");
    assert_eq!(runs[0]["dir"], json!(wt_path));
    let base = git(&repo, &["rev-parse", "HEAD"]);
    assert_eq!(runs[0]["baseCommit"], json!(base));

    let steps = c.wait_tools(&agent, &run, 20).await;
    let tools = tool_steps(&steps);
    assert!(tools.len() >= 20, "{}", tools.len());
    for t in &tools {
        assert_eq!(t["attribution"], "exact", "{t}");
        assert_eq!(t["snapshot"]["state"], "taken", "{t}");
    }
    assert_eq!(steps[0]["kind"], "baseline");
    assert_eq!(long_files(&wt).len(), 21);

    // (2) Rewind to the tool step whose snapshot holds 8 step files.
    let s8 = tools
        .iter()
        .find(|t| t["title"] == "Write forge-long/step-08.txt")
        .expect("tool step 8")["seq"]
        .as_u64()
        .unwrap();
    let diff = c
        .ok("recorder.stepDiff", json!({"runId": run, "seq": s8}))
        .await;
    let mut changed: Vec<&str> = diff["files"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| f["path"].as_str().unwrap())
        .collect();
    changed.sort_unstable();
    assert_eq!(changed, ["forge-long/log.md", "forge-long/step-08.txt"]);
    let preview = c
        .ok("recorder.rewindPreview", json!({"runId": run, "seq": s8}))
        .await;
    assert!(preview.get("blockedBy").is_none(), "{preview}");
    assert_eq!(preview["files"].as_array().unwrap().len(), 13, "{preview}");
    let token = preview["confirmToken"].as_str().unwrap().to_owned();
    // A token that names another state is refused.
    std::fs::write(wt.join("scratch.txt"), "user edit\n").unwrap();
    assert_eq!(
        code(
            c.call(
                "recorder.rewind",
                json!({"runId": run, "seq": s8, "confirmToken": token}),
            )
            .await
        ),
        Some(ErrorCode::RewindConflict)
    );
    std::fs::remove_file(wt.join("scratch.txt")).unwrap();
    let rewound = c
        .ok(
            "recorder.rewind",
            json!({"runId": run, "seq": s8, "confirmToken": token}),
        )
        .await;
    assert!(rewound["safetyCommit"].is_string());
    let mut want: BTreeSet<String> = names("step", 1..=8).into_iter().collect();
    want.insert("log.md".into());
    assert_eq!(long_files(&wt), want);
    let log = std::fs::read_to_string(wt.join("forge-long/log.md")).unwrap();
    assert_eq!(log.lines().count(), 8, "{log}");

    // Rewind while the agent works is refused.
    c.ok(
        "agent.prompt",
        json!({"id": agent, "text": "#long steps=3"}),
    )
    .await;
    let a = agent.clone();
    c.until("agent working", async |c| c.status(&a).await == "working")
        .await;
    let preview = c
        .ok("recorder.rewindPreview", json!({"runId": run, "seq": s8}))
        .await;
    assert_eq!(preview["blockedBy"], json!(agent));
    assert_eq!(
        code(
            c.call(
                "recorder.rewind",
                json!({"runId": run, "seq": s8, "confirmToken": preview["confirmToken"]}),
            )
            .await
        ),
        Some(ErrorCode::InvalidAgentState)
    );
    c.wait_tools(&agent, &run, 23).await;
    // Back to step 8 once it is idle.
    let preview = c
        .ok("recorder.rewindPreview", json!({"runId": run, "seq": s8}))
        .await;
    c.ok(
        "recorder.rewind",
        json!({"runId": run, "seq": s8, "confirmToken": preview["confirmToken"]}),
    )
    .await;
    assert_eq!(long_files(&wt), want);

    // (3) Fork at step 8 with the demo-alt agent. The summary quotes the
    // original `#long` prompt; the instruction comes last, so the fork's
    // first turn runs `#long steps=5` after echoing the primer.
    let fork = c
        .ok(
            "recorder.fork",
            json!({"runId": run, "seq": s8, "harnessId": "demo-alt", "name": "Alt",
                "prompt": "#long steps=5"}),
        )
        .await;
    let fork_agent = fork["agent"]["id"].as_str().unwrap().to_owned();
    let fork_run = fork["runId"].as_str().unwrap().to_owned();
    assert_eq!(fork["agent"]["runId"], json!(fork_run));
    let fork_path = fork["worktree"]["path"].as_str().unwrap().to_owned();
    assert_eq!(fork["agent"]["workspace"], json!(fork_path));
    assert!(
        fork["worktree"]["branch"]
            .as_str()
            .unwrap()
            .starts_with("forge/fork-alt-"),
        "{fork}"
    );
    let fp = fork_path.clone();
    let added: WorktreeEntry = match c
        .wait_event(|e| matches!(e, Event::WorktreeUpdated { worktree } if worktree.path == fp))
        .await
    {
        Event::WorktreeUpdated { worktree } => worktree,
        _ => unreachable!(),
    };
    assert_eq!(added.state, WorktreeState::Ready);
    assert!(added.managed);
    let fork_wt = PathBuf::from(&fork_path);
    let fa = fork_agent.clone();
    let fork_steps = c.wait_tools(&fork_agent, &fork_run, 5).await;
    let echo = c.transcript(&fork_agent).await;
    assert!(
        echo.contains(&format!("Primer: Forked from run {run}")),
        "{echo}"
    );
    assert!(echo.contains("(8 tool steps)"), "{echo}");
    let fork_runs = c.ok("recorder.runs", json!({"agentId": fork_agent})).await;
    assert_eq!(fork_runs[0]["forkedFrom"], json!({"runId": run, "seq": s8}));

    // The fork baseline is the step-8 state.
    let fork_base = &fork_steps[0];
    assert_eq!(fork_base["kind"], "baseline");
    assert_eq!(fork_base["snapshot"]["state"], "taken");
    let s8_step = tools.iter().find(|t| t["seq"] == json!(s8)).unwrap();
    assert_eq!(fork_base["snapshot"]["tree"], s8_step["snapshot"]["tree"]);

    // (4) The fork continued with 5 steps of its own.
    assert_eq!(tool_steps(&fork_steps).len(), 5);
    for t in tool_steps(&fork_steps) {
        assert_eq!(t["attribution"], "exact", "{t}");
    }
    let mut fork_want = want.clone();
    fork_want.extend(names("alt", 9..=13));
    assert_eq!(long_files(&fork_wt), fork_want);
    assert_eq!(long_files(&wt), want);
    let flog = std::fs::read_to_string(fork_wt.join("forge-long/log.md")).unwrap();
    assert_eq!(flog.lines().count(), 13, "{flog}");

    // (5) Blame in the fork: lines 1-8 from the source run, 9-13 from the fork.
    let blame = c
        .ok(
            "recorder.blame",
            json!({"dir": fork_path, "path": "forge-long/log.md"}),
        )
        .await;
    let origins = blame["origins"].as_array().unwrap().clone();
    let mut by_line: Vec<(u64, Value)> = Vec::new();
    for r in blame["ranges"].as_array().unwrap() {
        for line in r["start"].as_u64().unwrap()..=r["end"].as_u64().unwrap() {
            by_line.push((
                line,
                origins[r["origin"].as_u64().unwrap() as usize].clone(),
            ));
        }
    }
    assert_eq!(by_line.len(), 13, "{blame}");
    let source_tools: Vec<u64> = tools
        .iter()
        .take(8)
        .map(|t| t["seq"].as_u64().unwrap())
        .collect();
    for (line, o) in &by_line {
        assert_eq!(o["type"], "step", "line {line}: {o}");
        assert_eq!(o["kind"], "toolCall", "line {line}: {o}");
        if *line <= 8 {
            assert_eq!(o["runId"], json!(run), "line {line}");
            assert_eq!(o["agentId"], json!(agent));
            assert_eq!(
                o["seq"].as_u64().unwrap(),
                source_tools[*line as usize - 1],
                "line {line}"
            );
            assert_eq!(o["prompt"], "#long");
        } else {
            assert_eq!(o["runId"], json!(fork_run), "line {line}");
            assert_eq!(o["agentId"], json!(fork_agent));
            let prompt = o["prompt"].as_str().unwrap();
            assert!(prompt.starts_with("Forked from run"), "{prompt}");
        }
        assert!(o["reasoning"].as_str().unwrap().starts_with("Step "), "{o}");
    }

    // (6) The export's patches, applied in order to the base commit,
    // rebuild the source worktree.
    let out = c.ok("recorder.export", json!({"runId": run})).await;
    let path = PathBuf::from(out["path"].as_str().unwrap());
    assert!(
        path.starts_with(d.data_dir().join("recorder/exports")),
        "{path:?}"
    );
    let text = std::fs::read_to_string(&path).unwrap();
    let lines: Vec<Value> = text
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(lines[0]["type"], "manifest");
    assert_eq!(lines[1]["type"], "run");
    let check = scratch.path().join("check");
    git(
        scratch.path(),
        &["clone", "-q", repo.to_str().unwrap(), "check"],
    );
    git(&check, &["checkout", "-q", &base]);
    let patches: Vec<&Value> = lines.iter().filter(|l| l["type"] == "patch").collect();
    assert!(patches.len() >= 23, "{}", patches.len());
    for (i, p) in patches.iter().enumerate() {
        let f = scratch.path().join(format!("p{i}.diff"));
        std::fs::write(&f, p["patch"].as_str().expect("text patch")).unwrap();
        git(
            &check,
            &["apply", "--whitespace=nowarn", f.to_str().unwrap()],
        );
    }
    assert_eq!(tree(&check), tree(&wt));

    // Run states: both active while their agents live.
    let all = c.ok("recorder.runs", json!({})).await;
    assert_eq!(all.as_array().unwrap().len(), 2);
    let gc = c.ok("recorder.gc", json!({"dryRun": true})).await;
    assert_eq!(gc["runsPruned"], 0);

    // Stopping an agent ends its run.
    c.ok("agent.stop", json!({"id": fork_agent, "force": true}))
        .await;
    let fr = fork_run.clone();
    c.until("the fork run to end", async |c| {
        let r = c.ok("recorder.runs", json!({"agentId": fa.clone()})).await;
        r[0]["status"] == "ended" && r[0]["id"] == json!(fr)
    })
    .await;
    d.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn terminal_agent_osc133_command_step() {
    let rt = tempdir("forged-rec-pty");
    let work = tempdir("forge-rec-pty-dir");
    let d = Daemon::start(rt.path()).await;
    let mut c = d.client().await;
    let script = "printf '\\033]133;A\\007$ \\033]133;B\\007echo hi\\r\\n\\033]133;C\\007hi\\r\\n\\033]133;D;3\\007'; sleep 30";
    let info = c
        .ok(
            "agent.create",
            json!({"harnessId": "custom", "command": ["sh", "-c", script],
                "location": {"kind": "dir", "path": work.path()}}),
        )
        .await;
    let agent = info["id"].as_str().unwrap().to_owned();
    let run = info["runId"]
        .as_str()
        .expect("terminal agent has a run")
        .to_owned();
    let r = run.clone();
    c.until("an OSC 133 command step", async |c| {
        c.steps(&r).await.iter().any(|s| s["kind"] == "command")
    })
    .await;
    let steps = c.steps(&run).await;
    let cmd = steps.iter().find(|s| s["kind"] == "command").unwrap();
    assert_eq!(cmd["title"], "echo hi", "{cmd}");
    assert_eq!(cmd["detail"]["source"], "osc133");
    assert_eq!(cmd["detail"]["command"], "echo hi");
    assert_eq!(cmd["detail"]["exitCode"], 3);
    assert!(cmd["snapshot"].is_object(), "{cmd}");
    c.ok("agent.stop", json!({"id": agent, "force": true}))
        .await;
    d.stop().await;
}
