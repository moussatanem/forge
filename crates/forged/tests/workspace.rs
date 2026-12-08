//! End-to-end workspace tests: the real `forged` binary on a temp runtime
//! dir, scratch git repositories in temp dirs (no user or system git
//! config), and only the fake Demo agent.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::OnceLock;
use std::time::Duration;

use forge_protocol::PROTOCOL_VERSION;
use forge_protocol::agent::AgentStatus;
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
    /// Starts forged with `runtime` as its runtime dir (data under
    /// `<runtime>/data`), so a test can restart it on the same state.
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
                json!({"protocolVersion": PROTOCOL_VERSION, "client": {"name": "workspace-test", "version": "0"}, "token": token}),
            )
            .await
            .unwrap();
        assert!(
            hello["capabilities"]
                .as_array()
                .unwrap()
                .contains(&json!("workspace"))
        );
        c.call("subscribe", json!({"topics": ["workspace", "agents"]}))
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

    async fn wait_event(&mut self, pred: impl Fn(&Event) -> bool) -> Event {
        loop {
            if let Some(pos) = self.events.iter().position(&pred) {
                let ev = self.events.remove(pos);
                self.events.drain(..pos);
                return ev;
            }
            assert!(self.pump().await.is_none(), "unexpected response");
        }
    }

    /// Waits for `worktreeUpdated` of `path` leaving `creating`.
    async fn wait_created(&mut self, path: &str) -> WorktreeEntry {
        match self
            .wait_event(|e| {
                matches!(e, Event::WorktreeUpdated { worktree } if worktree.path == path
                    && worktree.state != WorktreeState::Creating)
            })
            .await
        {
            Event::WorktreeUpdated { worktree } => worktree,
            _ => unreachable!(),
        }
    }

    /// Creates a worktree and waits until it is ready.
    async fn create_ready(&mut self, params: Value) -> WorktreeEntry {
        let entry = self
            .call("workspace.worktrees.create", params)
            .await
            .unwrap();
        assert_eq!(entry["state"], "creating", "{entry}");
        assert!(entry["opId"].is_string());
        let path = entry["path"].as_str().unwrap().to_owned();
        let done = self.wait_created(&path).await;
        assert_eq!(done.state, WorktreeState::Ready, "{done:?}");
        done
    }

    async fn worktrees(&mut self, project: &Path, status: bool) -> Vec<Value> {
        self.call(
            "workspace.worktrees.list",
            json!({"project": project, "status": status}),
        )
        .await
        .unwrap()
        .as_array()
        .unwrap()
        .clone()
    }
}

fn code(r: Result<Value, RpcError>) -> Option<ErrorCode> {
    r.unwrap_err().error_code()
}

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

/// A repository with one commit on `main` (a.txt, gone.txt, old.txt,
/// sub/b.txt) under `<dir>/repo`; returns its canonical path.
fn make_repo(dir: &Path) -> PathBuf {
    let root = dir.join("repo");
    std::fs::create_dir_all(root.join("sub")).unwrap();
    git(&root, &["init", "-q", "-b", "main"]);
    std::fs::write(root.join("a.txt"), "one\ntwo\nthree\n").unwrap();
    std::fs::write(root.join("gone.txt"), "bye\n").unwrap();
    std::fs::write(
        root.join("old.txt"),
        (1..=20).map(|i| format!("line {i}\n")).collect::<String>(),
    )
    .unwrap();
    std::fs::write(root.join("sub/b.txt"), "b\n").unwrap();
    git(&root, &["add", "."]);
    git(&root, &["commit", "-q", "-m", "init"]);
    std::fs::canonicalize(root).unwrap()
}

fn s(p: &Path) -> String {
    p.to_string_lossy().into_owned()
}

#[tokio::test]
async fn detect_repositories() {
    let rt = tempdir("forged-ws");
    let d = Daemon::start(rt.path()).await;
    let mut c = d.client().await;
    let scratch = tempdir("forge-ws-repo");
    let repo = make_repo(scratch.path());
    let plain = std::fs::canonicalize(scratch.path()).unwrap();

    let r = c
        .call("workspace.detect", json!({"path": plain}))
        .await
        .unwrap();
    assert_eq!(r, json!({"path": s(&plain), "isRepo": false}));

    let r = c
        .call("workspace.detect", json!({"path": repo}))
        .await
        .unwrap();
    assert_eq!(r["isRepo"], true);
    assert_eq!(r["root"], json!(s(&repo)));
    assert_eq!(r["mainWorktree"], json!(s(&repo)));
    assert_eq!(r["branch"], "main");
    assert!(r.get("project").is_none());

    let r = c
        .call("workspace.detect", json!({"path": repo.join("sub")}))
        .await
        .unwrap();
    assert_eq!(r["path"], json!(s(&repo.join("sub"))));
    assert_eq!(r["root"], json!(s(&repo)));

    // A linked worktree: its own root, the main worktree as project key.
    let linked = scratch.path().join("linked");
    git(&repo, &["worktree", "add", "-q", "-b", "side", &s(&linked)]);
    let linked = std::fs::canonicalize(linked).unwrap();
    c.call("workspace.projects.add", json!({"path": linked}))
        .await
        .unwrap();
    let r = c
        .call("workspace.detect", json!({"path": linked}))
        .await
        .unwrap();
    assert_eq!(r["root"], json!(s(&linked)));
    assert_eq!(r["mainWorktree"], json!(s(&repo)));
    assert_eq!(r["branch"], "side");
    assert_eq!(r["project"], json!(s(&repo)));

    assert_eq!(
        code(
            c.call("workspace.detect", json!({"path": "relative/dir"}))
                .await
        ),
        Some(ErrorCode::InvalidParams)
    );
    d.stop().await;
}

#[tokio::test]
async fn projects_persist_and_forget() {
    use std::os::unix::fs::PermissionsExt;
    let rt = tempdir("forged-ws");
    let scratch = tempdir("forge-ws-repo");
    let repo = make_repo(scratch.path());
    let d = Daemon::start(rt.path()).await;
    let mut c = d.client().await;

    let p = c
        .call("workspace.projects.add", json!({"path": repo.join("sub")}))
        .await
        .unwrap();
    assert_eq!(p["path"], json!(s(&repo)));
    assert_eq!(p["name"], "repo");
    assert_eq!(p["defaultBase"], "main");
    assert!(p["addedAt"].as_f64().unwrap() > 0.0);
    match c
        .wait_event(|e| matches!(e, Event::ProjectAdded { .. }))
        .await
    {
        Event::ProjectAdded { project } => assert_eq!(project.path, s(&repo)),
        _ => unreachable!(),
    }
    // Idempotent: same project, no second event.
    let again = c
        .call("workspace.projects.add", json!({"path": repo}))
        .await
        .unwrap();
    assert_eq!(again, p);
    assert_eq!(
        code(
            c.call(
                "workspace.projects.add",
                json!({"path": std::fs::canonicalize(scratch.path()).unwrap()})
            )
            .await
        ),
        Some(ErrorCode::NotARepository)
    );

    let store = d.data_dir().join("workspace/projects.json");
    assert_eq!(
        std::fs::metadata(&store).unwrap().permissions().mode() & 0o777,
        0o600
    );
    assert_eq!(
        std::fs::metadata(store.parent().unwrap())
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o700
    );
    d.stop().await;

    // Restart on the same data: the project is still there.
    let d = Daemon::start(rt.path()).await;
    let mut c = d.client().await;
    let list = c.call("workspace.projects.list", json!({})).await.unwrap();
    assert_eq!(list, json!([p]));
    assert!(
        c.events
            .iter()
            .all(|e| !matches!(e, Event::ProjectAdded { .. }))
    );

    c.call("workspace.projects.remove", json!({"path": repo}))
        .await
        .unwrap();
    match c
        .wait_event(|e| matches!(e, Event::ProjectRemoved { .. }))
        .await
    {
        Event::ProjectRemoved { path } => assert_eq!(path, s(&repo)),
        _ => unreachable!(),
    }
    assert_eq!(
        c.call("workspace.projects.list", json!({})).await.unwrap(),
        json!([])
    );
    // Forgetting deletes nothing.
    assert!(repo.join("a.txt").is_file());
    assert_eq!(
        code(
            c.call("workspace.projects.remove", json!({"path": repo}))
                .await
        ),
        Some(ErrorCode::ProjectNotFound)
    );
    assert_eq!(
        code(
            c.call("workspace.worktrees.list", json!({"project": repo}))
                .await
        ),
        Some(ErrorCode::ProjectNotFound)
    );
    d.stop().await;
}

#[tokio::test]
async fn create_worktrees() {
    let rt = tempdir("forged-ws");
    let scratch = tempdir("forge-ws-repo");
    let repo = make_repo(scratch.path());
    git(&repo, &["branch", "feature"]);
    let d = Daemon::start(rt.path()).await;
    let mut c = d.client().await;
    c.call("workspace.projects.add", json!({"path": repo}))
        .await
        .unwrap();

    let entry = c
        .call(
            "workspace.worktrees.create",
            json!({"project": repo, "name": "Fix the Bug!", "base": "feature"}),
        )
        .await
        .unwrap();
    let path = entry["path"].as_str().unwrap().to_owned();
    let added = c
        .wait_event(|e| matches!(e, Event::WorktreeAdded { .. }))
        .await;
    match added {
        Event::WorktreeAdded { worktree } => {
            assert_eq!(worktree.state, WorktreeState::Creating);
            assert_eq!(worktree.path, path);
        }
        _ => unreachable!(),
    }
    let ready = c.wait_created(&path).await;
    assert_eq!(ready.state, WorktreeState::Ready);
    assert_eq!(ready.base_ref.as_deref(), Some("feature"));
    assert!(ready.managed && !ready.is_main);
    assert!(ready.op_id.is_none());
    let branch = ready.branch.clone().unwrap();
    assert!(branch.starts_with("forge/fix-the-bug-"), "{branch}");
    assert_eq!(ready.head.as_deref().map(str::len), Some(7));
    // <data>/worktrees/<repo-hash>/<slug>-<short>.
    let wt = PathBuf::from(&path);
    let root = std::fs::canonicalize(d.data_dir().join("worktrees")).unwrap();
    assert_eq!(wt.parent().unwrap().parent().unwrap(), root);
    assert!(
        wt.file_name()
            .unwrap()
            .to_string_lossy()
            .starts_with("fix-the-bug-")
    );
    assert!(wt.join("a.txt").is_file());
    assert_eq!(
        git(&wt, &["rev-parse", "HEAD"]),
        git(&repo, &["rev-parse", "feature"])
    );

    // Listed with the recorded base, after the main worktree.
    let list = c.worktrees(&repo, false).await;
    assert_eq!(list.len(), 2);
    assert_eq!(list[0]["path"], json!(s(&repo)));
    assert_eq!(list[0]["isMain"], true);
    assert_eq!(list[0]["managed"], false);
    assert_eq!(list[1]["path"], json!(path));
    assert_eq!(list[1]["baseRef"], "feature");
    assert_eq!(list[1]["state"], "ready");

    // Synchronous validation.
    assert_eq!(
        code(
            c.call(
                "workspace.worktrees.create",
                json!({"project": repo, "base": "no-such-ref"})
            )
            .await
        ),
        Some(ErrorCode::InvalidParams)
    );
    assert_eq!(
        code(
            c.call(
                "workspace.worktrees.create",
                json!({"project": repo, "branch": "bad..name"})
            )
            .await
        ),
        Some(ErrorCode::InvalidParams)
    );
    assert_eq!(
        code(
            c.call(
                "workspace.worktrees.create",
                json!({"project": repo, "branch": "main"})
            )
            .await
        ),
        Some(ErrorCode::GitError)
    );
    assert_eq!(
        code(
            c.call(
                "workspace.worktrees.create",
                json!({"project": scratch.path()})
            )
            .await
        ),
        Some(ErrorCode::ProjectNotFound)
    );
    // An explicit existing branch that is free is checked out.
    let named = c
        .create_ready(json!({"project": repo, "branch": "feature"}))
        .await;
    assert_eq!(named.branch.as_deref(), Some("feature"));

    // Failure in the background: git cannot create its worktree metadata.
    let scratch2 = tempdir("forge-ws-repo");
    let broken = make_repo(scratch2.path());
    std::fs::write(broken.join(".git/worktrees"), "not a directory").unwrap();
    c.call("workspace.projects.add", json!({"path": broken}))
        .await
        .unwrap();
    let entry = c
        .call(
            "workspace.worktrees.create",
            json!({"project": broken, "name": "doomed"}),
        )
        .await
        .unwrap();
    assert_eq!(entry["state"], "creating");
    let fpath = entry["path"].as_str().unwrap().to_owned();
    let failed = c.wait_created(&fpath).await;
    assert_eq!(failed.state, WorktreeState::Failed);
    assert!(failed.error.as_deref().is_some_and(|e| !e.is_empty()));
    assert_eq!(failed.op_id, entry["opId"].as_str().map(str::to_owned));
    // Still listed until dismissed; no branch left behind.
    let list = c.worktrees(&broken, false).await;
    assert!(
        list.iter()
            .any(|w| w["path"] == json!(fpath) && w["state"] == "failed")
    );
    assert!(!git(&broken, &["branch", "--list"]).contains("forge/doomed"));
    c.call("workspace.worktrees.remove", json!({"path": fpath}))
        .await
        .unwrap();
    c.wait_event(|e| matches!(e, Event::WorktreeRemoved { path, .. } if *path == fpath))
        .await;
    assert!(
        !c.worktrees(&broken, false)
            .await
            .iter()
            .any(|w| w["path"] == json!(fpath))
    );
    d.stop().await;
}

#[tokio::test]
async fn list_with_status() {
    let rt = tempdir("forged-ws");
    let scratch = tempdir("forge-ws-repo");
    let repo = make_repo(scratch.path());
    let d = Daemon::start(rt.path()).await;
    let mut c = d.client().await;
    c.call("workspace.projects.add", json!({"path": repo}))
        .await
        .unwrap();
    let wt = c.create_ready(json!({"project": repo})).await;
    let wt_path = PathBuf::from(&wt.path);
    std::fs::write(wt_path.join("a.txt"), "changed\n").unwrap();
    std::fs::write(wt_path.join("new.txt"), "new\n").unwrap();
    std::fs::write(wt_path.join("sub/also-new.txt"), "new\n").unwrap();

    let list = c.worktrees(&repo, true).await;
    let main = list.iter().find(|w| w["isMain"] == true).unwrap();
    assert_eq!(main["changedFiles"], 0);
    let ours = list.iter().find(|w| w["path"] == json!(wt.path)).unwrap();
    assert_eq!(ours["changedFiles"], 3);
    // Without `status`, no counts.
    let list = c.worktrees(&repo, false).await;
    assert!(list.iter().all(|w| w.get("changedFiles").is_none()));
    // All projects.
    let all = c.call("workspace.worktrees.list", json!({})).await.unwrap();
    assert_eq!(all.as_array().unwrap().len(), 2);
    d.stop().await;
}

#[tokio::test]
async fn diff_against_base() {
    let rt = tempdir("forged-ws");
    let scratch = tempdir("forge-ws-repo");
    let repo = make_repo(scratch.path());
    git(&repo, &["branch", "feature"]);
    let d = Daemon::start(rt.path()).await;
    let mut c = d.client().await;
    c.call("workspace.projects.add", json!({"path": repo}))
        .await
        .unwrap();
    let wt = c
        .create_ready(json!({"project": repo, "base": "feature"}))
        .await;
    let w = PathBuf::from(&wt.path);
    // `feature` moves on after the worktree was made: the diff is against
    // the merge base, so this commit does not show.
    std::fs::write(repo.join("later.txt"), "later\n").unwrap();
    git(&repo, &["add", "later.txt"]);
    git(&repo, &["commit", "-q", "-m", "later"]);
    git(&repo, &["branch", "-f", "feature", "main"]);

    std::fs::write(w.join("a.txt"), "one\nTWO\nthree\n").unwrap();
    std::fs::remove_file(w.join("gone.txt")).unwrap();
    git(&w, &["mv", "old.txt", "renamed.txt"]);
    std::fs::write(w.join("untracked file.txt"), "u1\nu2").unwrap();
    std::fs::write(w.join("bin.dat"), b"\x00\x01\x02binary").unwrap();
    git(&w, &["add", "bin.dat"]);

    let r = c
        .call("workspace.diff", json!({"worktree": wt.path}))
        .await
        .unwrap();
    assert_eq!(r["worktree"], json!(wt.path));
    assert_eq!(r["base"], "feature");
    let first = git(&repo, &["rev-parse", "main~1"]);
    assert_eq!(r["mergeBase"], json!(first.trim()));
    assert!(r.get("truncated").is_none(), "{r}");
    let files = r["files"].as_array().unwrap();
    let get = |p: &str| {
        files
            .iter()
            .find(|f| f["path"] == p)
            .unwrap_or_else(|| panic!("{p} missing in {files:?}"))
    };
    let a = get("a.txt");
    assert_eq!(a["status"], "modified");
    assert_eq!(
        (a["additions"].as_u64(), a["deletions"].as_u64()),
        (Some(1), Some(1))
    );
    let hunk = &a["hunks"][0];
    assert!(
        hunk["header"]
            .as_str()
            .unwrap()
            .starts_with("@@ -1,3 +1,3 @@")
    );
    let lines = hunk["lines"].as_array().unwrap();
    assert!(lines.contains(&json!({"kind": "del", "text": "two", "oldNo": 2})));
    assert!(lines.contains(&json!({"kind": "add", "text": "TWO", "newNo": 2})));
    assert_eq!(get("gone.txt")["status"], "deleted");
    let ren = get("renamed.txt");
    assert_eq!(ren["status"], "renamed");
    assert_eq!(ren["oldPath"], "old.txt");
    let u = get("untracked file.txt");
    assert_eq!(u["status"], "untracked");
    assert_eq!(u["additions"], 2);
    let ulines = u["hunks"][0]["lines"].as_array().unwrap();
    assert_eq!(ulines.last().unwrap()["kind"], "noNewline");
    let b = get("bin.dat");
    assert_eq!(b["binary"], true);
    assert_eq!(b["status"], "added");
    assert!(b.get("hunks").is_none());
    assert!(files.iter().all(|f| f["path"] != "later.txt"));

    // Paths filter.
    let r = c
        .call(
            "workspace.diff",
            json!({"worktree": wt.path, "paths": ["a.txt", "untracked file.txt"]}),
        )
        .await
        .unwrap();
    let names: Vec<&str> = r["files"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| f["path"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["a.txt", "untracked file.txt"]);

    // Summary only: counts, no hunks.
    let r = c
        .call(
            "workspace.diff",
            json!({"worktree": wt.path, "summaryOnly": true}),
        )
        .await
        .unwrap();
    assert!(
        r["files"]
            .as_array()
            .unwrap()
            .iter()
            .all(|f| f.get("hunks").is_none())
    );
    assert_eq!(
        r["files"]
            .as_array()
            .unwrap()
            .iter()
            .find(|f| f["path"] == "a.txt")
            .unwrap()["additions"],
        1
    );

    // Explicit base.
    let r = c
        .call(
            "workspace.diff",
            json!({"worktree": wt.path, "base": "main"}),
        )
        .await
        .unwrap();
    assert_eq!(r["base"], "main");
    assert_eq!(
        code(
            c.call(
                "workspace.diff",
                json!({"worktree": wt.path, "base": "nope"})
            )
            .await
        ),
        Some(ErrorCode::InvalidParams)
    );
    assert_eq!(
        code(
            c.call(
                "workspace.diff",
                json!({"worktree": wt.path, "paths": ["../x"]})
            )
            .await
        ),
        Some(ErrorCode::InvalidParams)
    );
    assert_eq!(
        code(
            c.call("workspace.diff", json!({"worktree": scratch.path()}))
                .await
        ),
        Some(ErrorCode::WorktreeNotFound)
    );

    // Over the per-file budget: listed, no hunks, truncated; the reply fits.
    let big: String = (0..6000).map(|i| format!("big line {i}\n")).collect();
    std::fs::write(w.join("big.txt"), big).unwrap();
    git(&w, &["add", "big.txt"]);
    let r = c
        .call("workspace.diff", json!({"worktree": wt.path}))
        .await
        .unwrap();
    assert_eq!(r["truncated"], true);
    let bigf = r["files"]
        .as_array()
        .unwrap()
        .iter()
        .find(|f| f["path"] == "big.txt")
        .unwrap()
        .clone();
    assert_eq!(bigf["truncated"], true);
    assert_eq!(bigf["additions"], 6000);
    assert!(bigf.get("hunks").is_none());

    // The main worktree diffs against the repository default.
    let r = c
        .call("workspace.diff", json!({"worktree": repo}))
        .await
        .unwrap();
    assert_eq!(r["base"], "main");
    assert_eq!(r["files"], json!([]));
    d.stop().await;
}

#[tokio::test]
async fn remove_rules() {
    let rt = tempdir("forged-ws");
    let scratch = tempdir("forge-ws-repo");
    let repo = make_repo(scratch.path());
    let d = Daemon::start(rt.path()).await;
    let mut c = d.client().await;
    c.call("workspace.projects.add", json!({"path": repo}))
        .await
        .unwrap();

    // The main worktree and worktrees Forge did not make are refused.
    assert_eq!(
        code(
            c.call("workspace.worktrees.remove", json!({"path": repo}))
                .await
        ),
        Some(ErrorCode::InvalidParams)
    );
    let manual = scratch.path().join("manual");
    git(
        &repo,
        &["worktree", "add", "-q", "-b", "manual", &s(&manual)],
    );
    let e = c
        .call(
            "workspace.worktrees.remove",
            json!({"path": manual, "force": true}),
        )
        .await
        .unwrap_err();
    assert_eq!(e.error_code(), Some(ErrorCode::InvalidParams));
    assert!(e.message.contains("not created by Forge"), "{}", e.message);
    assert!(manual.join("a.txt").is_file());
    assert_eq!(
        code(
            c.call(
                "workspace.worktrees.remove",
                json!({"path": scratch.path().join("nowhere")})
            )
            .await
        ),
        Some(ErrorCode::WorktreeNotFound)
    );

    let wt = c.create_ready(json!({"project": repo})).await;
    let w = PathBuf::from(&wt.path);
    let branch = wt.branch.clone().unwrap();

    // Dirty: refused with the files listed.
    std::fs::write(w.join("a.txt"), "dirty\n").unwrap();
    let e = c
        .call("workspace.worktrees.remove", json!({"path": wt.path}))
        .await
        .unwrap_err();
    assert_eq!(e.error_code(), Some(ErrorCode::GitError));
    let dirty = e.data.unwrap()["dirty"].clone();
    assert_eq!(dirty, json!([s(&w.join("a.txt"))]));
    git(&w, &["checkout", "--", "a.txt"]);

    // Busy: a terminal grouped under it.
    let sess = c
        .call(
            "session.create",
            json!({"size": {"cols": 80, "rows": 24}, "command": ["sh", "-c", "sleep 30"], "workspace": wt.path}),
        )
        .await
        .unwrap();
    let e = c
        .call("workspace.worktrees.remove", json!({"path": wt.path}))
        .await
        .unwrap_err();
    assert_eq!(e.error_code(), Some(ErrorCode::WorktreeBusy));
    assert_eq!(e.data.unwrap()["sessions"], json!([sess["id"]]));
    assert!(w.is_dir());

    // deleteBranch is refused for a branch Forge did not create.
    git(&repo, &["branch", "kept"]);
    let named = c
        .create_ready(json!({"project": repo, "branch": "kept"}))
        .await;
    assert_eq!(
        code(
            c.call(
                "workspace.worktrees.remove",
                json!({"path": named.path, "deleteBranch": true})
            )
            .await
        ),
        Some(ErrorCode::InvalidParams)
    );

    // Forced (the terminal still runs): removed, branch deleted on request.
    c.call(
        "workspace.worktrees.remove",
        json!({"path": wt.path, "force": true, "deleteBranch": true}),
    )
    .await
    .unwrap();
    let removing = c
        .wait_event(
            |e| matches!(e, Event::WorktreeUpdated { worktree } if worktree.path == wt.path),
        )
        .await;
    assert!(
        matches!(removing, Event::WorktreeUpdated { worktree } if worktree.state == WorktreeState::Removing)
    );
    match c
        .wait_event(|e| matches!(e, Event::WorktreeRemoved { .. }))
        .await
    {
        Event::WorktreeRemoved { project, path } => {
            assert_eq!(project, s(&repo));
            assert_eq!(path, wt.path);
        }
        _ => unreachable!(),
    }
    assert!(!w.exists());
    assert!(!git(&repo, &["branch", "--list"]).contains(&branch));
    assert!(
        !c.worktrees(&repo, false)
            .await
            .iter()
            .any(|x| x["path"] == json!(wt.path))
    );
    assert_eq!(
        code(
            c.call("workspace.worktrees.remove", json!({"path": wt.path}))
                .await
        ),
        Some(ErrorCode::WorktreeNotFound)
    );
    d.stop().await;
}

#[tokio::test]
async fn session_workspace_tag() {
    let rt = tempdir("forged-ws");
    let scratch = tempdir("forge-ws-repo");
    let repo = make_repo(scratch.path());
    let d = Daemon::start(rt.path()).await;
    let mut c = d.client().await;
    c.call("workspace.projects.add", json!({"path": repo}))
        .await
        .unwrap();
    let wt = c.create_ready(json!({"project": repo})).await;

    // A non-canonical spelling is echoed canonical; the cwd defaults to it.
    let spelled = format!("{}/sub/..", wt.path);
    let info = c
        .call(
            "session.create",
            json!({"size": {"cols": 80, "rows": 24}, "command": ["sh", "-c", "sleep 30"], "workspace": spelled}),
        )
        .await
        .unwrap();
    assert_eq!(info["workspace"], json!(wt.path));
    assert_eq!(info["cwd"], json!(wt.path));
    // An explicit cwd wins.
    let info = c
        .call(
            "session.create",
            json!({"size": {"cols": 80, "rows": 24}, "command": ["sh", "-c", "sleep 30"],
                "workspace": wt.path, "cwd": repo.join("sub")}),
        )
        .await
        .unwrap();
    assert_eq!(info["workspace"], json!(wt.path));
    assert_eq!(info["cwd"], json!(s(&repo.join("sub"))));
    let list = c.call("session.list", json!({})).await.unwrap();
    assert_eq!(
        list.as_array()
            .unwrap()
            .iter()
            .filter(|s| s["workspace"] == json!(wt.path))
            .count(),
        2
    );
    // Plain shells carry no tag; a missing directory is refused.
    let info = c
        .call(
            "session.create",
            json!({"size": {"cols": 80, "rows": 24}, "command": ["sh", "-c", "sleep 30"], "cwd": repo}),
        )
        .await
        .unwrap();
    assert!(info.get("workspace").is_none());
    assert_eq!(
        code(
            c.call(
                "session.create",
                json!({"size": {"cols": 80, "rows": 24}, "workspace": repo.join("missing")}),
            )
            .await
        ),
        Some(ErrorCode::InvalidParams)
    );
    d.stop().await;
}

#[tokio::test]
async fn agent_in_project_worktree() {
    let rt = tempdir("forged-ws");
    let scratch = tempdir("forge-ws-repo");
    let repo = make_repo(scratch.path());
    let d = Daemon::start(rt.path()).await;
    let mut c = d.client().await;
    c.call("workspace.projects.add", json!({"path": repo}))
        .await
        .unwrap();
    let wt = c.create_ready(json!({"project": repo})).await;
    let w = PathBuf::from(&wt.path);

    // Composer flow (D-046): a Dir agent in the project's worktree.
    let info = c
        .call(
            "agent.create",
            json!({"harnessId": "demo", "location": {"kind": "dir", "path": w.join("sub")}}),
        )
        .await
        .unwrap();
    assert_eq!(info["workspace"], json!(wt.path));
    assert!(info.get("worktree").is_none());
    let id = info["id"].as_str().unwrap().to_owned();
    c.wait_event(|e| {
        matches!(e, Event::AgentStatusChanged { id: i, status, .. } if i.0 == id && *status == AgentStatus::Idle)
    })
    .await;
    // The worktree is busy while the agent lives.
    assert_eq!(
        code(
            c.call("workspace.worktrees.remove", json!({"path": wt.path}))
                .await
        ),
        Some(ErrorCode::WorktreeBusy)
    );
    // Removing the agent never deletes a project worktree.
    c.call("agent.stop", json!({"id": id, "force": true}))
        .await
        .unwrap();
    c.call("agent.remove", json!({"id": id, "removeWorktree": true}))
        .await
        .unwrap();
    assert!(w.join("a.txt").is_file());
    assert!(
        c.worktrees(&repo, false)
            .await
            .iter()
            .any(|x| x["path"] == json!(wt.path))
    );

    // A Dir agent outside any repository has no workspace.
    let plain = tempdir("forge-ws-plain");
    let info = c
        .call(
            "agent.create",
            json!({"harnessId": "demo", "location": {"kind": "dir", "path": plain.path()}}),
        )
        .await
        .unwrap();
    assert!(info.get("workspace").is_none());
    // Nothing live is left in the worktree: it can go now.
    c.call("workspace.worktrees.remove", json!({"path": wt.path}))
        .await
        .unwrap();
    d.stop().await;
}
