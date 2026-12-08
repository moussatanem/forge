//! Integration tests of the [`Recorder`] facade: runs recorded from
//! observations, snapshot scheduling, rewind, fork, blame, export and GC, in
//! throwaway directories with no user or system git config.

#![allow(clippy::expect_used, clippy::unwrap_used)] // test helpers panic on setup failure

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use forge_protocol::agent::{
    AgentStatus, AgentUpdate, AgentUpdateRecord, HarnessKind, ToolCall, ToolCallStatus,
    ToolCallUpdate, ToolKind,
};
use forge_protocol::recorder::{
    Attribution, BlameOrigin, RunStatus, SnapshotState, StepDiffBase, StepKind,
};
use forge_recorder::{
    Limits, Observation, Recorder, RecorderError, RecorderEvent, RunFilter, RunStart, now_ms,
};

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .args(args)
        .current_dir(dir)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_AUTHOR_NAME", "Test")
        .env("GIT_AUTHOR_EMAIL", "test@example.invalid")
        .env("GIT_COMMITTER_NAME", "Test")
        .env("GIT_COMMITTER_EMAIL", "test@example.invalid")
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .output()
        .expect("run git");
    assert!(
        out.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

fn repo(dir: &Path) -> PathBuf {
    let root = dir.join("repo");
    std::fs::create_dir_all(&root).unwrap();
    git(&root, &["init", "-q", "-b", "main"]);
    std::fs::write(root.join("README.md"), "readme\n").unwrap();
    git(&root, &["add", "."]);
    git(&root, &["commit", "-q", "-m", "init"]);
    std::fs::canonicalize(root).unwrap()
}

struct Agent {
    rec: Recorder,
    run: forge_protocol::recorder::RunId,
    dir: PathBuf,
    useq: u32,
}

impl Agent {
    fn up(&mut self, update: AgentUpdate) {
        self.useq += 1;
        let at = now_ms();
        self.rec.observe_at(
            &self.run,
            at,
            Observation::Update(AgentUpdateRecord {
                seq: self.useq,
                at,
                update,
                truncated: None,
            }),
        );
    }

    fn status(&mut self, s: AgentStatus) {
        self.rec.observe(&self.run, Observation::Status(s));
    }

    /// One edit tool call that appends `line` to log.md and writes `file`.
    async fn edit(&mut self, n: u32) {
        let id = format!("t{n}");
        self.up(AgentUpdate::ThoughtChunk {
            text: format!("step {n} thinking"),
        });
        self.up(AgentUpdate::ToolCall(ToolCall {
            tool_call_id: id.clone(),
            title: format!("Write f{n}.txt"),
            tool_kind: ToolKind::Edit,
            status: ToolCallStatus::InProgress,
            locations: Vec::new(),
            content: Vec::new(),
            command: None,
        }));
        // Let the task see the start before the files change.
        self.rec.sync(&self.run).await;
        std::fs::write(self.dir.join(format!("f{n}.txt")), format!("{n}\n")).unwrap();
        let mut log = std::fs::read_to_string(self.dir.join("log.md")).unwrap_or_default();
        log.push_str(&format!("line {n}\n"));
        std::fs::write(self.dir.join("log.md"), log).unwrap();
        self.up(AgentUpdate::ToolCallUpdate(ToolCallUpdate {
            tool_call_id: id,
            title: None,
            tool_kind: None,
            status: Some(ToolCallStatus::Completed),
            locations: None,
            content: None,
            command: None,
        }));
        // A filesChanged right after (as the daemon sends): must not take a
        // snapshot during the turn.
        self.up(AgentUpdate::FilesChanged {
            paths: vec![self.dir.join(format!("f{n}.txt")).display().to_string()],
        });
        self.up(AgentUpdate::AgentMessageChunk {
            text: format!("done {n}"),
        });
    }
}

type Events = Arc<Mutex<Vec<RecorderEvent>>>;

async fn open(root: &Path) -> (Recorder, Events) {
    let rec = Recorder::open(root, Limits::default()).await.unwrap();
    assert_eq!(rec.disabled_reason(), None);
    let events: Events = Arc::default();
    let e = events.clone();
    rec.set_sink(Arc::new(move |ev| e.lock().unwrap().push(ev)));
    (rec, events)
}

fn start(dir: &Path, agent: &str, base: Option<String>) -> RunStart {
    RunStart {
        agent_id: agent.into(),
        agent_name: format!("Agent {agent}"),
        harness_id: "demo".into(),
        harness_kind: HarnessKind::Demo,
        dir: dir.to_path_buf(),
        worktree: None,
        base_commit: base,
        forked_from: None,
        started_at: now_ms(),
        extra_excludes: Vec::new(),
        fork: None,
    }
}

fn files(dir: &Path) -> Vec<String> {
    let mut v: Vec<String> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|n| n != ".git")
        .collect();
    v.sort();
    v
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn records_rewinds_forks_blames_exports() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = repo(tmp.path());
    let base = git(&dir, &["rev-parse", "HEAD"]);
    let root = tmp.path().join("data/recorder");
    let (rec, events) = open(&root).await;

    let info = rec
        .start_run(start(&dir, "a1", Some(base.clone())))
        .await
        .unwrap();
    assert_eq!(info.status, RunStatus::Active);
    let mut a = Agent {
        rec: rec.clone(),
        run: info.id.clone(),
        dir: dir.clone(),
        useq: 0,
    };
    a.rec.observe(
        &a.run,
        Observation::PromptSent {
            text: "do five things".into(),
        },
    );
    a.status(AgentStatus::Working);
    a.up(AgentUpdate::UserMessage {
        text: "do five things".into(),
    });
    for n in 1..=5 {
        a.edit(n).await;
    }
    a.status(AgentStatus::Idle);
    rec.sync(&a.run).await;

    let (steps, more) = rec.steps(&a.run, None, 200, None).await.unwrap();
    assert!(!more);
    let tools: Vec<_> = steps
        .iter()
        .filter(|s| s.kind == StepKind::ToolCall)
        .collect();
    assert_eq!(tools.len(), 5, "{steps:#?}");
    for (i, t) in tools.iter().enumerate() {
        let snap = t.snapshot.as_ref().unwrap();
        assert_eq!(snap.state, SnapshotState::Taken, "{t:#?}");
        assert_eq!(t.attribution, Some(Attribution::Exact));
        let n = i + 1;
        assert!(t.paths.contains(&format!("f{n}.txt")), "{:?}", t.paths);
        assert!(t.prompt_seq.is_some());
    }
    // One user message step (prompt deduplicated against its echo).
    assert_eq!(
        steps
            .iter()
            .filter(|s| s.kind == StepKind::Message && s.title == "do five things")
            .count(),
        1
    );
    {
        let ev = events.lock().unwrap();
        assert!(
            ev.iter()
                .any(|e| matches!(e, RecorderEvent::StepAdded { .. }))
        );
        assert!(
            ev.iter()
                .any(|e| matches!(e, RecorderEvent::StepUpdated { .. }))
        );
        assert!(ev.iter().any(|e| matches!(e, RecorderEvent::RunChanged(_))));
    }

    // Diff of tool step 3: f3.txt added, log.md one line more.
    let s3 = tools[2].seq;
    let d = rec
        .step_diff(&a.run, s3, StepDiffBase::Previous, 1 << 20)
        .await
        .unwrap();
    let mut paths: Vec<_> = d.files.iter().map(|f| f.path.clone()).collect();
    paths.sort();
    assert_eq!(paths, vec!["f3.txt", "log.md"]);
    let now = rec
        .step_diff(&a.run, s3, StepDiffBase::Current, 1 << 20)
        .await
        .unwrap();
    assert!(now.files.iter().any(|f| f.path == "f5.txt"));

    // Rewind to tool step 2.
    let s2 = tools[1].seq;
    let preview = rec.rewind_preview(&a.run, s2).await.unwrap();
    assert!(preview.files.iter().any(|f| f.path == "f4.txt"));
    let stale = format!(
        "{}0",
        &preview.confirm_token[..preview.confirm_token.len() - 1]
    );
    let err = rec.rewind(&a.run, s2, &stale).await.unwrap_err();
    assert!(
        matches!(
            err,
            RecorderError::Shadow(forge_recorder::shadow::ShadowError::RewindConflict { .. })
        ),
        "{err}"
    );
    let r = rec
        .rewind(&a.run, s2, &preview.confirm_token)
        .await
        .unwrap();
    assert_eq!(files(&dir), vec!["README.md", "f1.txt", "f2.txt", "log.md"]);
    assert_eq!(
        std::fs::read_to_string(dir.join("log.md")).unwrap(),
        "line 1\nline 2\n"
    );
    let rw = rec.step(&a.run, r.rewind_seq).await.unwrap();
    assert_eq!(rw.kind, StepKind::Rewind);
    assert_eq!(rec.run(&a.run).unwrap().head_seq, Some(s2));

    // Fork at tool step 2 into a plain directory.
    let fork_dir = tmp.path().join("fork");
    std::fs::create_dir_all(&fork_dir).unwrap();
    let prepared = rec
        .prepare_fork(&a.run, s2, &fork_dir, vec!["/forge-fork-context.md".into()])
        .await
        .unwrap();
    assert_eq!(
        files(&fork_dir),
        vec!["README.md", "f1.txt", "f2.txt", "log.md"]
    );
    let summary = rec.fork_summary(&a.run, s2).await.unwrap();
    assert!(
        summary.starts_with(&format!(
            "Forked from run {} of Agent a1 at step {s2} (2 tool steps).",
            a.run
        )),
        "{summary}"
    );
    let mut fs = start(&fork_dir, "a2", Some(base.clone()));
    fs.extra_excludes = vec!["/forge-fork-context.md".into()];
    fs.fork = Some(prepared);
    let finfo = rec.start_run(fs).await.unwrap();
    assert_eq!(finfo.forked_from.as_ref().unwrap().seq, s2);
    std::fs::write(fork_dir.join("forge-fork-context.md"), "primer").unwrap();
    let mut b = Agent {
        rec: rec.clone(),
        run: finfo.id.clone(),
        dir: std::fs::canonicalize(&fork_dir).unwrap(),
        useq: 0,
    };
    b.status(AgentStatus::Working);
    b.up(AgentUpdate::UserMessage {
        text: "continue".into(),
    });
    b.edit(3).await;
    b.status(AgentStatus::Idle);
    rec.sync(&b.run).await;
    let (bsteps, _) = rec.steps(&b.run, None, 200, None).await.unwrap();
    let btool = bsteps
        .iter()
        .find(|s| s.kind == StepKind::ToolCall)
        .unwrap();
    assert_eq!(btool.attribution, Some(Attribution::Exact));
    assert!(
        !btool.paths.iter().any(|p| p.contains("forge-fork-context")),
        "{:?}",
        btool.paths
    );

    // Blame in the fork: lines 1-2 from the source run, 3 from the fork.
    let blame = rec.blame(&b.dir, "log.md").await.unwrap();
    let origin_of = |line: u32| {
        let r = blame
            .ranges
            .iter()
            .find(|r| r.start <= line && line <= r.end)
            .unwrap();
        blame.origins[r.origin as usize].clone()
    };
    for (line, run, tool) in [(1, &a.run, 0usize), (2, &a.run, 1), (3, &b.run, 0)] {
        match origin_of(line) {
            BlameOrigin::Step {
                run_id,
                seq,
                kind,
                reasoning,
                ..
            } => {
                assert_eq!(&run_id, run, "line {line}");
                assert_eq!(kind, StepKind::ToolCall);
                let want = if run == &a.run {
                    tools[tool].seq
                } else {
                    btool.seq
                };
                assert_eq!(seq, want, "line {line}");
                assert!(reasoning.unwrap().contains("thinking"));
            }
            other => panic!("line {line}: {other:?}"),
        }
    }
    let readme = rec.blame(&b.dir, "README.md").await.unwrap();
    assert!(matches!(readme.origins[0], BlameOrigin::Base), "{readme:?}");

    // End both runs: the end record follows the final snapshot.
    let ended = rec.end_run(&b.run).await.unwrap();
    assert_eq!(ended.status, RunStatus::Ended);
    let ended = rec.end_run(&a.run).await.unwrap();
    assert_eq!(ended.status, RunStatus::Ended);
    assert!(rec.end_run(&a.run).await.is_none());

    // Export of the fork reproduces its final tree from its base tree.
    let out = rec.export(&b.run, None).await.unwrap();
    assert!(out.path.starts_with(root.join("exports").to_str().unwrap()));
    let text = std::fs::read_to_string(&out.path).unwrap();
    let patches: Vec<serde_json::Value> = text
        .lines()
        .map(|l| serde_json::from_str::<serde_json::Value>(l).unwrap())
        .filter(|v| v["type"] == "patch")
        .collect();
    assert_eq!(patches.len(), 1);
    // Rebuild the fork's base tree, then apply the exported patch.
    let check = tmp.path().join("check");
    std::fs::create_dir_all(&check).unwrap();
    for f in ["README.md", "f1.txt", "f2.txt"] {
        std::fs::copy(fork_dir.join(f), check.join(f)).unwrap();
    }
    std::fs::write(check.join("log.md"), "line 1\nline 2\n").unwrap();
    git(&check, &["init", "-q"]);
    let patch = tmp.path().join("p.diff");
    std::fs::write(&patch, patches[0]["patch"].as_str().unwrap()).unwrap();
    git(&check, &["apply", patch.to_str().unwrap()]);
    for f in ["log.md", "f3.txt"] {
        assert_eq!(
            std::fs::read_to_string(check.join(f)).unwrap(),
            std::fs::read_to_string(fork_dir.join(f)).unwrap()
        );
    }

    // Rewind of an ended run is recorded in its log.
    let preview = rec.rewind_preview(&b.run, 1).await.unwrap();
    let r = rec.rewind(&b.run, 1, &preview.confirm_token).await.unwrap();
    assert!(!fork_dir.join("f3.txt").exists());
    assert_eq!(
        rec.step(&b.run, r.rewind_seq).await.unwrap().kind,
        StepKind::Rewind
    );

    // Runs listed per agent; GC dry run keeps everything.
    assert_eq!(
        rec.runs(&RunFilter {
            agent: Some("a2".into()),
            worktree: None
        })
        .len(),
        1
    );
    let report = rec.gc(true).await.unwrap();
    assert_eq!(report.runs_pruned, 0);

    // Reopening finds both runs ended.
    drop(rec);
    let (again, _) = open(&root).await;
    let runs = again.runs(&RunFilter::default());
    assert_eq!(runs.len(), 2);
    assert!(runs.iter().all(|r| r.status == RunStatus::Ended));
    assert_eq!(
        again.step(&b.run, r.rewind_seq).await.unwrap().kind,
        StepKind::Rewind
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn catch_up_snapshots_never_take_a_steps_edits() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = repo(tmp.path());
    let root = tmp.path().join("rec");
    let limits = Limits {
        snapshot_debounce: Duration::from_secs(30),
        ..Limits::default()
    };
    let rec = Recorder::open(&root, limits).await.unwrap();
    let info = rec.start_run(start(&dir, "a", None)).await.unwrap();
    let mut a = Agent {
        rec: rec.clone(),
        run: info.id.clone(),
        dir: dir.clone(),
        useq: 0,
    };
    assert_eq!(git_count(&root), 1);
    // A change made during a turn outside any tool call: the turn-end
    // catch-up is taken at once (no step owns it).
    a.status(AgentStatus::Working);
    a.up(AgentUpdate::UserMessage { text: "hi".into() });
    std::fs::write(dir.join("x.txt"), "x").unwrap();
    a.up(AgentUpdate::AgentMessageChunk { text: "ok".into() });
    a.status(AgentStatus::Idle);
    rec.sync(&a.run).await;
    assert_eq!(git_count(&root), 2);

    // A change between turns reported by filesChanged waits out the
    // debounce; new activity drops it rather than racing the agent.
    std::fs::write(dir.join("y.txt"), "y").unwrap();
    a.up(AgentUpdate::FilesChanged {
        paths: vec![dir.join("y.txt").display().to_string()],
    });
    a.rec.observe(
        &a.run,
        Observation::PromptSent {
            text: "again".into(),
        },
    );
    a.status(AgentStatus::Working);
    rec.sync(&a.run).await;
    assert_eq!(git_count(&root), 2);
    a.edit(1).await;
    a.status(AgentStatus::Idle);
    rec.sync(&a.run).await;
    let (steps, _) = rec.steps(&a.run, None, 100, None).await.unwrap();
    let t = steps.iter().find(|s| s.kind == StepKind::ToolCall).unwrap();
    assert_eq!(t.attribution, Some(Attribution::Exact));
    assert_eq!(t.snapshot.as_ref().unwrap().state, SnapshotState::Taken);
    assert!(t.paths.contains(&"f1.txt".to_owned()), "{:?}", t.paths);
    assert!(!t.paths.contains(&"x.txt".to_owned()), "{:?}", t.paths);
    rec.end_run(&a.run).await.unwrap();
}

/// Commits reachable from any ref of the only shadow under `root`.
fn git_count(root: &Path) -> usize {
    let shadow_dir = root.join("shadow");
    let Ok(rd) = std::fs::read_dir(&shadow_dir) else {
        return 0;
    };
    let Some(git_dir) = rd.flatten().map(|e| e.path()).next() else {
        return 0;
    };
    let out = Command::new("git")
        .args([
            "--git-dir",
            git_dir.to_str().unwrap(),
            "rev-list",
            "--all",
            "--count",
        ])
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .output()
        .unwrap();
    String::from_utf8_lossy(&out.stdout)
        .trim()
        .parse()
        .unwrap_or(0)
}

#[tokio::test]
async fn disabled_recorder_refuses_and_lists_nothing() {
    let tmp = tempfile::tempdir().unwrap();
    let rec = Recorder::disabled(tmp.path(), Limits::default(), "git missing");
    assert_eq!(rec.disabled_reason(), Some("git missing"));
    assert!(rec.runs(&RunFilter::default()).is_empty());
    let err = rec
        .start_run(start(tmp.path(), "a", None))
        .await
        .unwrap_err();
    assert!(matches!(err, RecorderError::Disabled(_)), "{err}");
}
