//! Integration tests of the shadow-git half of the recorder: snapshots,
//! rewind, fork, blame, export and GC, in throwaway directories.

#![allow(clippy::expect_used, clippy::unwrap_used)] // test helpers panic on setup failure

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::Duration;

use forge_protocol::agent::AgentId;
use forge_protocol::recorder::{BlameOrigin, RunId, SnapshotState, StepKind};
use forge_recorder::blame::{BlameCache, BlameLimits, blame_raw, resolve};
use forge_recorder::export::{EXPORT_MAX_PATCH_BYTES, ExportInput, ExportStep, export_run};
use forge_recorder::fork::{ForkRequest, prepare_fork};
use forge_recorder::gc::{GcOptions, GcRun, gc};
use forge_recorder::rewind::{RewindRequest, rewind, rewind_preview};
use forge_recorder::shadow::{
    CommitKind, Shadow, ShadowError, ShadowStore, SnapshotLimits, SnapshotOutcome, SnapshotSpec,
    StepTag, WorktreeShadow, run_ref, safety_ref,
};
use serde_json::{Value, json};

// ---------------------------------------------------------------- helpers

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

fn git_ok(dir: &Path, args: &[&str]) -> bool {
    Command::new("git")
        .args(args)
        .current_dir(dir)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .output()
        .expect("run git")
        .status
        .success()
}

fn write(dir: &Path, rel: &str, content: impl AsRef<[u8]>) {
    let p = dir.join(rel);
    if let Some(parent) = p.parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    std::fs::write(p, content).unwrap();
}

#[cfg(unix)]
fn set_exec(dir: &Path, rel: &str, exec: bool) {
    use std::os::unix::fs::PermissionsExt;
    let p = dir.join(rel);
    let mode = if exec { 0o755 } else { 0o644 };
    std::fs::set_permissions(p, std::fs::Permissions::from_mode(mode)).unwrap();
}

#[cfg(unix)]
fn symlink(dir: &Path, target: &str, rel: &str) {
    let p = dir.join(rel);
    let _ = std::fs::remove_file(&p);
    std::os::unix::fs::symlink(target, p).unwrap();
}

/// Everything in `dir` except `.git`: path → description (content, exec bit
/// or symlink target).
fn listing(dir: &Path) -> BTreeMap<String, String> {
    fn walk(root: &Path, d: &Path, out: &mut BTreeMap<String, String>) {
        for e in std::fs::read_dir(d).unwrap() {
            let e = e.unwrap();
            let p = e.path();
            if e.file_name() == ".git" {
                continue;
            }
            let rel = p.strip_prefix(root).unwrap().to_string_lossy().into_owned();
            let meta = p.symlink_metadata().unwrap();
            if meta.file_type().is_symlink() {
                let t = std::fs::read_link(&p).unwrap();
                out.insert(rel, format!("link:{}", t.display()));
            } else if meta.is_dir() {
                walk(root, &p, out);
            } else {
                #[cfg(unix)]
                let exec = {
                    use std::os::unix::fs::PermissionsExt;
                    meta.permissions().mode() & 0o111 != 0
                };
                #[cfg(not(unix))]
                let exec = false;
                let content = std::fs::read(&p).unwrap();
                out.insert(
                    rel,
                    format!("exec:{exec}:{}", String::from_utf8_lossy(&content)),
                );
            }
        }
    }
    let mut out = BTreeMap::new();
    walk(dir, dir, &mut out);
    out
}

/// Bytes of the user repository's state files (HEAD, index, config, refs).
fn repo_state(repo: &Path) -> BTreeMap<String, Vec<u8>> {
    let gd = repo.join(".git");
    let mut out = BTreeMap::new();
    for f in ["HEAD", "index", "config", "packed-refs", "info/exclude"] {
        if let Ok(b) = std::fs::read(gd.join(f)) {
            out.insert(f.to_owned(), b);
        }
    }
    fn walk(root: &Path, d: &Path, out: &mut BTreeMap<String, Vec<u8>>) {
        let Ok(rd) = std::fs::read_dir(d) else { return };
        for e in rd {
            let p = e.unwrap().path();
            if p.is_dir() {
                walk(root, &p, out);
            } else {
                let rel = p.strip_prefix(root).unwrap().to_string_lossy().into_owned();
                out.insert(rel, std::fs::read(&p).unwrap());
            }
        }
    }
    walk(&gd, &gd.join("refs"), &mut out);
    walk(&gd, &gd.join("hooks"), &mut out);
    out
}

fn init_repo(dir: &Path) {
    git(dir, &["init", "-q", "-b", "main"]);
    write(dir, "README.md", "hello\n");
    git(dir, &["add", "-A"]);
    git(dir, &["commit", "-q", "-m", "init"]);
}

struct Fixture {
    _tmp: tempfile::TempDir,
    root: PathBuf,
    store: ShadowStore,
}

fn fixture() -> Fixture {
    let tmp = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(tmp.path()).unwrap();
    let store = ShadowStore::new(root.join("recorder"));
    Fixture {
        _tmp: tmp,
        root,
        store,
    }
}

impl Fixture {
    fn dir(&self, name: &str) -> PathBuf {
        let d = self.root.join(name);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    async fn open(&self, dir: &Path) -> (Arc<Shadow>, WorktreeShadow) {
        let shadow = self.store.open_for(dir).await.unwrap();
        let wt = shadow.worktree(dir).await.unwrap();
        (shadow, wt)
    }
}

fn run(id: &str) -> RunId {
    RunId(id.to_owned())
}

fn spec(run_id: &str, seq: u32, kind: CommitKind) -> SnapshotSpec {
    SnapshotSpec {
        tags: vec![StepTag::new(&run(run_id), seq)],
        kind,
        at_ms: Some(1_700_000_000_000.0 + f64::from(seq) * 1000.0),
        ..SnapshotSpec::default()
    }
}

async fn snap(shadow: &Shadow, wt: &WorktreeShadow, s: SnapshotSpec) -> SnapshotOutcome {
    shadow
        .snapshot(wt, &s, &SnapshotLimits::default())
        .await
        .unwrap()
}

fn commit_of(o: &SnapshotOutcome) -> String {
    o.info.commit.clone().expect("snapshot commit")
}

fn shadow_git(shadow: &Shadow, args: &[&str]) -> String {
    git(shadow.git_dir(), args)
}

// ------------------------------------------------------------------ tests

#[tokio::test]
async fn unchanged_tree_makes_no_commit() {
    let f = fixture();
    let dir = f.dir("proj");
    write(&dir, "a.txt", "one\n");
    let (shadow, wt) = f.open(&dir).await;

    let s1 = snap(&shadow, &wt, spec("r1", 1, CommitKind::Baseline)).await;
    assert_eq!(s1.info.state, SnapshotState::Taken);
    assert_eq!(s1.info.files, 1);
    assert_eq!(s1.info.insertions, 1);

    let s2 = snap(&shadow, &wt, spec("r1", 2, CommitKind::Step)).await;
    assert_eq!(s2.info.state, SnapshotState::Unchanged);
    assert_eq!(s2.info.commit, s1.info.commit);
    assert_eq!(s2.info.tree, s1.info.tree);
    assert_eq!(
        shadow_git(&shadow, &["rev-list", "--count", &wt.chain_ref]),
        "1"
    );

    write(&dir, "a.txt", "one\ntwo\n");
    let s3 = snap(&shadow, &wt, spec("r1", 3, CommitKind::Step)).await;
    assert_eq!(s3.info.state, SnapshotState::Taken);
    assert_eq!(
        (s3.info.files, s3.info.insertions, s3.info.deletions),
        (1, 1, 0)
    );
    let msg = shadow_git(&shadow, &["log", "-1", "--format=%B", &commit_of(&s3)]);
    assert!(msg.contains("Forge-Step: r1:3"), "{msg}");
    assert_eq!(
        shadow_git(&shadow, &["rev-parse", &run_ref(&run("r1")).unwrap()]),
        commit_of(&s3)
    );
    assert_eq!(
        shadow_git(
            &shadow,
            &["log", "-1", "--format=%an <%ae>", &commit_of(&s3)]
        ),
        "forge-recorder <recorder@forge.invalid>"
    );
}

#[tokio::test]
async fn merged_snapshot_carries_every_trailer() {
    let f = fixture();
    let dir = f.dir("proj");
    write(&dir, "a.txt", "one\n");
    let (shadow, wt) = f.open(&dir).await;
    let r = run("r1");
    let s = snap(
        &shadow,
        &wt,
        SnapshotSpec {
            tags: vec![StepTag::new(&r, 2), StepTag::new(&r, 3)],
            ..SnapshotSpec::default()
        },
    )
    .await;
    let msg = shadow_git(&shadow, &["log", "-1", "--format=%B", &commit_of(&s)]);
    assert!(msg.contains("Forge-Step: r1:2\nForge-Step: r1:3"), "{msg}");
}

#[cfg(unix)]
#[tokio::test]
async fn user_repo_is_byte_identical() {
    let f = fixture();
    let repo = f.dir("repo");
    init_repo(&repo);
    write(&repo, "info.txt", "x\n");
    write(&repo, ".git/info/exclude", "secret.txt\n");
    write(&repo, "secret.txt", "do not snapshot\n");
    let before = repo_state(&repo);

    let (shadow, wt) = f.open(&repo).await;
    let s1 = snap(&shadow, &wt, spec("r1", 1, CommitKind::Baseline)).await;
    let files = shadow_git(&shadow, &["ls-tree", "-r", "--name-only", &commit_of(&s1)]);
    assert!(files.contains("README.md") && files.contains("info.txt"));
    assert!(!files.contains("secret.txt"), "info/exclude respected");
    assert!(!files.contains(".git"), "{files}");

    write(&repo, "info.txt", "y\n");
    write(&repo, "new.txt", "new\n");
    snap(&shadow, &wt, spec("r1", 2, CommitKind::Step)).await;
    let plan = rewind_preview(
        &shadow,
        &wt,
        &commit_of(&s1),
        &[],
        &SnapshotLimits::default(),
    )
    .await
    .unwrap();
    rewind(
        &shadow,
        &wt,
        &RewindRequest {
            target_commit: commit_of(&s1),
            confirm_token: plan.confirm_token,
            rewind_tag: StepTag::new(&run("r1"), 3),
            at_ms: None,
            extra_excludes: Vec::new(),
        },
        &SnapshotLimits::default(),
    )
    .await
    .unwrap();
    let fork_dir = f.dir("fork");
    prepare_fork(
        &shadow,
        &fork_dir,
        &ForkRequest {
            source_commit: commit_of(&s1),
            baseline_tag: StepTag::new(&run("r2"), 1),
            at_ms: None,
            extra_excludes: Vec::new(),
        },
        &SnapshotLimits::default(),
    )
    .await
    .unwrap();

    assert_eq!(repo_state(&repo), before, "user .git changed");
    assert_eq!(
        std::fs::read_to_string(repo.join("info.txt")).unwrap(),
        "x\n"
    );
    assert!(!repo.join("new.txt").exists());
}

#[cfg(unix)]
#[tokio::test]
async fn rewind_restores_exact_tree_and_keeps_safety() {
    let f = fixture();
    let dir = f.dir("proj");
    write(&dir, ".gitignore", "*.log\n");
    write(&dir, "a.txt", "alpha\n");
    write(&dir, "del.txt", "to be deleted\n");
    write(&dir, "bin/run.sh", "#!/bin/sh\necho hi\n");
    set_exec(&dir, "bin/run.sh", true);
    symlink(&dir, "a.txt", "link");
    write(&dir, "build.log", "ignored v1\n");
    let (shadow, wt) = f.open(&dir).await;
    let s1 = snap(&shadow, &wt, spec("r1", 1, CommitKind::Baseline)).await;
    let at_s1 = listing(&dir);

    write(&dir, "a.txt", "alpha changed\n");
    std::fs::remove_file(dir.join("del.txt")).unwrap();
    set_exec(&dir, "bin/run.sh", false);
    symlink(&dir, "bin/run.sh", "link");
    write(&dir, "added/new.txt", "new\n");
    write(&dir, "build.log", "ignored v2\n");
    let s2 = snap(&shadow, &wt, spec("r1", 2, CommitKind::Step)).await;
    assert_eq!(s2.info.state, SnapshotState::Taken);
    // Unsnapshotted edit after the last step: kept by the safety commit.
    write(&dir, "a.txt", "alpha edited by user\n");

    let target = commit_of(&s1);
    let limits = SnapshotLimits::default();
    let plan = rewind_preview(&shadow, &wt, &target, &[], &limits)
        .await
        .unwrap();
    let mut changed: Vec<&str> = plan.files.iter().map(|f| f.path.as_str()).collect();
    changed.sort();
    assert_eq!(
        changed,
        ["a.txt", "added/new.txt", "bin/run.sh", "del.txt", "link"]
    );
    let out = rewind(
        &shadow,
        &wt,
        &RewindRequest {
            target_commit: target.clone(),
            confirm_token: plan.confirm_token.clone(),
            rewind_tag: StepTag::new(&run("r1"), 3),
            at_ms: None,
            extra_excludes: Vec::new(),
        },
        &limits,
    )
    .await
    .unwrap();

    let mut expected = at_s1.clone();
    expected.insert("build.log".into(), "exec:false:ignored v2\n".into());
    assert_eq!(listing(&dir), expected);
    assert!(!dir.join("added").exists(), "empty directory removed");

    // Safety commit holds the pre-rewind state and is reachable by ref.
    let safety = safety_ref(&run("r1"), 3).unwrap();
    assert_eq!(
        shadow_git(&shadow, &["rev-parse", &safety]),
        out.safety_commit
    );
    assert_eq!(
        shadow_git(&shadow, &["show", &format!("{}:a.txt", out.safety_commit)]),
        "alpha edited by user"
    );
    assert_eq!(
        shadow_git(
            &shadow,
            &["rev-parse", &format!("{}^{{tree}}", out.safety_commit)]
        ),
        plan.confirm_token
    );
    // The chain continues from the target snapshot.
    assert_eq!(
        shadow_git(&shadow, &["rev-parse", &format!("{}^", out.rewind_commit)]),
        target
    );
    assert_eq!(
        shadow.chain_head(&wt).await.unwrap(),
        Some(out.rewind_commit.clone())
    );
    // Snapshotting now finds nothing new.
    let s4 = snap(&shadow, &wt, spec("r1", 4, CommitKind::Step)).await;
    assert_eq!(s4.info.state, SnapshotState::Unchanged);
}

#[tokio::test]
async fn stale_token_is_a_conflict() {
    let f = fixture();
    let dir = f.dir("proj");
    write(&dir, "a.txt", "one\n");
    let (shadow, wt) = f.open(&dir).await;
    let s1 = snap(&shadow, &wt, spec("r1", 1, CommitKind::Baseline)).await;
    write(&dir, "a.txt", "two\n");
    snap(&shadow, &wt, spec("r1", 2, CommitKind::Step)).await;

    let limits = SnapshotLimits::default();
    let plan = rewind_preview(&shadow, &wt, &commit_of(&s1), &[], &limits)
        .await
        .unwrap();
    write(&dir, "a.txt", "three\n");
    let err = rewind(
        &shadow,
        &wt,
        &RewindRequest {
            target_commit: commit_of(&s1),
            confirm_token: plan.confirm_token,
            rewind_tag: StepTag::new(&run("r1"), 3),
            at_ms: None,
            extra_excludes: Vec::new(),
        },
        &limits,
    )
    .await
    .unwrap_err();
    assert!(matches!(err, ShadowError::RewindConflict { .. }), "{err}");
    assert_eq!(
        std::fs::read_to_string(dir.join("a.txt")).unwrap(),
        "three\n"
    );
    assert!(
        shadow
            .commit_id(&safety_ref(&run("r1"), 3).unwrap())
            .await
            .unwrap()
            .is_none()
    );
}

fn lookup(tags: &[StepTag]) -> Option<BlameOrigin> {
    let t = tags.last()?;
    Some(BlameOrigin::Step {
        run_id: t.run.clone(),
        seq: t.seq,
        kind: StepKind::ToolCall,
        title: format!("step {}", t.seq),
        agent_id: AgentId("agent".into()),
        agent_name: "Agent".into(),
        harness_id: "demo".into(),
        at: 0.0,
        prompt: None,
        reasoning: None,
    })
}

fn origin_label(o: &BlameOrigin) -> String {
    match o {
        BlameOrigin::Step { run_id, seq, .. } => format!("{run_id}:{seq}"),
        BlameOrigin::Base => "base".into(),
        BlameOrigin::Unrecorded => "unrecorded".into(),
    }
}

#[tokio::test]
async fn blame_maps_lines_to_steps_across_a_fork() {
    let f = fixture();
    let src = f.dir("src");
    write(&src, "log.md", "base\n");
    let (shadow, wt) = f.open(&src).await;
    snap(&shadow, &wt, spec("run1", 1, CommitKind::Baseline)).await;
    write(&src, "log.md", "base\nline two\n");
    snap(&shadow, &wt, spec("run1", 2, CommitKind::Step)).await;
    write(&src, "log.md", "base\nline two\nline three\n");
    let s3 = snap(&shadow, &wt, spec("run1", 3, CommitKind::Step)).await;
    // Later work in the source must not leak into the fork.
    write(&src, "log.md", "base\nline two\nline three\nsource only\n");
    snap(&shadow, &wt, spec("run1", 4, CommitKind::Step)).await;

    let fork_dir = f.dir("fork");
    let seed = prepare_fork(
        &shadow,
        &fork_dir,
        &ForkRequest {
            source_commit: commit_of(&s3),
            baseline_tag: StepTag::new(&run("run2"), 1),
            at_ms: None,
            extra_excludes: Vec::new(),
        },
        &SnapshotLimits::default(),
    )
    .await
    .unwrap();
    assert_eq!(
        std::fs::read_to_string(fork_dir.join("log.md")).unwrap(),
        "base\nline two\nline three\n"
    );
    assert_eq!(seed.baseline.info.state, SnapshotState::Taken);
    assert_eq!(
        shadow_git(
            &shadow,
            &["rev-parse", &format!("{}^", commit_of(&seed.baseline))]
        ),
        commit_of(&s3)
    );
    let fwt = seed.worktree.clone();
    write(
        &fork_dir,
        "log.md",
        "base\nline two\nline three\nfork four\n",
    );
    snap(&shadow, &fwt, spec("run2", 2, CommitKind::Step)).await;
    write(
        &fork_dir,
        "log.md",
        "base\nline two\nline three\nfork four\nnot yet\n",
    );

    let cache = BlameCache::new();
    let raw = blame_raw(&shadow, &fwt, "log.md", &BlameLimits::default(), &cache)
        .await
        .unwrap();
    let result = resolve(&raw, lookup);
    let labels: Vec<(u32, u32, String)> = result
        .ranges
        .iter()
        .map(|r| {
            (
                r.start,
                r.end,
                origin_label(&result.origins[r.origin as usize]),
            )
        })
        .collect();
    assert_eq!(
        labels,
        vec![
            (1, 1, "base".to_owned()),
            (2, 2, "run1:2".to_owned()),
            (3, 3, "run1:3".to_owned()),
            (4, 4, "run2:2".to_owned()),
            (5, 5, "unrecorded".to_owned()),
        ]
    );
    assert_eq!(cache.len(), 1);
    let again = blame_raw(&shadow, &fwt, "log.md", &BlameLimits::default(), &cache)
        .await
        .unwrap();
    assert!(Arc::ptr_eq(&raw, &again), "cache hit");

    // Limits and bad paths.
    let small = BlameLimits {
        max_file_bytes: 4,
        ..BlameLimits::default()
    };
    assert!(
        blame_raw(&shadow, &fwt, "log.md", &small, &cache)
            .await
            .is_err()
    );
    assert!(
        blame_raw(
            &shadow,
            &fwt,
            "../src/log.md",
            &BlameLimits::default(),
            &cache
        )
        .await
        .is_err()
    );
    // A file never snapshotted is all unrecorded.
    write(&fork_dir, "fresh.txt", "a\nb\n");
    let raw = blame_raw(&shadow, &fwt, "fresh.txt", &BlameLimits::default(), &cache)
        .await
        .unwrap();
    let r = resolve(&raw, lookup);
    assert_eq!(r.ranges.len(), 1);
    assert_eq!((r.ranges[0].start, r.ranges[0].end), (1, 2));
    assert_eq!(r.origins, vec![BlameOrigin::Unrecorded]);
}

#[cfg(unix)]
#[tokio::test]
async fn export_patches_reproduce_the_final_tree() {
    let f = fixture();
    let dir = f.dir("proj");
    let base_files: Vec<(&str, Vec<u8>)> = vec![
        ("a.txt", b"one\ntwo\n".to_vec()),
        ("gone.txt", b"bye\n".to_vec()),
        ("tool.sh", b"#!/bin/sh\n".to_vec()),
    ];
    for (p, c) in &base_files {
        write(&dir, p, c);
    }
    let (shadow, wt) = f.open(&dir).await;
    let mut steps = Vec::new();
    let push = |steps: &mut Vec<ExportStep>, seq: u32, o: &SnapshotOutcome| {
        steps.push(ExportStep {
            seq,
            record: json!({ "seq": seq, "kind": "toolCall" }),
            tree: o.info.tree.clone(),
        });
    };
    let s1 = snap(&shadow, &wt, spec("r1", 1, CommitKind::Baseline)).await;
    push(&mut steps, 1, &s1);
    write(&dir, "a.txt", "one\nTWO\nthree\n");
    std::fs::remove_file(dir.join("gone.txt")).unwrap();
    push(
        &mut steps,
        2,
        &snap(&shadow, &wt, spec("r1", 2, CommitKind::Step)).await,
    );
    write(&dir, "blob.bin", [0u8, 159, 146, 150, 255, 0, 1]);
    set_exec(&dir, "tool.sh", true);
    push(
        &mut steps,
        3,
        &snap(&shadow, &wt, spec("r1", 3, CommitKind::Step)).await,
    );
    // A message step without a snapshot.
    steps.push(ExportStep {
        seq: 4,
        record: json!({ "seq": 4, "kind": "message" }),
        tree: None,
    });
    write(&dir, "sub/deep.txt", "deep\n");
    push(
        &mut steps,
        5,
        &snap(&shadow, &wt, spec("r1", 5, CommitKind::Step)).await,
    );

    let dest = f.dir("exports");
    let res = export_run(
        &shadow,
        &ExportInput {
            run_id: run("r1"),
            run: json!({ "id": "r1" }),
            steps,
            base_tree: None,
            exported_at_ms: 1.0,
            max_patch_bytes: EXPORT_MAX_PATCH_BYTES,
        },
        &dest,
    )
    .await
    .unwrap();
    assert_eq!(res.path, dest.join("r1.forge-run.jsonl").to_string_lossy());
    let text = std::fs::read_to_string(&res.path).unwrap();
    assert_eq!(res.bytes as usize, text.len());
    let lines: Vec<Value> = text
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(lines[0]["type"], "manifest");
    assert_eq!(lines[0]["baseTree"], json!(s1.info.tree));
    assert_eq!(lines[1]["type"], "run");
    let kinds: Vec<&str> = lines.iter().map(|l| l["type"].as_str().unwrap()).collect();
    assert_eq!(
        kinds,
        [
            "manifest", "run", "step", "step", "step", "step", "step", "patch", "patch", "patch"
        ]
    );

    // Rebuild: base files in a scratch repo, then every patch in order.
    let rebuilt = f.dir("rebuilt");
    git(&rebuilt, &["init", "-q"]);
    for (p, c) in &base_files {
        write(&rebuilt, p, c);
    }
    for (i, l) in lines.iter().filter(|l| l["type"] == "patch").enumerate() {
        let patch = l["patch"].as_str().expect("utf-8 patch");
        let pf = f.root.join(format!("p{i}.patch"));
        std::fs::write(&pf, patch).unwrap();
        git(&rebuilt, &["apply", "--binary", pf.to_str().unwrap()]);
    }
    assert_eq!(listing(&rebuilt), listing(&dir));
}

#[tokio::test]
async fn gc_prunes_ended_runs_past_the_cap() {
    let f = fixture();
    let old_dir = f.dir("old");
    let live_dir = f.dir("live");
    let aged_dir = f.dir("aged");
    let now = 1_800_000_000_000.0;
    let day = 24.0 * 3600.0 * 1000.0;

    let mut runs = Vec::new();
    let mut commits = Vec::new();
    for (name, dir, ended) in [
        ("ended", &old_dir, Some(now - day)),
        ("live", &live_dir, None),
        ("aged", &aged_dir, Some(now - 15.0 * day)),
    ] {
        write(dir, "data.txt", format!("{name} payload\n").repeat(50));
        let (shadow, wt) = f.open(dir).await;
        let s = snap(&shadow, &wt, spec(name, 1, CommitKind::Baseline)).await;
        commits.push((shadow.clone(), commit_of(&s)));
        runs.push(GcRun {
            run: run(name),
            ended_at_ms: ended,
            git_dir: shadow.git_dir().to_path_buf(),
            chain_ref: Some(wt.chain_ref.clone()),
        });
    }
    let opts = GcOptions {
        now_ms: now,
        max_age: Duration::from_secs(14 * 24 * 3600),
        soft_cap_bytes: u64::MAX,
        dry_run: false,
    };

    // Age only: the 15-day-old run goes.
    let out = gc(&f.store, &runs, &opts).await.unwrap();
    assert_eq!(out.pruned, vec![run("aged")]);
    let (aged_shadow, aged_commit) = &commits[2];
    assert!(!git_ok(
        aged_shadow.git_dir(),
        &["cat-file", "-e", aged_commit]
    ));
    let runs: Vec<GcRun> = runs.into_iter().filter(|r| r.run != run("aged")).collect();

    // Dry run past a tiny cap: reports, changes nothing.
    let tiny = GcOptions {
        soft_cap_bytes: 1,
        dry_run: true,
        ..opts
    };
    let out = gc(&f.store, &runs, &tiny).await.unwrap();
    assert_eq!(out.pruned, vec![run("ended")]);
    assert_eq!(out.report.runs_pruned, 1);
    assert!(out.report.bytes_after <= out.report.bytes_before);
    let (ended_shadow, ended_commit) = &commits[0];
    assert!(git_ok(
        ended_shadow.git_dir(),
        &["cat-file", "-e", ended_commit]
    ));

    // For real: the ended run is pruned, the live one kept.
    let out = gc(
        &f.store,
        &runs,
        &GcOptions {
            dry_run: false,
            ..tiny
        },
    )
    .await
    .unwrap();
    assert_eq!(out.pruned, vec![run("ended")]);
    assert!(!git_ok(
        ended_shadow.git_dir(),
        &["cat-file", "-e", ended_commit]
    ));
    assert!(
        ended_shadow
            .commit_id(&run_ref(&run("ended")).unwrap())
            .await
            .unwrap()
            .is_none()
    );
    let (live_shadow, live_commit) = &commits[1];
    assert!(git_ok(
        live_shadow.git_dir(),
        &["cat-file", "-e", live_commit]
    ));
    assert_eq!(
        live_shadow
            .commit_id(&run_ref(&run("live")).unwrap())
            .await
            .unwrap(),
        Some(live_commit.clone())
    );

    // The pruned worktree can be snapshotted again from scratch.
    write(&old_dir, "data.txt", "again\n");
    let (shadow, wt) = f.open(&old_dir).await;
    let s = snap(&shadow, &wt, spec("next", 1, CommitKind::Baseline)).await;
    assert_eq!(s.info.state, SnapshotState::Taken);
}

#[tokio::test]
async fn oversize_files_and_nested_repos_are_left_out() {
    let f = fixture();
    let dir = f.dir("proj");
    write(&dir, "small.txt", "ok\n");
    write(&dir, "big.bin", vec![7u8; 4096]);
    let nested = dir.join("vendor/lib");
    std::fs::create_dir_all(&nested).unwrap();
    init_repo(&nested);
    let (shadow, wt) = f.open(&dir).await;
    let limits = SnapshotLimits {
        max_file_bytes: 1024,
        ..SnapshotLimits::default()
    };
    let o = shadow
        .snapshot(&wt, &spec("r1", 1, CommitKind::Baseline), &limits)
        .await
        .unwrap();
    assert_eq!(o.info.state, SnapshotState::Taken);
    assert_eq!(
        o.info.skipped_paths,
        Some(vec!["big.bin".to_owned(), "vendor/lib/".to_owned()])
    );
    assert!(o.info.reason.is_some());
    assert_eq!(o.nested_repos, vec!["vendor/lib".to_owned()]);
    let files = shadow_git(&shadow, &["ls-tree", "-r", "--name-only", &commit_of(&o)]);
    assert_eq!(files, "small.txt");

    // A tracked file growing past the limit keeps its last snapshotted
    // version.
    write(&dir, "small.txt", vec![b'x'; 2048]);
    write(&dir, "other.txt", "new\n");
    let o2 = shadow
        .snapshot(&wt, &spec("r1", 2, CommitKind::Step), &limits)
        .await
        .unwrap();
    assert_eq!(
        shadow_git(&shadow, &["show", &format!("{}:small.txt", commit_of(&o2))]),
        "ok"
    );
    assert!(
        o2.info
            .skipped_paths
            .as_ref()
            .unwrap()
            .contains(&"small.txt".to_owned())
    );

    // Too many files: skipped with a reason, nothing committed.
    let few = SnapshotLimits {
        max_snapshot_files: 1,
        ..limits
    };
    let o3 = shadow
        .snapshot(&wt, &spec("r1", 3, CommitKind::Step), &few)
        .await
        .unwrap();
    assert_eq!(o3.info.state, SnapshotState::Skipped);
    assert!(o3.info.reason.unwrap().contains("files"));
    assert_eq!(shadow.chain_head(&wt).await.unwrap(), o2.info.commit);

    // Too many new bytes: skipped too.
    write(&dir, "more.txt", vec![b'y'; 900]);
    let tight = SnapshotLimits {
        max_snapshot_new_bytes: 100,
        ..limits
    };
    let o4 = shadow
        .snapshot(&wt, &spec("r1", 4, CommitKind::Step), &tight)
        .await
        .unwrap();
    assert_eq!(o4.info.state, SnapshotState::Skipped);
}

#[tokio::test]
async fn fork_primer_file_is_excluded() {
    let f = fixture();
    let dir = f.dir("proj");
    write(&dir, "a.txt", "a\n");
    write(&dir, "forge-fork-context.md", "primer\n");
    let (shadow, wt) = f.open(&dir).await;
    let mut s = spec("r1", 1, CommitKind::Baseline);
    s.extra_excludes = vec!["/forge-fork-context.md".into()];
    let o = snap(&shadow, &wt, s).await;
    assert_eq!(
        shadow_git(&shadow, &["ls-tree", "-r", "--name-only", &commit_of(&o)]),
        "a.txt"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn two_worktrees_of_one_project_snapshot_concurrently() {
    let f = fixture();
    let main = f.dir("main");
    init_repo(&main);
    let second = f.root.join("second");
    git(
        &main,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "other",
            second.to_str().unwrap(),
        ],
    );
    let (sa, wa) = f.open(&main).await;
    let (sb, wb) = f.open(&second).await;
    assert!(Arc::ptr_eq(&sa, &sb), "one shadow per project");
    assert_ne!(wa.chain_ref, wb.chain_ref);
    assert_ne!(wa.index_path(), wb.index_path());

    for i in 1..=5u32 {
        write(&main, "main.txt", format!("main {i}\n"));
        write(&second, "second.txt", format!("second {i}\n"));
        let (a, b) = tokio::join!(
            snap(&sa, &wa, spec("ra", i, CommitKind::Step)),
            snap(&sb, &wb, spec("rb", i, CommitKind::Step)),
        );
        assert_eq!(a.info.state, SnapshotState::Taken);
        assert_eq!(b.info.state, SnapshotState::Taken);
    }
    let a_files = shadow_git(&sa, &["ls-tree", "-r", "--name-only", &wa.chain_ref]);
    let b_files = shadow_git(&sa, &["ls-tree", "-r", "--name-only", &wb.chain_ref]);
    assert_eq!(a_files, "README.md\nmain.txt");
    assert_eq!(b_files, "README.md\nsecond.txt");
    assert_eq!(
        shadow_git(&sa, &["rev-list", "--count", &wa.chain_ref]),
        "5"
    );
    assert_eq!(
        shadow_git(&sa, &["show", &format!("{}:main.txt", wa.chain_ref)]),
        "main 5"
    );
}

#[tokio::test]
async fn fork_into_a_fresh_git_worktree() {
    let f = fixture();
    let main = f.dir("main");
    init_repo(&main);
    write(&main, "old.txt", "old\n");
    git(&main, &["add", "-A"]);
    git(&main, &["commit", "-q", "-m", "old"]);
    let (shadow, wt) = f.open(&main).await;
    snap(&shadow, &wt, spec("r1", 1, CommitKind::Baseline)).await;
    std::fs::remove_file(main.join("old.txt")).unwrap();
    write(&main, "new.txt", "new\n");
    write(&main, "README.md", "hello\nedited\n");
    let s2 = snap(&shadow, &wt, spec("r1", 2, CommitKind::Step)).await;
    let expected = listing(&main);

    let fork_dir = f.root.join("forked");
    git(
        &main,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "fork",
            fork_dir.to_str().unwrap(),
            "HEAD",
        ],
    );
    let dotgit = std::fs::read(fork_dir.join(".git")).unwrap();
    let seed = prepare_fork(
        &shadow,
        &fork_dir,
        &ForkRequest {
            source_commit: commit_of(&s2),
            baseline_tag: StepTag::new(&run("r2"), 1),
            at_ms: None,
            extra_excludes: vec!["/forge-fork-context.md".into()],
        },
        &SnapshotLimits::default(),
    )
    .await
    .unwrap();
    assert_eq!(listing(&fork_dir), expected);
    assert_eq!(std::fs::read(fork_dir.join(".git")).unwrap(), dotgit);
    assert_eq!(seed.tree, s2.info.tree.clone().unwrap());
    assert_eq!(seed.baseline.info.files, 0);
    assert_eq!(
        shadow.chain_head(&seed.worktree).await.unwrap(),
        seed.baseline.info.commit
    );
    // The user's view of the fork: the restored files are local changes.
    let status = git(&fork_dir, &["status", "--porcelain"]);
    assert!(
        status.contains("old.txt") && status.contains("new.txt"),
        "{status}"
    );
}

#[tokio::test]
async fn invalid_run_ids_are_refused() {
    let f = fixture();
    let dir = f.dir("proj");
    write(&dir, "a.txt", "a\n");
    let (shadow, wt) = f.open(&dir).await;
    let err = shadow
        .snapshot(
            &wt,
            &spec("../../HEAD", 1, CommitKind::Step),
            &SnapshotLimits::default(),
        )
        .await
        .unwrap_err();
    assert!(matches!(err, ShadowError::Invalid(_)), "{err}");
}
