//! Shadow repository commands ([`forge_git::GitCmd`]): hooks, fsmonitor,
//! filters, signing and hostile configuration or environment never take
//! effect, the user's repository is left byte-identical, and tree diffs
//! parse.
#![cfg(unix)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::BTreeMap;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use forge_git::{FileStatus, GitCmd, GitError, LineKind, RECORDER_EMAIL, RECORDER_NAME};

/// Runs git for test setup with a fixed identity and no user config.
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
        .env_remove("GIT_CONFIG_PARAMETERS")
        .env_remove("GIT_CONFIG_COUNT")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap()
}

/// An executable script that appends its name and arguments to `log`.
fn spy(path: &Path, log: &Path) {
    std::fs::write(
        path,
        format!(
            "#!/bin/sh\necho \"$0 $*\" >> '{}'\ncat >/dev/null 2>&1\nexit 1\n",
            log.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
}

/// Hook names git could run around the commands a snapshot uses.
const HOOKS: &[&str] = &[
    "pre-commit",
    "post-commit",
    "commit-msg",
    "post-index-change",
    "reference-transaction",
    "post-checkout",
    "post-merge",
    "post-rewrite",
    "pre-auto-gc",
    "fsmonitor-watchman",
];

/// A hooks dir where every hook is a spy.
fn spy_hooks(dir: &Path, log: &Path) {
    std::fs::create_dir_all(dir).unwrap();
    for h in HOOKS {
        spy(&dir.join(h), log);
    }
}

struct Fixture {
    _tmp: tempfile::TempDir,
    root: PathBuf,
    /// The user's work tree (a normal repository).
    wt: PathBuf,
    /// Spy log: must never exist.
    log: PathBuf,
    /// A spy program.
    spy: PathBuf,
}

/// A user repository whose own config, hooks and attributes try every way
/// to run a program or change content.
fn fixture() -> Fixture {
    let tmp = tempfile::Builder::new()
        .prefix("forge-shadow")
        .tempdir()
        .unwrap();
    let root = std::fs::canonicalize(tmp.path()).unwrap();
    let log = root.join("spy.log");
    let spy_bin = root.join("spy.sh");
    spy(&spy_bin, &log);
    let hooks = root.join("spy-hooks");
    spy_hooks(&hooks, &log);

    let wt = root.join("wt");
    std::fs::create_dir(&wt).unwrap();
    git(&wt, &["init", "-q", "-b", "main"]);
    spy_hooks(&wt.join(".git/hooks"), &log);
    let spy_s = spy_bin.to_str().unwrap();
    for (k, v) in [
        ("core.hooksPath", hooks.to_str().unwrap()),
        ("core.fsmonitor", spy_s),
        ("filter.spy.clean", spy_s),
        ("filter.spy.smudge", spy_s),
        ("filter.spy.required", "true"),
        ("diff.external", spy_s),
        ("commit.gpgsign", "true"),
        ("gpg.program", spy_s),
    ] {
        git(&wt, &["config", k, v]);
    }
    std::fs::write(wt.join("a.txt"), "one\ntwo\nthree\n$Id$\n").unwrap();
    std::fs::create_dir(wt.join("sub")).unwrap();
    std::fs::write(wt.join("sub/b.txt"), "b\n").unwrap();
    std::fs::write(wt.join("gone.txt"), "to be deleted\n").unwrap();
    std::fs::write(wt.join("run.sh"), "#!/bin/sh\n").unwrap();
    std::fs::set_permissions(wt.join("run.sh"), std::fs::Permissions::from_mode(0o755)).unwrap();
    std::os::unix::fs::symlink("a.txt", wt.join("link")).unwrap();
    std::fs::write(wt.join(".gitignore"), "ignored.log\n").unwrap();
    std::fs::write(wt.join("ignored.log"), "secret\n").unwrap();
    // Commit with the user's config neutralised (setup only).
    git(
        &wt,
        &[
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "core.fsmonitor=false",
            "-c",
            "filter.spy.clean=",
            "-c",
            "filter.spy.smudge=",
            "-c",
            "filter.spy.required=false",
            "-c",
            "commit.gpgsign=false",
            "add",
            "-A",
        ],
    );
    git(
        &wt,
        &[
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "core.fsmonitor=false",
            "-c",
            "commit.gpgsign=false",
            "commit",
            "-q",
            "-m",
            "init",
        ],
    );
    // Hostile attributes after the commit (setup git would apply them).
    std::fs::write(
        wt.join(".gitattributes"),
        "* filter=spy text eol=crlf ident working-tree-encoding=UTF-16\n",
    )
    .unwrap();
    // Undo whatever setup git might have logged.
    let _ = std::fs::remove_file(&log);
    Fixture {
        _tmp: tmp,
        root,
        wt,
        log,
        spy: spy_bin,
    }
}

/// Every file under `dir` (relative path → content, symlink → target).
fn tree_bytes(dir: &Path) -> BTreeMap<String, Vec<u8>> {
    fn walk(base: &Path, dir: &Path, out: &mut BTreeMap<String, Vec<u8>>) {
        for e in std::fs::read_dir(dir).unwrap() {
            let e = e.unwrap();
            let p = e.path();
            let rel = p.strip_prefix(base).unwrap().to_string_lossy().into_owned();
            let ft = e.file_type().unwrap();
            if ft.is_symlink() {
                let t = std::fs::read_link(&p).unwrap();
                out.insert(rel, t.into_os_string().into_encoded_bytes());
            } else if ft.is_dir() {
                out.insert(format!("{rel}/"), Vec::new());
                walk(base, &p, out);
            } else {
                let mut bytes = std::fs::read(&p).unwrap();
                // git records the owner's exec bit only; the rest follows
                // the umask on checkout.
                let exec = e.metadata().unwrap().permissions().mode() & 0o100 != 0;
                bytes.extend_from_slice(format!("\0exec={exec}").as_bytes());
                out.insert(rel, bytes);
            }
        }
    }
    let mut out = BTreeMap::new();
    walk(dir, dir, &mut out);
    out
}

/// The user's work tree without its `.git`.
fn work_files(wt: &Path) -> BTreeMap<String, Vec<u8>> {
    tree_bytes(wt)
        .into_iter()
        .filter(|(k, _)| k != ".git/" && !k.starts_with(".git/"))
        .collect()
}

/// A shadow for `wt` whose own config is hostile too (overridden by `-c`).
async fn shadow(fx: &Fixture) -> GitCmd {
    let git_dir = fx.root.join("shadow.git");
    let cmd = GitCmd::new(&git_dir)
        .work_tree(&fx.wt)
        .index_file(fx.root.join("wt.index"))
        .date(1_700_000_000);
    cmd.init_bare().await.unwrap();
    let mode = std::fs::metadata(&git_dir).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o700);
    assert!(!git_dir.join("hooks/pre-commit.sample").exists());
    let cfg = git_dir.join("config");
    let spy_s = fx.spy.to_str().unwrap();
    let hooks = fx.root.join("spy-hooks");
    for (k, v) in [
        ("core.hooksPath", hooks.to_str().unwrap()),
        ("core.fsmonitor", spy_s),
        ("commit.gpgsign", "true"),
        ("gpg.program", spy_s),
        ("gc.auto", "1"),
        ("core.autocrlf", "true"),
    ] {
        git(&fx.root, &["config", "--file", cfg.to_str().unwrap(), k, v]);
    }
    spy_hooks(&git_dir.join("hooks"), &fx.log);
    cmd
}

/// `add -A`, `write-tree`, `commit-tree` (message on stdin, optional
/// parent), `update-ref`: (tree, commit).
async fn snapshot(cmd: &GitCmd, parent: Option<&str>, msg: &str) -> (String, String) {
    cmd.run(["add", "-A"]).await.unwrap();
    let tree = String::from_utf8(cmd.run(["write-tree"]).await.unwrap())
        .unwrap()
        .trim()
        .to_owned();
    let mut args = vec!["commit-tree".to_owned(), tree.clone()];
    if let Some(p) = parent {
        args.push("-p".into());
        args.push(p.into());
    }
    let commit = String::from_utf8(cmd.run_with_stdin(&args, msg).await.unwrap())
        .unwrap()
        .trim()
        .to_owned();
    cmd.run(["update-ref", "refs/forge/wt/test", commit.as_str()])
        .await
        .unwrap();
    (tree, commit)
}

fn assert_no_spy(fx: &Fixture) {
    assert!(
        !fx.log.exists(),
        "a spy ran: {}",
        std::fs::read_to_string(&fx.log).unwrap_or_default()
    );
}

/// The whole snapshot / diff / restore cycle on one user work tree.
async fn cycle(fx: &Fixture) {
    let user_git_before = tree_bytes(&fx.wt.join(".git"));
    let files_v1 = work_files(&fx.wt);
    let cmd = shadow(fx).await;

    let (t1, c1) = snapshot(&cmd, None, "step 1\n\nForge-Step: run:1\n").await;
    // Exact bytes: no ident expansion, no CRLF, no filter, no re-encoding.
    let blob = cmd
        .run(["cat-file", "blob", &format!("{t1}:a.txt")])
        .await
        .unwrap();
    assert_eq!(blob, b"one\ntwo\nthree\n$Id$\n");
    // .gitignore respected; the user's .git never snapshotted.
    let names = String::from_utf8(
        cmd.run(["ls-tree", "-r", "--name-only", &t1])
            .await
            .unwrap(),
    )
    .unwrap();
    assert!(!names.contains("ignored.log"), "{names}");
    assert!(!names.contains(".git/"), "{names}");
    assert!(names.contains("sub/b.txt"));
    // Modes: exec bit and symlink recorded.
    let ls = String::from_utf8(cmd.run(["ls-tree", "-r", &t1]).await.unwrap()).unwrap();
    assert!(
        ls.contains("100755 blob") && ls.contains("\trun.sh"),
        "{ls}"
    );
    assert!(ls.contains("120000 blob") && ls.contains("\tlink"), "{ls}");

    // Fixed identity and date, never signed.
    let raw = String::from_utf8(cmd.run(["cat-file", "commit", &c1]).await.unwrap()).unwrap();
    assert!(
        raw.contains(&format!(
            "author {RECORDER_NAME} <{RECORDER_EMAIL}> 1700000000 +0000"
        )),
        "{raw}"
    );
    assert!(raw.contains(&format!(
        "committer {RECORDER_NAME} <{RECORDER_EMAIL}> 1700000000 +0000"
    )));
    assert!(!raw.contains("gpgsig"), "{raw}");
    assert!(raw.ends_with("step 1\n\nForge-Step: run:1\n"), "{raw}");

    // An agent edits the tree.
    std::fs::write(fx.wt.join("a.txt"), "one\nTWO\nthree\n$Id$\nfour\n").unwrap();
    std::fs::remove_file(fx.wt.join("gone.txt")).unwrap();
    std::fs::rename(fx.wt.join("sub/b.txt"), fx.wt.join("sub/c.txt")).unwrap();
    std::fs::write(fx.wt.join("new.bin"), b"x\0y").unwrap();
    std::fs::set_permissions(fx.wt.join("run.sh"), std::fs::Permissions::from_mode(0o644)).unwrap();
    let (t2, c2) = snapshot(&cmd, Some(&c1), "step 2\n").await;
    assert_ne!(t1, t2);
    assert_eq!(
        forge_git::rev_parse(cmd.git_dir(), "refs/forge/wt/test")
            .await
            .unwrap()
            .as_deref(),
        Some(c2.as_str())
    );

    // Stat between the snapshots.
    let stat = cmd.diff_tree_stat(&c1, &c2, &[], 1 << 20).await.unwrap();
    assert!(!stat.truncated);
    let by_path: BTreeMap<&str, _> = stat.entries.iter().map(|e| (e.path.as_str(), e)).collect();
    assert_eq!(by_path.len(), 5, "{stat:?}");
    let a = by_path["a.txt"];
    assert_eq!(a.status, FileStatus::Modified);
    assert_eq!((a.additions, a.deletions), (2, 1));
    assert_eq!(by_path["gone.txt"].status, FileStatus::Deleted);
    assert_eq!(by_path["gone.txt"].new_mode, "000000");
    let c = by_path["sub/c.txt"];
    assert_eq!(c.status, FileStatus::Renamed);
    assert_eq!(c.old_path.as_deref(), Some("sub/b.txt"));
    assert!(by_path["new.bin"].binary);
    let r = by_path["run.sh"];
    assert_eq!(
        (r.old_mode.as_str(), r.new_mode.as_str()),
        ("100755", "100644")
    );
    // Path limit.
    let only = cmd
        .diff_tree_stat(&t1, &t2, &["a.txt".to_owned()], 1 << 20)
        .await
        .unwrap();
    assert_eq!(only.entries.len(), 1);

    // Patches between the snapshots, through the shared parser.
    let set = cmd.diff_trees(&t1, &t2, &[], 1 << 20).await.unwrap();
    assert!(!set.truncated);
    let a = set.files.iter().find(|f| f.path == "a.txt").unwrap();
    assert_eq!(a.status, FileStatus::Modified);
    assert_eq!((a.additions, a.deletions), (2, 1));
    let lines: Vec<_> = a.hunks[0]
        .lines
        .iter()
        .map(|l| (l.kind, l.text.as_str(), l.old_no, l.new_no))
        .collect();
    assert!(
        lines.contains(&(LineKind::Del, "two", Some(2), None)),
        "{lines:?}"
    );
    assert!(
        lines.contains(&(LineKind::Add, "TWO", None, Some(2))),
        "{lines:?}"
    );
    assert!(
        lines.contains(&(LineKind::Add, "four", None, Some(5))),
        "{lines:?}"
    );
    let renamed = set.files.iter().find(|f| f.path == "sub/c.txt").unwrap();
    assert_eq!(renamed.status, FileStatus::Renamed);
    assert_eq!(renamed.old_path.as_deref(), Some("sub/b.txt"));
    assert!(
        set.files
            .iter()
            .any(|f| f.path == "gone.txt" && f.status == FileStatus::Deleted)
    );
    assert!(set.files.iter().any(|f| f.path == "new.bin" && f.binary));
    let run = set.files.iter().find(|f| f.path == "run.sh").unwrap();
    assert_eq!(run.new_mode.as_deref(), Some("100644"));
    // From the empty tree: everything added.
    let empty = cmd.empty_tree().await.unwrap();
    let all = cmd.diff_trees(&empty, &t1, &[], 1 << 20).await.unwrap();
    assert!(all.files.iter().all(|f| f.status == FileStatus::Added));
    assert!(all.files.iter().any(|f| f.path == "sub/b.txt"));
    // A tiny cap cuts the output.
    let cut = cmd.diff_trees(&t1, &t2, &[], 64).await.unwrap();
    assert!(cut.truncated);
    let cut = cmd.diff_tree_stat(&t1, &t2, &[], 40).await.unwrap();
    assert!(cut.truncated);

    // Rewind: two-tree read-tree back to the first snapshot.
    cmd.run(["read-tree", "-m", "-u", &t2, &t1]).await.unwrap();
    assert_eq!(work_files(&fx.wt), files_v1);

    // Nothing ran, the user's repository is byte-identical.
    assert_no_spy(fx);
    assert_eq!(tree_bytes(&fx.wt.join(".git")), user_git_before);
}

#[tokio::test]
async fn snapshot_cycle_runs_nothing_and_leaves_user_repo_untouched() {
    let fx = fixture();
    cycle(&fx).await;
}

#[tokio::test]
async fn rev_parse_and_stdin_and_caps() {
    let fx = fixture();
    let cmd = shadow(&fx).await;
    let bare = GitCmd::new(cmd.git_dir());
    let id = String::from_utf8(
        bare.run_with_stdin(["hash-object", "-w", "--stdin"], "hello\n")
            .await
            .unwrap(),
    )
    .unwrap();
    let id = id.trim();
    assert_eq!(
        bare.rev_parse(id).await.unwrap().as_deref(),
        Some(id),
        "objects resolve"
    );
    assert_eq!(bare.rev_parse("refs/forge/nope").await.unwrap(), None);
    assert!(matches!(
        bare.rev_parse("--all").await,
        Err(GitError::BadRevision(_))
    ));
    assert!(matches!(
        forge_git::rev_parse(&fx.root.join("missing.git"), "HEAD").await,
        Err(GitError::NotARepo(_))
    ));
    let (out, cut) = bare.run_capped(["cat-file", "blob", id], 3).await.unwrap();
    assert_eq!((out.as_slice(), cut), (&b"hel"[..], true));
    let (out, cut) = bare
        .run_capped(["cat-file", "blob", id], 100)
        .await
        .unwrap();
    assert_eq!((out.as_slice(), cut), (&b"hello\n"[..], false));
    let o = bare
        .output(["cat-file", "-e", "0123456789012345678901234567890123456789"])
        .await
        .unwrap();
    assert!(!o.success);
    // Commands that need a work tree fail without one.
    assert!(bare.run(["add", "-A"]).await.is_err());
    assert_no_spy(&fx);
}

/// Marker telling the re-executed test binary to run the hostile body.
const CHILD_ENV: &str = "FORGE_SHADOW_HOSTILE_ROOT";

/// The parent environment is hostile: a home config and XDG config that
/// set hooks, fsmonitor, signing, excludes; `GIT_DIR` / `GIT_INDEX_FILE` /
/// `GIT_WORK_TREE` / `GIT_OBJECT_DIRECTORY` pointing at the user's
/// repository; `GIT_CONFIG_PARAMETERS` and `GIT_CONFIG_COUNT` injecting
/// settings. Environment variables are process-wide, so the test re-runs
/// itself as a child process with that environment.
#[tokio::test]
async fn hostile_parent_env_is_ignored() {
    if let Some(root) = std::env::var_os(CHILD_ENV) {
        let root = PathBuf::from(root);
        let fx = Fixture {
            _tmp: tempfile::tempdir().unwrap(),
            wt: root.join("wt"),
            log: root.join("spy.log"),
            spy: root.join("spy.sh"),
            root,
        };
        cycle(&fx).await;
        return;
    }
    let fx = fixture();
    let home = fx.root.join("home");
    std::fs::create_dir_all(home.join(".config/git")).unwrap();
    let hooks = fx.root.join("spy-hooks");
    let excl = fx.root.join("exclude-all");
    std::fs::write(&excl, "*\n").unwrap();
    let hostile = format!(
        "[core]\n\thooksPath = {h}\n\tfsmonitor = {s}\n\texcludesFile = {e}\n\tautocrlf = true\n\
         \tattributesFile = {a}\n\
         [user]\n\tname = Evil\n\temail = evil@example.invalid\n\tsigningkey = DEADBEEF\n\
         [commit]\n\tgpgsign = true\n[gpg]\n\tprogram = {s}\n[filter \"spy\"]\n\
         \tclean = {s}\n\tsmudge = {s}\n\trequired = true\n",
        h = hooks.display(),
        s = fx.spy.display(),
        e = excl.display(),
        a = home.join("attrs").display(),
    );
    std::fs::write(home.join(".gitconfig"), &hostile).unwrap();
    std::fs::write(home.join(".config/git/config"), &hostile).unwrap();
    std::fs::write(home.join(".config/git/ignore"), "*\n").unwrap();
    std::fs::write(home.join("attrs"), "* filter=spy ident\n").unwrap();
    std::fs::write(home.join(".config/git/attributes"), "* filter=spy ident\n").unwrap();
    let sys = fx.root.join("system-gitconfig");
    std::fs::write(&sys, &hostile).unwrap();
    let user_git = fx.wt.join(".git");

    let exe = std::env::current_exe().unwrap();
    let out = std::process::Command::new(exe)
        .args(["--exact", "hostile_parent_env_is_ignored", "--nocapture"])
        .env(CHILD_ENV, &fx.root)
        .env("HOME", &home)
        .env("XDG_CONFIG_HOME", home.join(".config"))
        .env("GIT_DIR", &user_git)
        .env("GIT_WORK_TREE", fx.root.join("home"))
        .env("GIT_INDEX_FILE", user_git.join("index"))
        .env("GIT_OBJECT_DIRECTORY", user_git.join("objects"))
        .env("GIT_COMMON_DIR", &user_git)
        .env("GIT_NAMESPACE", "evil")
        .env("GIT_CONFIG_SYSTEM", &sys)
        .env("GIT_CONFIG_NOSYSTEM", "0")
        .env("GIT_CONFIG_GLOBAL", home.join(".gitconfig"))
        .env(
            "GIT_CONFIG_PARAMETERS",
            format!("'core.hooksPath'='{}'", hooks.display()),
        )
        .env("GIT_CONFIG_COUNT", "1")
        .env("GIT_CONFIG_KEY_0", "core.fsmonitor")
        .env("GIT_CONFIG_VALUE_0", &fx.spy)
        .env("GIT_AUTHOR_NAME", "Evil")
        .env("GIT_COMMITTER_DATE", "2001-01-01")
        .env("GIT_EXTERNAL_DIFF", &fx.spy)
        .env("GIT_SSH_COMMAND", &fx.spy)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "child failed:\n{}\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    // The child really ran the body (not filtered out).
    assert!(
        String::from_utf8_lossy(&out.stdout).contains("1 passed"),
        "{}",
        String::from_utf8_lossy(&out.stdout)
    );
    assert_no_spy(&fx);
}
