#![allow(clippy::unwrap_used, clippy::expect_used)]

use super::*;
use forge_protocol::agent::HarnessKind;
use forge_protocol::recorder::MessageRole;

fn info(id: &str) -> RunInfo {
    RunInfo {
        id: RunId(id.into()),
        agent_id: "ag".into(),
        agent_name: "Demo".into(),
        harness_id: "demo".into(),
        harness_kind: HarnessKind::Demo,
        dir: "/w".into(),
        worktree: None,
        base_commit: None,
        started_at: 1.0,
        ended_at: None,
        status: RunStatus::Active,
        step_count: 0,
        head_seq: None,
        forked_from: None,
    }
}

fn msg(seq: u32, text: &str) -> StepInfo {
    StepInfo {
        seq,
        at: f64::from(seq) * 10.0,
        end_at: None,
        kind: StepKind::Message,
        turn: 1,
        title: text.chars().take(20).collect(),
        detail: StepDetail::Message {
            role: MessageRole::Agent,
            text: text.into(),
        },
        snapshot: None,
        paths: Vec::new(),
        attribution: None,
        covered_seqs: None,
        prompt_seq: None,
        truncated: None,
    }
}

fn file_change(seq: u32) -> StepInfo {
    StepInfo {
        kind: StepKind::FileChange,
        detail: StepDetail::FileChange { excerpt: None },
        ..msg(seq, "burst")
    }
}

fn taken(commit: &str) -> SnapshotInfo {
    SnapshotInfo {
        state: SnapshotState::Taken,
        commit: Some(commit.into()),
        tree: Some(format!("tree-{commit}")),
        files: 1,
        insertions: 2,
        deletions: 0,
        skipped_paths: None,
        reason: None,
    }
}

fn open(root: &Path) -> RunLog {
    RunLog::open(root, Limits::default()).unwrap()
}

#[test]
fn round_trip_through_reopen() {
    let tmp = tempfile::tempdir().unwrap();
    let id = RunId::from("run-1");
    {
        let mut log = open(tmp.path());
        log.create_run(info("run-1")).unwrap();
        assert!(matches!(
            log.create_run(info("run-1")),
            Err(RecorderError::RunExists(_))
        ));
        log.append_step(&id, msg(1, "hello")).unwrap();
        log.append_step(&id, file_change(2)).unwrap();
        log.append_step(&id, file_change(3)).unwrap();
        let updated = log
            .record_snapshot(&id, &[3, 2], taken("c1"), vec!["a.txt".into()])
            .unwrap();
        assert_eq!(updated.len(), 2);
        assert!(
            updated
                .iter()
                .all(|s| s.attribution == Some(Attribution::Merged))
        );
        assert_eq!(updated[0].covered_seqs, Some(vec![2, 3]));
        assert!(matches!(
            log.record_snapshot(&id, &[9], taken("c2"), Vec::new()),
            Err(RecorderError::StepNotFound { seq: 9, .. })
        ));
        assert_eq!(log.run(&id).unwrap().head_seq, Some(3));
        let ended = log.end_run(&id, 99.0).unwrap();
        assert_eq!(ended.status, RunStatus::Ended);
        assert_eq!(ended.step_count, 3);
        assert!(matches!(
            log.append_step(&id, msg(4, "late")),
            Err(RecorderError::RunEnded(_))
        ));
    }
    let mut log = open(tmp.path());
    let r = log.run(&id).unwrap().clone();
    assert_eq!(r.status, RunStatus::Ended);
    assert_eq!(
        (r.ended_at, r.step_count, r.head_seq),
        (Some(99.0), 3, Some(3))
    );
    let steps = log.steps(&id).unwrap().to_vec();
    assert_eq!(
        steps.iter().map(|s| s.seq).collect::<Vec<_>>(),
        vec![1, 2, 3]
    );
    assert_eq!(steps[0], msg(1, "hello"));
    assert_eq!(steps[1].paths, vec!["a.txt"]);
    assert_eq!(steps[2].snapshot, Some(taken("c1")));
    // GC marks taken snapshots pruned, on an ended run too.
    log.record_gc(&id, &[]).unwrap();
    let s = log.step(&id, 2).unwrap();
    assert_eq!(s.snapshot.unwrap().state, SnapshotState::Gced);
    let mut log = open(tmp.path());
    assert_eq!(
        log.step(&id, 3).unwrap().snapshot.unwrap().state,
        SnapshotState::Gced
    );
    assert!(matches!(
        log.step(&id, 7),
        Err(RecorderError::StepNotFound { seq: 7, .. })
    ));
    assert!(matches!(
        log.steps(&RunId::from("nope")),
        Err(RecorderError::RunNotFound(_))
    ));
}

#[test]
fn single_step_snapshot_is_exact() {
    let tmp = tempfile::tempdir().unwrap();
    let id = RunId::from("r");
    let mut log = open(tmp.path());
    log.create_run(info("r")).unwrap();
    log.append_step(&id, msg(1, "x")).unwrap();
    let s = log
        .record_snapshot(&id, &[1], taken("c"), vec!["p".into()])
        .unwrap();
    assert_eq!(s[0].attribution, Some(Attribution::Exact));
    assert_eq!(s[0].covered_seqs, None);
    assert_eq!(s[0].paths, vec!["p"]);
}

#[test]
fn torn_last_line_is_ignored_and_run_recovered() {
    let tmp = tempfile::tempdir().unwrap();
    let id = RunId::from("torn");
    let path;
    {
        let mut log = open(tmp.path());
        log.create_run(info("torn")).unwrap();
        log.append_step(&id, msg(1, "one")).unwrap();
        log.append_step(&id, msg(2, "two")).unwrap();
        path = log.path(&id);
        // Simulate a crash: no end record, half a line written.
    }
    let mut f = OpenOptions::new().append(true).open(&path).unwrap();
    f.write_all(br#"{"t":"step","step":{"seq":3,"#).unwrap();
    drop(f);

    let mut log = open(tmp.path());
    let r = log.run(&id).unwrap().clone();
    assert_eq!(r.status, RunStatus::Ended, "left-over active run is ended");
    assert_eq!(r.step_count, 2);
    assert_eq!(r.ended_at, Some(20.0));
    assert_eq!(log.steps(&id).unwrap().len(), 2);
    // The torn bytes were cut before the end record: every line parses.
    let text = fs::read_to_string(&path).unwrap();
    assert!(text.ends_with('\n'));
    for line in text.lines() {
        serde_json::from_str::<Record>(line).unwrap();
    }
    // Reopening again is stable (no second end record).
    drop(log);
    let lines = text.lines().count();
    let _log = open(tmp.path());
    assert_eq!(fs::read_to_string(&path).unwrap().lines().count(), lines);
}

#[test]
fn over_cap_steps_are_summary_only() {
    let tmp = tempfile::tempdir().unwrap();
    let limits = Limits {
        max_run_log_bytes: 1024,
        list_text_bytes: 32,
        ..Limits::default()
    };
    let id = RunId::from("big");
    let mut log = RunLog::open(tmp.path(), limits).unwrap();
    log.create_run(info("big")).unwrap();
    let long = "x".repeat(2000);
    let first = log.append_step(&id, msg(1, &long)).unwrap();
    assert_eq!(first.truncated, None, "under the cap: kept in full");
    let second = log.append_step(&id, msg(2, &long)).unwrap();
    assert_eq!(second.truncated, Some(true));
    let StepDetail::Message { text, .. } = &second.detail else {
        panic!("not a message");
    };
    assert!(text.len() <= 32);
    assert_eq!(log.step(&id, 2).unwrap(), second);
    // The list view cuts text, the full view does not.
    let (page, more) = log.list_steps(&id, None, 1, None).unwrap();
    assert!(more);
    assert_eq!(page[0].truncated, Some(true));
    assert_eq!(log.step(&id, 1).unwrap().truncated, None);
    let (page, more) = log.list_steps(&id, Some(1), 10, None).unwrap();
    assert_eq!((page.len(), more), (1, false));
    let (page, _) = log
        .list_steps(&id, None, 10, Some(&[StepKind::Plan]))
        .unwrap();
    assert!(page.is_empty());
}

#[test]
fn ended_runs_lru() {
    let tmp = tempfile::tempdir().unwrap();
    let limits = Limits {
        ended_run_cache: 2,
        ..Limits::default()
    };
    {
        let mut log = RunLog::open(tmp.path(), limits.clone()).unwrap();
        for i in 0..4 {
            let id = RunId(format!("r{i}"));
            log.create_run(info(&id.0)).unwrap();
            log.append_step(&id, msg(1, "x")).unwrap();
            log.end_run(&id, 5.0).unwrap();
        }
        assert_eq!(
            log.cached_ended(),
            vec![RunId::from("r2"), RunId::from("r3")]
        );
    }
    let mut log = RunLog::open(tmp.path(), limits).unwrap();
    assert!(log.cached_ended().is_empty(), "loaded lazily");
    assert_eq!(log.runs(None, None).len(), 4);
    log.step(&RunId::from("r0"), 1).unwrap();
    log.step(&RunId::from("r1"), 1).unwrap();
    log.step(&RunId::from("r0"), 1).unwrap();
    log.step(&RunId::from("r3"), 1).unwrap();
    assert_eq!(
        log.cached_ended(),
        vec![RunId::from("r0"), RunId::from("r3")]
    );
    // Delete (GC) an ended run.
    assert!(log.delete_run(&RunId::from("r0")).unwrap() > 0);
    assert_eq!(log.runs(None, None).len(), 3);
    assert_eq!(log.cached_ended(), vec![RunId::from("r3")]);
}

#[test]
fn filters_and_invalid_ids() {
    let tmp = tempfile::tempdir().unwrap();
    let mut log = open(tmp.path());
    let mut a = info("a");
    a.started_at = 2.0;
    let mut b = info("b");
    b.agent_id = "other".into();
    b.dir = "/x".into();
    log.create_run(a).unwrap();
    log.create_run(b).unwrap();
    assert_eq!(
        log.runs(None, None)
            .iter()
            .map(|r| r.id.0.as_str())
            .collect::<Vec<_>>(),
        vec!["b", "a"]
    );
    assert_eq!(log.runs(Some(&"ag".into()), None).len(), 1);
    assert_eq!(log.runs(None, Some("/x"))[0].id, RunId::from("b"));
    assert!(log.create_run(info("../evil")).is_err());
    assert!(matches!(
        log.delete_run(&RunId::from("a")),
        Err(RecorderError::RunActive(_))
    ));
}

#[cfg(unix)]
#[test]
fn private_permissions() {
    use std::os::unix::fs::PermissionsExt;
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("recorder");
    let mut log = open(&root);
    log.create_run(info("p")).unwrap();
    let mode = |p: &Path| fs::metadata(p).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode(&root), 0o700);
    assert_eq!(mode(&root.join(RUNS_DIR)), 0o700);
    assert_eq!(mode(&log.path(&RunId::from("p"))), 0o600);
}
