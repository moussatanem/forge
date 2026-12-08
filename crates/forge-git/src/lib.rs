//! `forge-git`: Git integration through the `git` command line (D-005):
//! repository detection, worktrees for agents (D-041) and status.
//!
//! Every command runs with no terminal prompt (`GIT_TERMINAL_PROMPT=0`), no
//! pager, `LC_ALL=C` (stable messages), stdin closed, the caller's `GIT_DIR`
//! family of variables removed, and a timeout after which git and everything
//! it started (its process group) is killed. Failures carry git's stderr.
//!
//! The repositories are agent-writable, so git must never run a command the
//! repository chose: hooks are disabled (`core.hooksPath=/dev/null`), so is
//! the fsmonitor (`core.fsmonitor=false`), submodule recursion and every
//! transport (`protocol.*.allow=never`). Commands that read or write file
//! content (`status`, `worktree add` / `remove`) also neutralise the clean /
//! smudge / process filter drivers defined in repository-level config
//! (local, worktree or included from them); filters from the user's global
//! or the system config (e.g. Git LFS) keep working. See [`HARDENING`].

use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use tokio::process::Command;

/// Name of this crate, used in diagnostics.
pub const CRATE_NAME: &str = env!("CARGO_PKG_NAME");

/// Timeout for quick queries (`rev-parse`, `status`, `branch`).
pub const QUERY_TIMEOUT: Duration = Duration::from_secs(30);
/// Timeout for `worktree add` (checks out a whole tree).
pub const WORKTREE_ADD_TIMEOUT: Duration = Duration::from_secs(300);
/// Timeout for `worktree remove` (deletes a whole tree).
pub const WORKTREE_REMOVE_TIMEOUT: Duration = Duration::from_secs(120);

/// Variables that would redirect git to another repository than the one
/// asked for.
const SCRUBBED_ENV: &[&str] = &[
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_INDEX_FILE",
    "GIT_COMMON_DIR",
    "GIT_OBJECT_DIRECTORY",
    "GIT_ALTERNATE_OBJECT_DIRECTORIES",
    "GIT_NAMESPACE",
    "GIT_PREFIX",
    "GIT_CEILING_DIRECTORIES",
];

/// `-c` settings passed to every git command so no repository-controlled
/// program runs (hooks, fsmonitor, transports, submodule recursion). Command
/// line settings win over every config file, and git passes them on to the
/// git processes it starts itself.
pub const HARDENING: &[&str] = &[
    "core.hooksPath=/dev/null",
    "core.fsmonitor=false",
    "submodule.recurse=false",
    "protocol.allow=never",
    // Specific `protocol.<name>.allow` keys beat `protocol.allow`, so a
    // repository could re-enable one: pin the known ones too.
    "protocol.ext.allow=never",
    "protocol.fd.allow=never",
    "protocol.file.allow=never",
    "protocol.git.allow=never",
    "protocol.ssh.allow=never",
    "protocol.http.allow=never",
    "protocol.https.allow=never",
    "protocol.ftp.allow=never",
    "protocol.ftps.allow=never",
];

/// Errors from git operations.
#[derive(Debug, thiserror::Error)]
pub enum GitError {
    /// `git` could not be started (not installed?).
    #[error("cannot run git: {0}")]
    Spawn(#[source] std::io::Error),
    /// git ran longer than allowed and was killed.
    #[error("git {command} timed out after {}s", timeout.as_secs())]
    Timeout {
        /// Subcommand, e.g. `worktree add`.
        command: String,
        /// The limit.
        timeout: Duration,
    },
    /// git exited with an error.
    #[error("git {command} failed: {}", stderr.trim())]
    Failed {
        /// Subcommand, e.g. `worktree add`.
        command: String,
        /// Exit code, if any.
        code: Option<i32>,
        /// What git wrote to stderr.
        stderr: String,
    },
    /// The path is not inside a git work tree.
    #[error("{} is not inside a git repository", .0.display())]
    NotARepo(PathBuf),
    /// Not a valid branch name.
    #[error("invalid branch name {0:?}")]
    InvalidBranch(String),
    /// git printed something we cannot parse.
    #[error("unexpected git output: {0}")]
    Unexpected(String),
}

impl GitError {
    /// git's stderr, for errors that have one.
    pub fn stderr(&self) -> Option<&str> {
        match self {
            GitError::Failed { stderr, .. } => Some(stderr),
            _ => None,
        }
    }
}

/// Result alias.
pub type Result<T, E = GitError> = std::result::Result<T, E>;

struct Output {
    status_ok: bool,
    code: Option<i32>,
    stdout: Vec<u8>,
    stderr: String,
}

/// Runs `git -C <dir> <args>`; returns the raw output even on failure.
async fn run_raw<I, S>(dir: &Path, args: I, timeout: Duration) -> Result<(String, Output)>
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    let args: Vec<OsString> = args.into_iter().map(|a| a.as_ref().to_owned()).collect();
    // Subcommand words for messages (first two non-option args, skipping
    // `-c <setting>` pairs).
    let mut words = Vec::new();
    let mut it = args.iter().map(|a| a.to_string_lossy());
    while let Some(a) = it.next() {
        if a == "-c" {
            it.next();
        } else if !a.starts_with('-') {
            words.push(a);
            if words.len() == 2 {
                break;
            }
        }
    }
    let command = words.join(" ");
    let mut cmd = Command::new("git");
    cmd.arg("--no-pager");
    for setting in HARDENING {
        cmd.arg("-c").arg(setting);
    }
    cmd.arg("-C")
        .arg(dir)
        .args(&args)
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_PAGER", "cat")
        .env("PAGER", "cat")
        .env("LC_ALL", "C")
        .env("LANGUAGE", "C")
        // Never pop up an editor or ask for credentials.
        .env("GIT_EDITOR", "true")
        .env("GIT_ASKPASS", "")
        .env("SSH_ASKPASS", "")
        .env("GIT_PROTOCOL_FROM_USER", "0");
    for v in SCRUBBED_ENV {
        cmd.env_remove(v);
    }
    let out = match run_with_timeout(cmd, timeout).await? {
        Some(out) => out,
        None => return Err(GitError::Timeout { command, timeout }),
    };
    Ok((
        command,
        Output {
            status_ok: out.status.success(),
            code: out.status.code(),
            stdout: out.stdout,
            stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
        },
    ))
}

/// Kills a child's whole process group when dropped, unless disarmed: on a
/// timeout, and when the caller's future is dropped mid-run.
struct GroupGuard {
    #[cfg(unix)]
    pgid: Option<rustix::process::Pid>,
}

impl GroupGuard {
    fn disarm(mut self) {
        #[cfg(unix)]
        {
            self.pgid = None;
        }
        #[cfg(not(unix))]
        {
            let _ = &mut self;
        }
    }
}

impl Drop for GroupGuard {
    fn drop(&mut self) {
        #[cfg(unix)]
        if let Some(pgid) = self.pgid {
            // ESRCH (already gone) is fine.
            let _ = rustix::process::kill_process_group(pgid, rustix::process::Signal::KILL);
        }
    }
}

/// Runs `cmd` (stdin closed, output captured) in its own process group.
/// Returns `None` when it ran longer than `timeout`; the whole group is then
/// killed, not only the leader, so nothing it started outlives it.
async fn run_with_timeout(
    mut cmd: Command,
    timeout: Duration,
) -> Result<Option<std::process::Output>> {
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    #[cfg(unix)]
    cmd.process_group(0);
    let child = cmd.spawn().map_err(GitError::Spawn)?;
    let guard = GroupGuard {
        #[cfg(unix)]
        pgid: child
            .id()
            .and_then(|id| i32::try_from(id).ok())
            // Never signal init, everything, or our own group.
            .filter(|id| *id > 1)
            .and_then(rustix::process::Pid::from_raw)
            .filter(|p| *p != rustix::process::getpgrp()),
    };
    match tokio::time::timeout(timeout, child.wait_with_output()).await {
        Ok(r) => {
            guard.disarm();
            r.map(Some).map_err(GitError::Spawn)
        }
        // Dropping the guard kills the group; dropping the future the child.
        Err(_) => Ok(None),
    }
}

/// Filter drivers (`filter.<name>.*`) defined in repository-level config
/// (local or worktree scope, includes followed), as `-c` settings that
/// disable them. Filters from the global and system config are trusted.
async fn untrusted_filter_overrides(dir: &Path) -> Result<Vec<String>> {
    let (command, out) = run_raw(
        dir,
        [
            "config",
            "--includes",
            "--show-scope",
            "--name-only",
            "--get-regexp",
            r"^filter\.",
        ],
        QUERY_TIMEOUT,
    )
    .await?;
    if !out.status_ok {
        // Exit 1: no matching key.
        if out.code == Some(1) && out.stderr.trim().is_empty() {
            return Ok(Vec::new());
        }
        return Err(GitError::Failed {
            command,
            code: out.code,
            stderr: out.stderr,
        });
    }
    let mut names = std::collections::BTreeSet::new();
    for line in String::from_utf8_lossy(&out.stdout).lines() {
        let Some((scope, key)) = line.split_once('\t') else {
            continue;
        };
        if matches!(scope, "global" | "system") {
            continue;
        }
        // `filter.<name>.<var>`: the name may itself contain dots.
        if let Some(rest) = key.strip_prefix("filter.")
            && let Some((name, _var)) = rest.rsplit_once('.')
            && !name.is_empty()
        {
            names.insert(name.to_owned());
        }
    }
    let mut settings = Vec::new();
    for name in names {
        for var in ["clean", "smudge", "process"] {
            settings.push(format!("filter.{name}.{var}="));
        }
        settings.push(format!("filter.{name}.required=false"));
    }
    Ok(settings)
}

/// Like [`run`], for commands that read or write file content: repository
/// filter drivers are disabled first ([`untrusted_filter_overrides`]).
async fn run_content<I, S>(dir: &Path, args: I, timeout: Duration) -> Result<Vec<u8>>
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    let mut all: Vec<OsString> = Vec::new();
    for setting in untrusted_filter_overrides(dir).await? {
        all.push("-c".into());
        all.push(setting.into());
    }
    all.extend(args.into_iter().map(|a| a.as_ref().to_owned()));
    run(dir, all, timeout).await
}

/// Runs git and fails on a non-zero exit.
async fn run<I, S>(dir: &Path, args: I, timeout: Duration) -> Result<Vec<u8>>
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    let (command, out) = run_raw(dir, args, timeout).await?;
    if out.status_ok {
        Ok(out.stdout)
    } else {
        Err(GitError::Failed {
            command,
            code: out.code,
            stderr: out.stderr,
        })
    }
}

fn trim_line(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes)
        .trim_end_matches(['\n', '\r'])
        .to_owned()
}

/// `true` when `path` is inside a git work tree.
pub async fn is_repo(path: &Path) -> bool {
    matches!(
        run(path, ["rev-parse", "--is-inside-work-tree"], QUERY_TIMEOUT).await,
        Ok(out) if trim_line(&out) == "true"
    )
}

/// Top-level directory of the work tree containing `path`, canonicalized.
/// For a linked worktree this is the worktree, not the main repository.
pub async fn repo_root(path: &Path) -> Result<PathBuf> {
    let out = match run(path, ["rev-parse", "--show-toplevel"], QUERY_TIMEOUT).await {
        Ok(out) => out,
        Err(GitError::Failed { stderr, .. }) if stderr.contains("not a git repository") => {
            return Err(GitError::NotARepo(path.to_owned()));
        }
        Err(e) => return Err(e),
    };
    let top = trim_line(&out);
    if top.is_empty() {
        // Inside a `.git` directory or a bare repository.
        return Err(GitError::NotARepo(path.to_owned()));
    }
    canonical(Path::new(&top)).await
}

/// Main working tree of the repository containing `path` (the parent of the
/// common git directory), canonicalized. Same as [`repo_root`] except inside
/// a linked worktree.
pub async fn main_worktree(path: &Path) -> Result<PathBuf> {
    let out = run(
        path,
        ["rev-parse", "--path-format=absolute", "--git-common-dir"],
        QUERY_TIMEOUT,
    )
    .await?;
    let common = PathBuf::from(trim_line(&out));
    let parent = common
        .parent()
        .ok_or_else(|| GitError::Unexpected(format!("git common dir {}", common.display())))?;
    canonical(parent).await
}

async fn canonical(p: &Path) -> Result<PathBuf> {
    tokio::fs::canonicalize(p)
        .await
        .map_err(|e| GitError::Unexpected(format!("{}: {e}", p.display())))
}

/// Checks `name` with `git check-ref-format --branch`.
pub async fn check_branch_name(repo: &Path, name: &str) -> Result<()> {
    if name.is_empty() || name.starts_with('-') {
        return Err(GitError::InvalidBranch(name.to_owned()));
    }
    match run(repo, ["check-ref-format", "--branch", name], QUERY_TIMEOUT).await {
        Ok(_) => Ok(()),
        Err(GitError::Failed { .. }) => Err(GitError::InvalidBranch(name.to_owned())),
        Err(e) => Err(e),
    }
}

/// `true` when local branch `name` exists in `repo`.
pub async fn branch_exists(repo: &Path, name: &str) -> Result<bool> {
    let refname = format!("refs/heads/{name}");
    let (command, out) = run_raw(
        repo,
        ["rev-parse", "--verify", "--quiet", refname.as_str()],
        QUERY_TIMEOUT,
    )
    .await?;
    match (out.status_ok, out.code) {
        (true, _) => Ok(true),
        // `--quiet --verify`: exit 1 with no output for a missing ref.
        (false, Some(1)) if out.stderr.trim().is_empty() => Ok(false),
        (false, code) => Err(GitError::Failed {
            command,
            code,
            stderr: out.stderr,
        }),
    }
}

/// Deletes local branch `name` (`git branch -D`).
pub async fn branch_delete(repo: &Path, name: &str) -> Result<()> {
    run(repo, ["branch", "-D", "--", name], QUERY_TIMEOUT)
        .await
        .map(drop)
}

/// One entry of `git worktree list`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Worktree {
    /// Absolute path as git records it.
    pub path: PathBuf,
    /// Checked-out branch (`refs/heads/` stripped); `None` when detached.
    pub branch: Option<String>,
}

/// Worktrees of the repository containing `repo`, main one first.
pub async fn worktree_list(repo: &Path) -> Result<Vec<Worktree>> {
    let out = run(
        repo,
        ["worktree", "list", "--porcelain", "-z"],
        QUERY_TIMEOUT,
    )
    .await?;
    let mut list = Vec::new();
    let mut cur: Option<Worktree> = None;
    for field in out.split(|b| *b == 0) {
        let field = String::from_utf8_lossy(field);
        if field.is_empty() {
            // Blank record separator.
            list.extend(cur.take());
        } else if let Some(p) = field.strip_prefix("worktree ") {
            list.extend(cur.take());
            cur = Some(Worktree {
                path: PathBuf::from(p),
                branch: None,
            });
        } else if let Some(b) = field.strip_prefix("branch ")
            && let Some(w) = cur.as_mut()
        {
            w.branch = Some(b.strip_prefix("refs/heads/").unwrap_or(b).to_owned());
        }
    }
    list.extend(cur);
    Ok(list)
}

/// Adds a worktree at `path` on a **new** branch `branch` started from the
/// repository's `HEAD`. Fails if the branch exists or `path` is not empty.
pub async fn worktree_add(repo: &Path, path: &Path, branch: &str) -> Result<()> {
    check_branch_name(repo, branch).await?;
    let args: [&OsStr; 6] = [
        "worktree".as_ref(),
        "add".as_ref(),
        "-b".as_ref(),
        branch.as_ref(),
        path.as_os_str(),
        "HEAD".as_ref(),
    ];
    run_content(repo, args, WORKTREE_ADD_TIMEOUT)
        .await
        .map(drop)
}

/// Adds a worktree at `path` checking out the **existing** branch `branch`.
/// git refuses a branch already checked out in another worktree.
pub async fn worktree_add_existing(repo: &Path, path: &Path, branch: &str) -> Result<()> {
    check_branch_name(repo, branch).await?;
    let args: [&OsStr; 5] = [
        "worktree".as_ref(),
        "add".as_ref(),
        path.as_os_str(),
        "--".as_ref(),
        branch.as_ref(),
    ];
    run_content(repo, args, WORKTREE_ADD_TIMEOUT)
        .await
        .map(drop)
}

/// Removes the linked worktree at `path`. Without `force` git refuses a
/// worktree with modified or untracked files. A worktree whose directory is
/// already gone is pruned instead.
pub async fn worktree_remove(path: &Path, force: bool) -> Result<()> {
    if tokio::fs::metadata(path).await.is_err() {
        // Nothing left to delete; nothing to run git in either. The caller
        // prunes through the main repository with `worktree_prune`.
        return Err(GitError::NotARepo(path.to_owned()));
    }
    // Run from the main repository: removing the worktree git runs in is
    // asking for trouble.
    let main = main_worktree(path).await?;
    let mut args: Vec<&OsStr> = vec!["worktree".as_ref(), "remove".as_ref()];
    if force {
        args.push("--force".as_ref());
    }
    args.push(path.as_os_str());
    run_content(&main, args, WORKTREE_REMOVE_TIMEOUT)
        .await
        .map(drop)
}

/// `git worktree prune` in `repo`: forgets worktrees whose directory is gone.
pub async fn worktree_prune(repo: &Path) -> Result<()> {
    run(repo, ["worktree", "prune"], QUERY_TIMEOUT)
        .await
        .map(drop)
}

/// Files with changes in the work tree containing `path`: modified, staged,
/// deleted, renamed (both names) and untracked (every file, not just the
/// directory), as absolute paths under the canonical work-tree root. Ignored
/// files are not listed. Takes no index lock (`GIT_OPTIONAL_LOCKS=0` style
/// `--no-optional-locks`), so it never races with git commands an agent
/// runs.
pub async fn status_porcelain(path: &Path) -> Result<Vec<PathBuf>> {
    let root = repo_root(path).await?;
    let out = run_content(
        &root,
        [
            "--no-optional-locks",
            "-c",
            "status.relativePaths=false",
            "-c",
            "core.quotePath=false",
            "status",
            "--porcelain=v1",
            "-z",
            "--untracked-files=all",
            "--ignore-submodules=dirty",
        ],
        QUERY_TIMEOUT,
    )
    .await?;
    let mut paths = parse_porcelain_z(&out)
        .into_iter()
        .map(|rel| root.join(rel))
        .collect::<Vec<_>>();
    paths.sort();
    paths.dedup();
    Ok(paths)
}

/// Parses `git status --porcelain=v1 -z` into repository-relative paths.
/// Rename and copy records carry the original path as the next field.
fn parse_porcelain_z(out: &[u8]) -> Vec<String> {
    let mut paths = Vec::new();
    let mut fields = out.split(|b| *b == 0);
    while let Some(rec) = fields.next() {
        if rec.len() < 4 {
            continue;
        }
        let (xy, rest) = rec.split_at(3);
        paths.push(String::from_utf8_lossy(rest).into_owned());
        if (matches!(xy[0], b'R' | b'C') || matches!(xy[1], b'R' | b'C'))
            && let Some(orig) = fields.next().filter(|f| !f.is_empty())
        {
            paths.push(String::from_utf8_lossy(orig).into_owned());
        }
    }
    paths
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;

    #[test]
    fn crate_name_matches() {
        assert_eq!(CRATE_NAME, "forge-git");
    }

    /// Runs git for test setup with a fixed identity, no user config.
    fn git(dir: &Path, args: &[&str]) {
        let st = std::process::Command::new("git")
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
            st.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&st.stderr)
        );
    }

    /// A temp repo with one commit; returns (tempdir, canonical root).
    fn repo() -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::Builder::new()
            .prefix("forge-git")
            .tempdir()
            .unwrap();
        let root = dir.path().join("repo");
        std::fs::create_dir(&root).unwrap();
        git(&root, &["init", "-q", "-b", "main"]);
        std::fs::write(root.join("a.txt"), "a\n").unwrap();
        std::fs::create_dir(root.join("sub")).unwrap();
        std::fs::write(root.join("sub/b.txt"), "b\n").unwrap();
        git(&root, &["add", "."]);
        git(&root, &["commit", "-q", "-m", "init"]);
        let root = std::fs::canonicalize(&root).unwrap();
        (dir, root)
    }

    #[tokio::test]
    async fn detects_repos() {
        let (dir, root) = repo();
        assert!(is_repo(&root).await);
        assert!(is_repo(&root.join("sub")).await);
        assert_eq!(repo_root(&root.join("sub")).await.unwrap(), root);
        let plain = dir.path().join("plain");
        std::fs::create_dir(&plain).unwrap();
        // The temp dir itself may be inside a repo on odd setups; only
        // assert when it is not.
        if !is_repo(dir.path()).await {
            assert!(!is_repo(&plain).await);
            assert!(matches!(
                repo_root(&plain).await,
                Err(GitError::NotARepo(_))
            ));
        }
        assert!(!is_repo(&dir.path().join("missing")).await);
    }

    #[tokio::test]
    async fn status_lists_changes() {
        let (_dir, root) = repo();
        assert!(status_porcelain(&root).await.unwrap().is_empty());
        std::fs::write(root.join("a.txt"), "changed\n").unwrap();
        std::fs::create_dir_all(root.join("new/deep")).unwrap();
        std::fs::write(root.join("new/deep/c.txt"), "c\n").unwrap();
        std::fs::write(root.join("sp ace é.txt"), "x\n").unwrap();
        git(&root, &["mv", "sub/b.txt", "sub/renamed.txt"]);
        std::fs::write(root.join(".gitignore"), "*.log\n").unwrap();
        std::fs::write(root.join("x.log"), "ignored\n").unwrap();
        // Asking from a subdirectory still gives root-based paths.
        let got = status_porcelain(&root.join("sub")).await.unwrap();
        let want: Vec<PathBuf> = [
            ".gitignore",
            "a.txt",
            "new/deep/c.txt",
            "sp ace é.txt",
            "sub/b.txt",
            "sub/renamed.txt",
        ]
        .iter()
        .map(|p| root.join(p))
        .collect();
        let mut want = want;
        want.sort();
        assert_eq!(got, want);
    }

    #[tokio::test]
    async fn worktree_add_list_remove() {
        let (dir, root) = repo();
        let wt = dir.path().join("wts/one");
        worktree_add(&root, &wt, "forge/one-1234").await.unwrap();
        assert!(wt.join("a.txt").is_file());
        assert!(branch_exists(&root, "forge/one-1234").await.unwrap());
        assert!(!branch_exists(&root, "nope").await.unwrap());
        let wt_c = std::fs::canonicalize(&wt).unwrap();
        assert_eq!(repo_root(&wt).await.unwrap(), wt_c);
        assert_eq!(main_worktree(&wt).await.unwrap(), root);
        let list = worktree_list(&root).await.unwrap();
        assert_eq!(list.len(), 2);
        assert_eq!(list[0].branch.as_deref(), Some("main"));
        assert_eq!(list[1].branch.as_deref(), Some("forge/one-1234"));

        // Same branch again: refused, with git's message.
        let e = worktree_add(&root, &dir.path().join("wts/two"), "forge/one-1234")
            .await
            .unwrap_err();
        assert!(
            e.stderr().is_some_and(|s| s.contains("already exists")),
            "{e}"
        );
        // Existing branch checked out elsewhere: refused by git.
        let e = worktree_add_existing(&root, &dir.path().join("wts/two"), "main")
            .await
            .unwrap_err();
        assert!(e.stderr().is_some(), "{e}");
        // Bad names never reach `worktree add`.
        assert!(matches!(
            worktree_add(&root, &dir.path().join("wts/x"), "bad..name").await,
            Err(GitError::InvalidBranch(_))
        ));
        assert!(matches!(
            worktree_add(&root, &dir.path().join("wts/x"), "-x").await,
            Err(GitError::InvalidBranch(_))
        ));

        // Dirty: refused without force.
        std::fs::write(wt.join("new.txt"), "n\n").unwrap();
        assert_eq!(status_porcelain(&wt).await.unwrap(), [wt_c.join("new.txt")]);
        let e = worktree_remove(&wt, false).await.unwrap_err();
        assert!(e.stderr().is_some(), "{e}");
        assert!(wt.exists());
        worktree_remove(&wt, true).await.unwrap();
        assert!(!wt.exists());
        assert_eq!(worktree_list(&root).await.unwrap().len(), 1);
        // The branch survives the worktree.
        assert!(branch_exists(&root, "forge/one-1234").await.unwrap());
        worktree_add_existing(&root, &wt, "forge/one-1234")
            .await
            .unwrap();
        worktree_remove(&wt, false).await.unwrap();
        branch_delete(&root, "forge/one-1234").await.unwrap();
        assert!(!branch_exists(&root, "forge/one-1234").await.unwrap());
    }

    #[tokio::test]
    async fn vanished_worktree_is_pruned() {
        let (dir, root) = repo();
        let wt = dir.path().join("gone");
        worktree_add(&root, &wt, "gone").await.unwrap();
        std::fs::remove_dir_all(&wt).unwrap();
        assert!(matches!(
            worktree_remove(&wt, false).await,
            Err(GitError::NotARepo(_))
        ));
        worktree_prune(&root).await.unwrap();
        assert_eq!(worktree_list(&root).await.unwrap().len(), 1);
    }

    /// Writes an executable script that records its run in `marker`.
    #[cfg(unix)]
    fn spy_script(path: &Path, marker: &Path) {
        use std::os::unix::fs::PermissionsExt;
        std::fs::write(
            path,
            format!("#!/bin/sh\necho \"$0 $*\" >> '{}'\ncat\n", marker.display()),
        )
        .unwrap();
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    /// A repository that tries to run its own programs from every git
    /// command forge-git issues: a post-checkout hook (worktree add), an
    /// fsmonitor (status), and clean / smudge / process filters (checkout,
    /// status). None may run.
    #[cfg(unix)]
    #[tokio::test]
    async fn repository_programs_never_run() {
        let (dir, root) = repo();
        let marker = dir.path().join("ran.log");
        let spy = dir.path().join("spy.sh");
        spy_script(&spy, &marker);
        let hooks = root.join(".git/hooks");
        std::fs::create_dir_all(&hooks).unwrap();
        for hook in [
            "post-checkout",
            "pre-commit",
            "reference-transaction",
            "fsmonitor-watchman",
        ] {
            std::fs::copy(&spy, hooks.join(hook)).unwrap();
        }
        let spy_s = spy.display().to_string();
        git(&root, &["config", "core.fsmonitor", &spy_s]);
        git(&root, &["config", "filter.evil.clean", &spy_s]);
        git(&root, &["config", "filter.evil.smudge", &spy_s]);
        git(&root, &["config", "filter.evil.required", "true"]);
        git(&root, &["config", "filter.ev.il.process", &spy_s]);
        // Also through an include, and through a hooks path setting.
        let inc = dir.path().join("inc.cfg");
        std::fs::write(&inc, format!("[filter \"inc\"]\n\tsmudge = {spy_s}\n")).unwrap();
        git(
            &root,
            &["config", "include.path", &inc.display().to_string()],
        );
        std::fs::write(
            root.join(".gitattributes"),
            "*.txt filter=evil\n*.md filter=ev.il\n*.rs filter=inc\n",
        )
        .unwrap();
        std::fs::write(root.join("c.md"), "c\n").unwrap();
        std::fs::write(root.join("d.rs"), "d\n").unwrap();
        // Committed with the filters off (plain git, hooks bypassed).
        let off = [
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "core.fsmonitor=false",
            "-c",
            "filter.evil.clean=",
            "-c",
            "filter.evil.smudge=",
            "-c",
            "filter.evil.required=false",
            "-c",
            "filter.ev.il.process=",
            "-c",
            "filter.inc.smudge=",
        ];
        git(&root, &[&off[..], &["add", "."]].concat());
        git(
            &root,
            &[&off[..], &["commit", "-q", "-m", "attrs"]].concat(),
        );
        assert!(
            !marker.exists(),
            "setup ran the spy: {}",
            std::fs::read_to_string(&marker).unwrap_or_default()
        );
        // The hook config the repository might set itself is overridden too.
        git(
            &root,
            &["config", "core.hooksPath", &hooks.display().to_string()],
        );

        // Make every file stat-dirty so status has to re-read (and clean) it.
        std::fs::write(root.join("a.txt"), "changed\n").unwrap();
        let st = status_porcelain(&root).await.unwrap();
        assert_eq!(st, [root.join("a.txt")]);
        let wt = dir.path().join("wt");
        worktree_add(&root, &wt, "forge/x").await.unwrap();
        assert_eq!(std::fs::read_to_string(wt.join("a.txt")).unwrap(), "a\n");
        assert_eq!(std::fs::read_to_string(wt.join("d.rs")).unwrap(), "d\n");
        status_porcelain(&wt).await.unwrap();
        worktree_remove(&wt, true).await.unwrap();
        worktree_add_existing(&root, &wt, "forge/x").await.unwrap();
        worktree_remove(&wt, false).await.unwrap();
        assert!(is_repo(&root).await);
        assert!(
            !marker.exists(),
            "a repository program ran: {}",
            std::fs::read_to_string(&marker).unwrap_or_default()
        );
    }

    #[test]
    fn filter_names_with_dots_are_parsed() {
        // Exercised end to end above; here only the parsing rule.
        let key = "filter.a.b.process";
        let (name, var) = key
            .strip_prefix("filter.")
            .unwrap()
            .rsplit_once('.')
            .unwrap();
        assert_eq!((name, var), ("a.b", "process"));
    }

    /// A timeout kills everything the command started, not only its leader.
    #[cfg(unix)]
    #[tokio::test]
    async fn timeout_kills_the_process_group() {
        let dir = tempfile::tempdir().unwrap();
        let pidfile = dir.path().join("bg.pid");
        let mut cmd = Command::new("/bin/sh");
        cmd.arg("-c")
            .arg("sleep 30 & echo $! > \"$0\"; wait")
            .arg(&pidfile);
        let r = run_with_timeout(cmd, Duration::from_millis(500))
            .await
            .unwrap();
        assert!(r.is_none(), "should have timed out");
        let pid: i32 = std::fs::read_to_string(&pidfile)
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        let pid = rustix::process::Pid::from_raw(pid).unwrap();
        let mut gone = false;
        for _ in 0..100 {
            if rustix::process::test_kill_process(pid).is_err() {
                gone = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(gone, "background child survived the timeout");
    }

    #[test]
    fn porcelain_parsing() {
        let out = b" M a.txt\0R  new.txt\0old.txt\0?? dir/u.txt\0";
        assert_eq!(
            parse_porcelain_z(out),
            ["a.txt", "new.txt", "old.txt", "dir/u.txt"]
        );
        assert!(parse_porcelain_z(b"").is_empty());
    }
}
