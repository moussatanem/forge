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

pub mod diff;
pub mod shadow_cmd;

pub use diff::{FilePatch, FileStatus, Hunk, Line, LineKind, parse_unified};
pub use shadow_cmd::{
    DiffStat, DiffStatList, GitCmd, GitOutput, RECORDER_EMAIL, RECORDER_NAME, SHADOW_TIMEOUT,
    git_available, probe_ignorecase, rev_parse,
};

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
    /// The revision does not name a commit (or is not acceptable as one,
    /// e.g. it starts with `-`).
    #[error("unknown revision {0:?}")]
    BadRevision(String),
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

/// Builds `git -C <dir> <args>` with the hardening settings and a clean
/// environment. Returns the subcommand words (for messages) and the command.
fn git_command(dir: &Path, args: &[OsString]) -> (String, Command) {
    let command = command_words(args);
    let mut cmd = Command::new("git");
    cmd.arg("--no-pager");
    for setting in HARDENING {
        cmd.arg("-c").arg(setting);
    }
    cmd.arg("-C")
        .arg(dir)
        .args(args)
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
    // Unit tests never depend on the developer's own git configuration.
    #[cfg(test)]
    cmd.env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1");
    (command, cmd)
}

/// Subcommand words of `args` for messages: the first two non-option
/// arguments, skipping `-c <setting>` pairs.
fn command_words(args: &[OsString]) -> String {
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
    words.join(" ")
}

/// Runs `git -C <dir> <args>`; returns the raw output even on failure.
async fn run_raw<I, S>(dir: &Path, args: I, timeout: Duration) -> Result<(String, Output)>
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    let args: Vec<OsString> = args.into_iter().map(|a| a.as_ref().to_owned()).collect();
    let (command, cmd) = git_command(dir, &args);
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

/// Like [`run`], but reads at most `max_bytes` of stdout. When git writes
/// more, it is stopped (its process group killed) and the first `max_bytes`
/// are returned with `true`. A failure exit is only an error when the
/// output was not cut.
async fn run_capped(
    dir: &Path,
    args: Vec<OsString>,
    timeout: Duration,
    max_bytes: usize,
) -> Result<(Vec<u8>, bool)> {
    let (command, cmd) = git_command(dir, &args);
    let out = exec(command, cmd, None, timeout, Some(max_bytes)).await?;
    out.into_capped()
}

/// Raw result of [`exec`].
#[derive(Debug)]
pub(crate) struct Exec {
    /// Subcommand words, for messages.
    pub(crate) command: String,
    /// Exit status was success.
    pub(crate) ok: bool,
    /// Exit code, if any.
    pub(crate) code: Option<i32>,
    /// stdout (at most the cap).
    pub(crate) stdout: Vec<u8>,
    /// stdout was cut at the cap and git was killed.
    pub(crate) cut: bool,
    /// The start of stderr.
    pub(crate) stderr: String,
}

impl Exec {
    /// `(stdout, cut)`; a failure exit is an error unless the output was
    /// cut (the kill caused it).
    pub(crate) fn into_capped(self) -> Result<(Vec<u8>, bool)> {
        if self.cut || self.ok {
            Ok((self.stdout, self.cut))
        } else {
            Err(self.into_error())
        }
    }

    /// stdout; a failure exit is an error.
    pub(crate) fn into_stdout(self) -> Result<Vec<u8>> {
        if self.ok {
            Ok(self.stdout)
        } else {
            Err(self.into_error())
        }
    }

    pub(crate) fn into_error(self) -> GitError {
        GitError::Failed {
            command: self.command,
            code: self.code,
            stderr: self.stderr,
        }
    }
}

/// Runs `cmd` in its own process group, feeding it `stdin` (closed when
/// `None`) and reading at most `max_bytes` of stdout (all when `None`).
/// When git writes more than the cap it is stopped (its process group
/// killed) and the output marked cut. On timeout, or when the caller's
/// future is dropped, the whole group is killed. Never fails on git's exit
/// status: the caller decides.
pub(crate) async fn exec(
    command: String,
    mut cmd: Command,
    stdin: Option<Vec<u8>>,
    timeout: Duration,
    max_bytes: Option<usize>,
) -> Result<Exec> {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    /// stderr kept for messages; the rest is drained.
    const STDERR_KEEP: u64 = 64 * 1024;

    cmd.stdin(if stdin.is_some() {
        Stdio::piped()
    } else {
        Stdio::null()
    })
    .stdout(Stdio::piped())
    .stderr(Stdio::piped())
    .kill_on_drop(true);
    #[cfg(unix)]
    cmd.process_group(0);
    let mut child = cmd.spawn().map_err(GitError::Spawn)?;
    let guard = GroupGuard::for_child(&child);
    let (Some(stdout), Some(mut stderr)) = (child.stdout.take(), child.stderr.take()) else {
        return Err(GitError::Unexpected("git pipes missing".into()));
    };
    let input = match stdin {
        Some(data) => match child.stdin.take() {
            Some(pipe) => Some((pipe, data)),
            None => return Err(GitError::Unexpected("git stdin pipe missing".into())),
        },
        None => None,
    };
    let cap = max_bytes.map(|m| u64::try_from(m).unwrap_or(u64::MAX));
    let work = async {
        let write_in = async {
            if let Some((mut pipe, data)) = input {
                // git may exit without reading everything (e.g. on an
                // error): a broken pipe is not our failure.
                match pipe.write_all(&data).await {
                    Ok(()) => {}
                    Err(e) if e.kind() == std::io::ErrorKind::BrokenPipe => {}
                    Err(e) => return Err(e),
                }
                match pipe.shutdown().await {
                    Ok(()) => {}
                    Err(e) if e.kind() == std::io::ErrorKind::BrokenPipe => {}
                    Err(e) => return Err(e),
                }
                drop(pipe);
            }
            Ok::<_, std::io::Error>(())
        };
        let read_out = async {
            let mut buf = Vec::new();
            match (cap, max_bytes) {
                (Some(cap), Some(max)) => {
                    let mut limited = stdout.take(cap.saturating_add(1));
                    limited.read_to_end(&mut buf).await?;
                    let cut = buf.len() > max;
                    if cut {
                        buf.truncate(max);
                        // Dropping the pipe makes git's next write fail;
                        // the kill makes sure nothing it started keeps
                        // running either.
                        drop(limited);
                        guard.kill_now();
                    }
                    Ok::<_, std::io::Error>((buf, cut))
                }
                _ => {
                    let mut stdout = stdout;
                    stdout.read_to_end(&mut buf).await?;
                    Ok((buf, false))
                }
            }
        };
        let read_err = async {
            let mut buf = Vec::new();
            (&mut stderr)
                .take(STDERR_KEEP)
                .read_to_end(&mut buf)
                .await?;
            tokio::io::copy(&mut stderr, &mut tokio::io::sink()).await?;
            Ok::<_, std::io::Error>(buf)
        };
        let (wrote, out, err) = tokio::join!(write_in, read_out, read_err);
        let (out, cut) = out.map_err(GitError::Spawn)?;
        let err = err.map_err(GitError::Spawn)?;
        if !cut {
            wrote.map_err(GitError::Spawn)?;
        }
        if cut {
            let _ = child.start_kill();
        }
        let status = child.wait().await.map_err(GitError::Spawn)?;
        Ok::<_, GitError>((out, cut, status, err))
    };
    let (stdout, cut, status, err) = match tokio::time::timeout(timeout, work).await {
        Ok(r) => r?,
        // Dropping the guard kills the group.
        Err(_) => return Err(GitError::Timeout { command, timeout }),
    };
    guard.disarm();
    Ok(Exec {
        command,
        ok: status.success(),
        code: status.code(),
        stdout,
        cut,
        stderr: String::from_utf8_lossy(&err).into_owned(),
    })
}

/// Kills a child's whole process group when dropped, unless disarmed: on a
/// timeout, and when the caller's future is dropped mid-run.
struct GroupGuard {
    #[cfg(unix)]
    pgid: Option<rustix::process::Pid>,
}

impl GroupGuard {
    /// Guard for `child`'s process group (spawned with `process_group(0)`).
    fn for_child(child: &tokio::process::Child) -> Self {
        #[cfg(not(unix))]
        let _ = child;
        GroupGuard {
            #[cfg(unix)]
            pgid: child
                .id()
                .and_then(|id| i32::try_from(id).ok())
                // Never signal init, everything, or our own group.
                .filter(|id| *id > 1)
                .and_then(rustix::process::Pid::from_raw)
                .filter(|p| *p != rustix::process::getpgrp()),
        }
    }

    /// Kills the group now; the guard stays armed.
    fn kill_now(&self) {
        #[cfg(unix)]
        if let Some(pgid) = self.pgid {
            // ESRCH (already gone) is fine.
            let _ = rustix::process::kill_process_group(pgid, rustix::process::Signal::KILL);
        }
    }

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
        self.kill_now();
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
    let guard = GroupGuard::for_child(&child);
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

/// `args` prefixed with the `-c` settings that disable repository filter
/// drivers ([`untrusted_filter_overrides`]).
async fn content_args<I, S>(dir: &Path, args: I) -> Result<Vec<OsString>>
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
    Ok(all)
}

/// Like [`run`], for commands that read or write file content: repository
/// filter drivers are disabled first ([`untrusted_filter_overrides`]).
async fn run_content<I, S>(dir: &Path, args: I, timeout: Duration) -> Result<Vec<u8>>
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    let all = content_args(dir, args).await?;
    run(dir, all, timeout).await
}

/// Runs git; `Ok(None)` for exit 1 with an empty stderr (the "not found"
/// answer of `--quiet` queries), an error for other failures.
async fn run_quiet<I, S>(dir: &Path, args: I, timeout: Duration) -> Result<Option<Vec<u8>>>
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    let (command, out) = run_raw(dir, args, timeout).await?;
    match (out.status_ok, out.code) {
        (true, _) => Ok(Some(out.stdout)),
        (false, Some(1)) if out.stderr.trim().is_empty() => Ok(None),
        (false, code) => Err(GitError::Failed {
            command,
            code,
            stderr: out.stderr,
        }),
    }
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
    // `--quiet --verify`: exit 1 with no output for a missing ref.
    Ok(run_quiet(
        repo,
        ["rev-parse", "--verify", "--quiet", refname.as_str()],
        QUERY_TIMEOUT,
    )
    .await?
    .is_some())
}

/// Deletes local branch `name` (`git branch -D`).
pub async fn branch_delete(repo: &Path, name: &str) -> Result<()> {
    run(repo, ["branch", "-D", "--", name], QUERY_TIMEOUT)
        .await
        .map(drop)
}

/// One entry of `git worktree list`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Worktree {
    /// Absolute path as git records it.
    pub path: PathBuf,
    /// Checked-out branch (`refs/heads/` stripped); `None` when detached.
    pub branch: Option<String>,
    /// Full sha of the checked-out commit; `None` for a bare repository or
    /// an unborn branch.
    pub head: Option<String>,
    /// `HEAD` is detached.
    pub detached: bool,
    /// The bare repository itself (no work tree).
    pub bare: bool,
    /// Locked (`git worktree lock`).
    pub locked: bool,
    /// Its directory is gone; `git worktree prune` would remove it.
    pub prunable: bool,
}

/// Version of the `git` binary as (major, minor, patch), detected once.
pub async fn git_version(dir: &Path) -> Result<(u32, u32, u32)> {
    static VERSION: std::sync::OnceLock<(u32, u32, u32)> = std::sync::OnceLock::new();
    if let Some(v) = VERSION.get() {
        return Ok(*v);
    }
    let out = run(dir, ["version"], QUERY_TIMEOUT).await?;
    let text = trim_line(&out);
    let v = parse_git_version(&text)
        .ok_or_else(|| GitError::Unexpected(format!("git version {text:?}")))?;
    Ok(*VERSION.get_or_init(|| v))
}

/// Parses `git version 2.39.3 (Apple Git-145)` and the like.
fn parse_git_version(s: &str) -> Option<(u32, u32, u32)> {
    let v = s.strip_prefix("git version ")?.split_whitespace().next()?;
    let mut nums = v.split('.').map(|p| {
        let digits: String = p.chars().take_while(char::is_ascii_digit).collect();
        digits.parse::<u32>().ok()
    });
    let major = nums.next()??;
    let minor = nums.next().flatten().unwrap_or(0);
    let patch = nums.next().flatten().unwrap_or(0);
    Some((major, minor, patch))
}

/// Worktrees of the repository containing `repo`, main one first. Uses
/// `--porcelain -z` on git ≥ 2.36 and the newline format before.
pub async fn worktree_list(repo: &Path) -> Result<Vec<Worktree>> {
    let nul = matches!(git_version(repo).await, Ok(v) if v >= (2, 36, 0));
    let args: &[&str] = if nul {
        &["worktree", "list", "--porcelain", "-z"]
    } else {
        &["worktree", "list", "--porcelain"]
    };
    let out = run(repo, args, QUERY_TIMEOUT).await?;
    Ok(parse_worktree_list(&out, if nul { 0 } else { b'\n' }))
}

/// Parses `git worktree list --porcelain` records whose fields end with
/// `sep` (NUL with `-z`, newline without); a blank field ends a record.
fn parse_worktree_list(out: &[u8], sep: u8) -> Vec<Worktree> {
    let mut list = Vec::new();
    let mut cur: Option<Worktree> = None;
    for field in out.split(|b| *b == sep) {
        if field.is_empty() {
            // Blank record separator.
            list.extend(cur.take());
            continue;
        }
        let field = String::from_utf8_lossy(field);
        let (key, value) = field.split_once(' ').unwrap_or((&field, ""));
        if key == "worktree" {
            list.extend(cur.take());
            // Without `-z`, newer git quotes unusual paths.
            let path =
                if sep != 0 && value.len() >= 2 && value.starts_with('"') && value.ends_with('"') {
                    diff::unquote_str(value).unwrap_or_else(|| value.to_owned())
                } else {
                    value.to_owned()
                };
            cur = Some(Worktree {
                path: PathBuf::from(path),
                ..Worktree::default()
            });
            continue;
        }
        let Some(w) = cur.as_mut() else { continue };
        match key {
            "HEAD" => {
                w.head =
                    Some(value.to_owned()).filter(|h| !h.is_empty() && h.bytes().any(|b| b != b'0'))
            }
            "branch" => {
                w.branch = Some(
                    value
                        .strip_prefix("refs/heads/")
                        .unwrap_or(value)
                        .to_owned(),
                );
            }
            "detached" => w.detached = true,
            "bare" => w.bare = true,
            "locked" => w.locked = true,
            "prunable" => w.prunable = true,
            _ => {}
        }
    }
    list.extend(cur);
    list
}

/// Adds a worktree at `path` on a **new** branch `branch` started from the
/// repository's `HEAD`. Fails if the branch exists or `path` is not empty.
pub async fn worktree_add(repo: &Path, path: &Path, branch: &str) -> Result<()> {
    worktree_add_from(repo, path, branch, "HEAD").await
}

/// Adds a worktree at `path` on a **new** branch `branch` started from
/// `base` (any commit-ish: branch, remote branch, tag, sha). The new branch
/// never tracks `base` (`--no-track`), so a later push cannot land on the
/// base branch. Fails with [`GitError::BadRevision`] when `base` is not a
/// commit, and with git's message if the branch exists or `path` is not
/// empty.
pub async fn worktree_add_from(repo: &Path, path: &Path, branch: &str, base: &str) -> Result<()> {
    check_branch_name(repo, branch).await?;
    rev_parse_commit(repo, base).await?;
    let args: [&OsStr; 7] = [
        "worktree".as_ref(),
        "add".as_ref(),
        "--no-track".as_ref(),
        "-b".as_ref(),
        branch.as_ref(),
        path.as_os_str(),
        base.as_ref(),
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

/// Timeout for diff commands (they read every changed file).
pub const DIFF_TIMEOUT: Duration = Duration::from_secs(60);

/// Rejects revisions git could take for an option.
fn check_rev(rev: &str) -> Result<()> {
    if rev.is_empty() || rev.starts_with('-') || rev.contains('\0') {
        return Err(GitError::BadRevision(rev.to_owned()));
    }
    Ok(())
}

/// Full sha of the commit `rev` names (`rev-parse --verify <rev>^{commit}`).
/// [`GitError::BadRevision`] when it names nothing or no commit.
pub async fn rev_parse_commit(repo: &Path, rev: &str) -> Result<String> {
    check_rev(rev)?;
    let spec = format!("{rev}^{{commit}}");
    match run_quiet(
        repo,
        ["rev-parse", "--verify", "--quiet", spec.as_str()],
        QUERY_TIMEOUT,
    )
    .await
    {
        Ok(Some(out)) => Ok(trim_line(&out)),
        Ok(None) => Err(GitError::BadRevision(rev.to_owned())),
        // Some malformed revisions (`a..b`) fail with 128 even quietly.
        Err(GitError::Failed { stderr, .. }) if !stderr.contains("not a git repository") => {
            Err(GitError::BadRevision(rev.to_owned()))
        }
        Err(e) => Err(e),
    }
}

/// Best common ancestor of `a` and `b` (full sha); `None` when the
/// histories are unrelated.
pub async fn merge_base(repo: &Path, a: &str, b: &str) -> Result<Option<String>> {
    check_rev(a)?;
    check_rev(b)?;
    Ok(run_quiet(repo, ["merge-base", a, b], QUERY_TIMEOUT)
        .await?
        .map(|out| trim_line(&out)))
}

/// Default base ref for new worktrees and diffs when neither the caller nor
/// a recorded base names one: the remote default branch (`origin/HEAD`,
/// e.g. `origin/main`), else a local `main` or `master`, else `HEAD`. The
/// returned name always resolves to a commit, except `HEAD` in a repository
/// without commits.
pub async fn default_base(repo: &Path) -> Result<String> {
    if let Some(out) = run_quiet(
        repo,
        ["symbolic-ref", "--quiet", "refs/remotes/origin/HEAD"],
        QUERY_TIMEOUT,
    )
    .await?
    {
        let target = trim_line(&out);
        if let Some(short) = target.strip_prefix("refs/remotes/")
            && rev_parse_commit(repo, short).await.is_ok()
        {
            return Ok(short.to_owned());
        }
    }
    for name in ["main", "master"] {
        let spec = format!("refs/heads/{name}^{{commit}}");
        if run_quiet(
            repo,
            ["rev-parse", "--verify", "--quiet", spec.as_str()],
            QUERY_TIMEOUT,
        )
        .await?
        .is_some()
        {
            return Ok(name.to_owned());
        }
    }
    Ok("HEAD".to_owned())
}

/// What a work tree has checked out.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HeadInfo {
    /// Current branch (`refs/heads/` stripped); `None` when detached.
    pub branch: Option<String>,
    /// Full sha of `HEAD`; `None` on an unborn branch (no commit yet).
    pub sha: Option<String>,
}

/// Branch and commit checked out in the work tree containing `path`.
pub async fn head_info(path: &Path) -> Result<HeadInfo> {
    let branch = run_quiet(path, ["symbolic-ref", "--quiet", "HEAD"], QUERY_TIMEOUT)
        .await?
        .map(|out| {
            let r = trim_line(&out);
            r.strip_prefix("refs/heads/").unwrap_or(&r).to_owned()
        });
    let sha = run_quiet(
        path,
        ["rev-parse", "--verify", "--quiet", "HEAD^{commit}"],
        QUERY_TIMEOUT,
    )
    .await?
    .map(|out| trim_line(&out));
    Ok(HeadInfo { branch, sha })
}

/// One line of `git diff --name-status`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NameStatus {
    /// Status (unmerged and unknown entries are reported as modified).
    pub status: FileStatus,
    /// Repository-relative path (the new one for renames and copies).
    pub path: String,
    /// Previous path, for renames and copies.
    pub old_path: Option<String>,
    /// Similarity of a rename or copy, in percent.
    pub score: Option<u8>,
}

/// Changed files, possibly cut short.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct NameStatusList {
    /// Entries in git's order.
    pub entries: Vec<NameStatus>,
    /// git's output was larger than the byte limit; entries are missing.
    pub truncated: bool,
}

/// Parsed patches, possibly cut short.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PatchSet {
    /// One patch per file block, in git's order.
    pub files: Vec<FilePatch>,
    /// git's output was larger than the byte limit; the files after the
    /// last one returned are missing (the cut one is dropped).
    pub truncated: bool,
}

/// Untracked files, possibly cut short.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct UntrackedList {
    /// Repository-relative paths. A nested repository shows as `dir/`.
    pub paths: Vec<String>,
    /// git's output was larger than the byte limit; paths are missing.
    pub truncated: bool,
}

/// Global options and `-c` settings for diff-like commands: no index write
/// (an agent may be running git), literal pathspecs, unquoted UTF-8 paths,
/// standard `a/` `b/` prefixes, root-relative names whatever the config.
const DIFF_GLOBAL: &[&str] = &[
    "--no-optional-locks",
    "--literal-pathspecs",
    "-c",
    "core.quotePath=false",
    "-c",
    "diff.noprefix=false",
    "-c",
    "diff.mnemonicPrefix=false",
    "-c",
    "diff.relative=false",
];

/// Diff options that keep repository-chosen programs out (external diff,
/// textconv) and the output machine-readable.
const DIFF_OPTS: &[&str] = &[
    "--no-ext-diff",
    "--no-textconv",
    "--no-color",
    "-M",
    "--src-prefix=a/",
    "--dst-prefix=b/",
    "--ignore-submodules=dirty",
];

/// Builds a hardened `git diff <mode> <base> -- <paths>` run from the root
/// of the work tree containing `path`, filters disabled.
async fn diff_command(
    path: &Path,
    mode: &[&str],
    base: &str,
    paths: &[String],
) -> Result<(PathBuf, Vec<OsString>)> {
    check_rev(base)?;
    let root = repo_root(path).await?;
    let mut args: Vec<OsString> = DIFF_GLOBAL.iter().map(OsString::from).collect();
    args.push("diff".into());
    args.extend(DIFF_OPTS.iter().map(OsString::from));
    args.extend(mode.iter().map(OsString::from));
    args.push(base.into());
    args.push("--".into());
    args.extend(paths.iter().map(OsString::from));
    let args = content_args(&root, args).await?;
    Ok((root, args))
}

/// Files that differ between commit `base` (normally a merge base) and the
/// work tree containing `path`, index included; renames detected. `paths`
/// (repository-relative, literal) limits the files; empty means all. At
/// most `max_bytes` of git output are read.
pub async fn diff_name_status(
    path: &Path,
    base: &str,
    paths: &[String],
    max_bytes: usize,
) -> Result<NameStatusList> {
    let (root, args) = diff_command(path, &["--name-status", "-z"], base, paths).await?;
    let (out, truncated) = run_capped(&root, args, DIFF_TIMEOUT, max_bytes).await?;
    let mut entries = parse_name_status_z(&out);
    if truncated {
        // The last record may be cut.
        entries.pop();
    }
    Ok(NameStatusList { entries, truncated })
}

/// Parses `git diff --name-status -z`.
fn parse_name_status_z(out: &[u8]) -> Vec<NameStatus> {
    let mut entries = Vec::new();
    let mut fields = out.split(|b| *b == 0);
    while let Some(code) = fields.next() {
        let Some(&letter) = code.first() else {
            continue;
        };
        let score = std::str::from_utf8(&code[1..])
            .ok()
            .and_then(|s| s.parse::<u8>().ok());
        let status = match letter {
            b'A' => FileStatus::Added,
            b'D' => FileStatus::Deleted,
            b'R' => FileStatus::Renamed,
            b'C' => FileStatus::Copied,
            b'T' => FileStatus::TypeChanged,
            _ => FileStatus::Modified,
        };
        let Some(first) = fields.next() else { break };
        let first = String::from_utf8_lossy(first).into_owned();
        if matches!(status, FileStatus::Renamed | FileStatus::Copied) {
            let Some(second) = fields.next() else { break };
            entries.push(NameStatus {
                status,
                path: String::from_utf8_lossy(second).into_owned(),
                old_path: Some(first),
                score,
            });
        } else {
            entries.push(NameStatus {
                status,
                path: first,
                old_path: None,
                score: None,
            });
        }
    }
    entries
}

/// Unified patch (3 lines of context) between commit `base` and the work
/// tree containing `path`, index included, parsed per file. Same options
/// and `paths` rule as [`diff_name_status`]. At most `max_bytes` of patch
/// text are read; per-file limits are up to the caller ([`FilePatch::bytes`],
/// [`FilePatch::line_count`]).
pub async fn diff_patch(
    path: &Path,
    base: &str,
    paths: &[String],
    max_bytes: usize,
) -> Result<PatchSet> {
    let (root, args) = diff_command(path, &["-p", "--unified=3"], base, paths).await?;
    let (out, truncated) = run_capped(&root, args, DIFF_TIMEOUT, max_bytes).await?;
    let mut files = parse_unified(&out);
    if truncated {
        files.pop();
    }
    Ok(PatchSet { files, truncated })
}

/// Untracked, not ignored files of the work tree containing `path`
/// (`ls-files --others --exclude-standard`), repository-relative. `paths`
/// limits the search (literal); empty means all. At most `max_bytes` of git
/// output are read.
pub async fn untracked(path: &Path, paths: &[String], max_bytes: usize) -> Result<UntrackedList> {
    let root = repo_root(path).await?;
    let mut args: Vec<OsString> = [
        "--no-optional-locks",
        "--literal-pathspecs",
        "-c",
        "core.quotePath=false",
        "ls-files",
        "--others",
        "--exclude-standard",
        "--full-name",
        "-z",
        "--",
    ]
    .iter()
    .map(OsString::from)
    .collect();
    args.extend(paths.iter().map(OsString::from));
    let (out, truncated) = run_capped(&root, args, QUERY_TIMEOUT, max_bytes).await?;
    let mut list: Vec<String> = out
        .split(|b| *b == 0)
        .filter(|f| !f.is_empty())
        .map(|f| String::from_utf8_lossy(f).into_owned())
        .collect();
    if truncated {
        list.pop();
    }
    Ok(UntrackedList {
        paths: list,
        truncated,
    })
}

/// All-added patch of untracked file `rel` (repository-relative) under work
/// tree `root`, reading at most `max_bytes` of it (more marks the patch
/// truncated). A symlink is shown as its target, like git does, and never
/// followed; other non-regular files give an empty patch. NUL in the first
/// 8 KiB makes it binary.
pub async fn untracked_file_patch(root: &Path, rel: &str, max_bytes: usize) -> Result<FilePatch> {
    use std::path::Component;
    use tokio::io::AsyncReadExt;

    let relp = Path::new(rel.trim_end_matches('/'));
    if rel.is_empty() || !relp.components().all(|c| matches!(c, Component::Normal(_))) {
        return Err(GitError::Unexpected(format!("bad repository path {rel:?}")));
    }
    let full = root.join(relp);
    let io = |e: std::io::Error| GitError::Unexpected(format!("{}: {e}", full.display()));
    let meta = tokio::fs::symlink_metadata(&full).await.map_err(io)?;
    let (content, truncated) = if meta.file_type().is_symlink() {
        let target = tokio::fs::read_link(&full).await.map_err(io)?;
        (target.into_os_string().into_encoded_bytes(), false)
    } else if meta.is_file() {
        let file = tokio::fs::File::open(&full).await.map_err(io)?;
        let cap = u64::try_from(max_bytes).unwrap_or(u64::MAX);
        let mut buf = Vec::new();
        file.take(cap.saturating_add(1))
            .read_to_end(&mut buf)
            .await
            .map_err(io)?;
        let cut = buf.len() > max_bytes;
        buf.truncate(max_bytes);
        (buf, cut)
    } else {
        (Vec::new(), false)
    };
    Ok(diff::added_file_patch(rel, &content, truncated))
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
        // Diff programs: a global external diff, a per-driver one, textconv.
        git(&root, &["config", "diff.external", &spy_s]);
        git(&root, &["config", "diff.ext.command", &spy_s]);
        git(&root, &["config", "diff.spy.textconv", &spy_s]);
        git(&root, &["config", "diff.spy.cachetextconv", "false"]);
        // Also through an include, and through a hooks path setting.
        let inc = dir.path().join("inc.cfg");
        std::fs::write(&inc, format!("[filter \"inc\"]\n\tsmudge = {spy_s}\n")).unwrap();
        git(
            &root,
            &["config", "include.path", &inc.display().to_string()],
        );
        std::fs::write(
            root.join(".gitattributes"),
            "*.txt filter=evil diff=spy\n*.md filter=ev.il diff=spy\n*.rs filter=inc diff=ext\n",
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

        // Diff helpers, with stat-dirty, staged and untracked content.
        let base = default_base(&root).await.unwrap();
        let mb = merge_base(&root, &base, "HEAD").await.unwrap().unwrap();
        assert_eq!(rev_parse_commit(&root, "HEAD").await.unwrap(), mb);
        head_info(&root).await.unwrap();
        worktree_list(&root).await.unwrap();
        std::fs::write(root.join("c.md"), "changed c\n").unwrap();
        std::fs::write(root.join("d.rs"), "changed d\n").unwrap();
        std::fs::write(root.join("new.txt"), "new\n").unwrap();
        let ns = diff_name_status(&root, &mb, &[], 1 << 20).await.unwrap();
        assert_eq!(ns.entries.len(), 3, "{ns:?}");
        let p = diff_patch(&root, &mb, &[], 1 << 20).await.unwrap();
        assert_eq!(p.files.len(), 3);
        // Raw content, not a converted one.
        let a = p.files.iter().find(|f| f.path == "a.txt").unwrap();
        assert!(a.hunks[0].lines.iter().any(|l| l.text == "changed"));
        let u = untracked(&root, &[], 1 << 20).await.unwrap();
        assert_eq!(u.paths, ["new.txt"]);
        untracked_file_patch(&root, "new.txt", 1 << 20)
            .await
            .unwrap();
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

    /// Output of a setup git command.
    fn git_out(dir: &Path, args: &[&str]) -> String {
        let out = std::process::Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .env_remove("GIT_INDEX_FILE")
            .output()
            .unwrap();
        assert!(out.status.success(), "git {args:?}");
        String::from_utf8_lossy(&out.stdout).trim().to_owned()
    }

    fn sha(dir: &Path, rev: &str) -> String {
        git_out(dir, &["rev-parse", rev])
    }

    const BIG: usize = 1 << 20;

    #[tokio::test]
    async fn empty_diff() {
        let (_dir, root) = repo();
        let head = sha(&root, "HEAD");
        assert!(
            diff_name_status(&root, &head, &[], BIG)
                .await
                .unwrap()
                .entries
                .is_empty()
        );
        let p = diff_patch(&root, &head, &[], BIG).await.unwrap();
        assert!(p.files.is_empty() && !p.truncated);
        assert!(untracked(&root, &[], BIG).await.unwrap().paths.is_empty());
    }

    /// Every kind of change, through git and the parser.
    #[tokio::test]
    async fn diff_parses_real_changes() {
        let (_dir, root) = repo();
        let w = |p: &str, c: &[u8]| std::fs::write(root.join(p), c).unwrap();
        let long: String = (1..=30).map(|i| format!("line {i}\n")).collect();
        let moved: String = (1..=20).map(|i| format!("moved {i}\n")).collect();
        w("multi.txt", long.as_bytes());
        w("old name.txt", moved.as_bytes());
        w("gone.txt", b"bye\n");
        w("bin.dat", b"\x00\x01\x02");
        w("nonl.txt", b"x\ny");
        w("crlf.txt", b"a\r\nb\r\n");
        w("é ü.txt", b"u\n");
        w("-dash.txt", b"d\n");
        w("q\"uote.txt", b"q\n");
        w("mode.sh", b"echo\n");
        git(&root, &["add", "."]);
        git(&root, &["commit", "-q", "-m", "more"]);
        let base = sha(&root, "HEAD");

        w(
            "multi.txt",
            long.replace("line 2\n", "LINE 2\n")
                .replace("line 28\n", "LINE 28\n")
                .as_bytes(),
        );
        git(&root, &["mv", "old name.txt", "new name.txt"]);
        w(
            "new name.txt",
            moved.replace("moved 20\n", "moved twenty\n").as_bytes(),
        );
        std::fs::remove_file(root.join("gone.txt")).unwrap();
        w("added.txt", b"new\n");
        git(&root, &["add", "added.txt"]);
        w("bin.dat", b"\x00\x09\x02");
        w("nonl.txt", b"x\nz");
        w("crlf.txt", b"a\r\nB\r\n");
        w("é ü.txt", b"v\n");
        w("-dash.txt", b"e\n");
        w("q\"uote.txt", b"r\n");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(root.join("mode.sh"), std::fs::Permissions::from_mode(0o755))
                .unwrap();
        }
        w("untracked new.txt", b"one\ntwo");

        let ns = diff_name_status(&root.join("sub"), &base, &[], BIG)
            .await
            .unwrap();
        assert!(!ns.truncated);
        let by: std::collections::HashMap<&str, &NameStatus> =
            ns.entries.iter().map(|e| (e.path.as_str(), e)).collect();
        assert_eq!(by["multi.txt"].status, FileStatus::Modified);
        assert_eq!(by["added.txt"].status, FileStatus::Added);
        assert_eq!(by["gone.txt"].status, FileStatus::Deleted);
        let r = by["new name.txt"];
        assert_eq!(r.status, FileStatus::Renamed);
        assert_eq!(r.old_path.as_deref(), Some("old name.txt"));
        assert!(r.score.is_some_and(|s| (50..100).contains(&s)));
        assert!(by.contains_key("é ü.txt"));
        assert!(by.contains_key("-dash.txt"));
        assert!(by.contains_key("q\"uote.txt"));
        assert!(!by.contains_key("untracked new.txt"));

        let p = diff_patch(&root, &base, &[], BIG).await.unwrap();
        assert!(!p.truncated);
        let f: std::collections::HashMap<&str, &FilePatch> =
            p.files.iter().map(|f| (f.path.as_str(), f)).collect();
        // Same file set as name-status.
        let mut a: Vec<_> = f.keys().copied().collect();
        let mut b: Vec<_> = by.keys().copied().collect();
        a.sort_unstable();
        b.sort_unstable();
        assert_eq!(a, b);

        let m = f["multi.txt"];
        assert_eq!(m.hunks.len(), 2);
        assert_eq!((m.additions, m.deletions), (2, 2));
        let del = m.hunks[1]
            .lines
            .iter()
            .find(|l| l.kind == LineKind::Del)
            .unwrap();
        assert_eq!((del.text.as_str(), del.old_no), ("line 28", Some(28)));
        let add = m.hunks[0]
            .lines
            .iter()
            .find(|l| l.kind == LineKind::Add)
            .unwrap();
        assert_eq!((add.text.as_str(), add.new_no), ("LINE 2", Some(2)));

        let a = f["added.txt"];
        assert_eq!(a.status, FileStatus::Added);
        assert_eq!(a.new_mode.as_deref(), Some("100644"));
        assert_eq!(a.hunks[0].lines[0].text, "new");
        let d = f["gone.txt"];
        assert_eq!((d.status, d.deletions), (FileStatus::Deleted, 1));
        let r = f["new name.txt"];
        assert_eq!(r.status, FileStatus::Renamed);
        assert_eq!(r.old_path.as_deref(), Some("old name.txt"));
        assert_eq!((r.additions, r.deletions), (1, 1));
        assert!(r.similarity.is_some());
        let b = f["bin.dat"];
        assert!(b.binary && b.hunks.is_empty());
        let n = f["nonl.txt"];
        let kinds: Vec<_> = n.hunks[0].lines.iter().map(|l| l.kind).collect();
        assert_eq!(
            kinds,
            [
                LineKind::Context,
                LineKind::Del,
                LineKind::NoNewline,
                LineKind::Add,
                LineKind::NoNewline
            ]
        );
        assert_eq!(n.hunks[0].lines[2].text, "No newline at end of file");
        let c = f["crlf.txt"];
        assert!(
            c.hunks[0]
                .lines
                .iter()
                .any(|l| l.kind == LineKind::Add && l.text == "B\r")
        );
        assert_eq!(f["é ü.txt"].hunks[0].lines[1].text, "v");
        assert_eq!(f["-dash.txt"].additions, 1);
        assert_eq!(f["q\"uote.txt"].additions, 1);
        #[cfg(unix)]
        {
            let m = f["mode.sh"];
            assert_eq!(m.status, FileStatus::Modified);
            assert_eq!(m.old_mode.as_deref(), Some("100644"));
            assert_eq!(m.new_mode.as_deref(), Some("100755"));
            assert!(m.hunks.is_empty());
        }

        // Path filter, literal (a leading dash and a glob character).
        let only = diff_patch(&root, &base, &["-dash.txt".into()], BIG)
            .await
            .unwrap();
        assert_eq!(only.files.len(), 1);
        assert_eq!(only.files[0].path, "-dash.txt");
        let none = diff_name_status(&root, &base, &["*.txt".into()], BIG)
            .await
            .unwrap();
        assert!(none.entries.is_empty());

        // Untracked files and their patches.
        let u = untracked(&root, &[], BIG).await.unwrap();
        assert_eq!(u.paths, ["untracked new.txt"]);
        let up = untracked_file_patch(&root, &u.paths[0], BIG).await.unwrap();
        assert_eq!(up.status, FileStatus::Untracked);
        assert_eq!(up.additions, 2);
        assert_eq!(up.hunks[0].lines.last().unwrap().kind, LineKind::NoNewline);
        let cut = untracked_file_patch(&root, &u.paths[0], 5).await.unwrap();
        assert!(cut.truncated);
        assert_eq!(cut.additions, 1);
        assert!(untracked_file_patch(&root, "../escape", BIG).await.is_err());
        assert!(
            untracked_file_patch(&root, "/etc/passwd", BIG)
                .await
                .is_err()
        );

        // Byte budgets.
        let small = diff_patch(&root, &base, &[], 600).await.unwrap();
        assert!(small.truncated);
        assert!(small.files.len() < p.files.len());
        for sf in &small.files {
            assert_eq!(Some(&sf), f.get(sf.path.as_str()));
        }
        let small = diff_name_status(&root, &base, &[], 20).await.unwrap();
        assert!(small.truncated);
        assert!(small.entries.len() < ns.entries.len());
        let small = untracked(&root, &[], 3).await.unwrap();
        assert!(small.truncated && small.paths.is_empty());

        // Bad bases never reach git as options.
        assert!(matches!(
            diff_patch(&root, "--output=/tmp/x", &[], BIG).await,
            Err(GitError::BadRevision(_))
        ));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn untracked_symlink_is_not_followed() {
        let (dir, root) = repo();
        let secret = dir.path().join("secret");
        std::fs::write(&secret, "s3cret\n").unwrap();
        std::os::unix::fs::symlink(&secret, root.join("link")).unwrap();
        let p = untracked_file_patch(&root, "link", BIG).await.unwrap();
        let text: Vec<_> = p.hunks[0].lines.iter().map(|l| l.text.clone()).collect();
        assert_eq!(text[0], secret.display().to_string());
        assert!(!text.iter().any(|t| t.contains("s3cret")));
    }

    #[tokio::test]
    async fn merge_base_after_base_advances() {
        let (dir, root) = repo();
        let fork = sha(&root, "HEAD");
        let wt = dir.path().join("feat");
        worktree_add_from(&root, &wt, "feat", "main").await.unwrap();
        std::fs::write(wt.join("feat.txt"), "f\n").unwrap();
        git(&wt, &["add", "."]);
        git(&wt, &["commit", "-q", "-m", "feat"]);
        std::fs::write(root.join("main.txt"), "m\n").unwrap();
        git(&root, &["add", "."]);
        git(&root, &["commit", "-q", "-m", "main moves"]);
        assert_ne!(sha(&root, "main"), fork);

        let mb = merge_base(&wt, "main", "HEAD").await.unwrap();
        assert_eq!(mb.as_deref(), Some(fork.as_str()));
        let ns = diff_name_status(&wt, &fork, &[], BIG).await.unwrap();
        let paths: Vec<_> = ns.entries.iter().map(|e| e.path.as_str()).collect();
        assert_eq!(paths, ["feat.txt"]);

        // Unrelated history.
        git(&root, &["checkout", "-q", "--orphan", "lone"]);
        git(&root, &["commit", "-q", "-m", "lone"]);
        assert_eq!(merge_base(&root, "lone", "main").await.unwrap(), None);
        assert!(matches!(
            merge_base(&root, "-x", "main").await,
            Err(GitError::BadRevision(_))
        ));
    }

    #[tokio::test]
    async fn default_base_resolution() {
        let (_dir, root) = repo();
        assert_eq!(default_base(&root).await.unwrap(), "main");
        let head = sha(&root, "HEAD");
        // origin/HEAD pointing nowhere is ignored.
        git(
            &root,
            &[
                "symbolic-ref",
                "refs/remotes/origin/HEAD",
                "refs/remotes/origin/dev",
            ],
        );
        assert_eq!(default_base(&root).await.unwrap(), "main");
        git(&root, &["update-ref", "refs/remotes/origin/dev", &head]);
        assert_eq!(default_base(&root).await.unwrap(), "origin/dev");

        // master, then plain HEAD.
        let (_d2, r2) = repo();
        git(&r2, &["branch", "-m", "main", "master"]);
        assert_eq!(default_base(&r2).await.unwrap(), "master");
        git(&r2, &["branch", "-m", "master", "trunk"]);
        assert_eq!(default_base(&r2).await.unwrap(), "HEAD");
    }

    #[tokio::test]
    async fn worktree_from_base_and_head_info() {
        let (dir, root) = repo();
        git(&root, &["checkout", "-q", "-b", "base"]);
        std::fs::write(root.join("base.txt"), "b\n").unwrap();
        git(&root, &["add", "."]);
        git(&root, &["commit", "-q", "-m", "base"]);
        let base_sha = sha(&root, "HEAD");
        git(&root, &["checkout", "-q", "main"]);
        git(
            &root,
            &["update-ref", "refs/remotes/origin/base", &base_sha],
        );

        assert_eq!(
            rev_parse_commit(&root, "base").await.unwrap(),
            base_sha.as_str()
        );
        for bad in ["nope", "-x", "", "a..b", "main:a.txt"] {
            assert!(
                matches!(
                    rev_parse_commit(&root, bad).await,
                    Err(GitError::BadRevision(_))
                ),
                "{bad}"
            );
        }

        let wt = dir.path().join("wt");
        worktree_add_from(&root, &wt, "feat", "origin/base")
            .await
            .unwrap();
        assert!(wt.join("base.txt").is_file());
        let hi = head_info(&wt).await.unwrap();
        assert_eq!(hi.branch.as_deref(), Some("feat"));
        assert_eq!(hi.sha.as_deref(), Some(base_sha.as_str()));
        // Never tracks the base.
        let upstream = std::process::Command::new("git")
            .arg("-C")
            .arg(&root)
            .args(["config", "branch.feat.merge"])
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .output()
            .unwrap();
        assert!(!upstream.status.success());

        assert!(matches!(
            worktree_add_from(&root, &dir.path().join("x"), "x", "missing").await,
            Err(GitError::BadRevision(_))
        ));
        assert!(!dir.path().join("x").exists());
        assert!(!branch_exists(&root, "x").await.unwrap());

        // Detached and unborn.
        git(&wt, &["checkout", "-q", "--detach"]);
        let hi = head_info(&wt).await.unwrap();
        assert_eq!((hi.branch, hi.sha), (None, Some(base_sha.clone())));
        let unborn = dir.path().join("unborn");
        std::fs::create_dir(&unborn).unwrap();
        git(&unborn, &["init", "-q", "-b", "start"]);
        let hi = head_info(&unborn).await.unwrap();
        assert_eq!(hi.branch.as_deref(), Some("start"));
        assert_eq!(hi.sha, None);
        assert_eq!(default_base(&unborn).await.unwrap(), "HEAD");
    }

    #[tokio::test]
    async fn worktree_list_details() {
        let (dir, root) = repo();
        let head = sha(&root, "HEAD");
        let locked = dir.path().join("locked");
        worktree_add(&root, &locked, "l").await.unwrap();
        git(
            &root,
            &["worktree", "lock", "--reason", "keep me", "locked"],
        );
        let det = dir.path().join("det");
        git(
            &root,
            &[
                "worktree",
                "add",
                "-q",
                "--detach",
                &det.display().to_string(),
            ],
        );
        let gone = dir.path().join("gone");
        worktree_add(&root, &gone, "g").await.unwrap();
        std::fs::remove_dir_all(&gone).unwrap();

        let list = worktree_list(&root).await.unwrap();
        assert_eq!(list.len(), 4);
        assert_eq!(list[0].branch.as_deref(), Some("main"));
        assert_eq!(list[0].head.as_deref(), Some(head.as_str()));
        assert!(!list[0].detached && !list[0].locked && !list[0].prunable && !list[0].bare);
        let find = |p: &Path| {
            let c = std::fs::canonicalize(p).ok();
            list.iter()
                .find(|w| {
                    w.path == p
                        || c.as_ref().is_some_and(|c| *c == w.path)
                        || w.path.ends_with(p.file_name().unwrap())
                })
                .unwrap()
        };
        assert!(find(&locked).locked);
        let d = find(&det);
        assert!(d.detached && d.branch.is_none());
        assert_eq!(d.head.as_deref(), Some(head.as_str()));
        assert!(find(&gone).prunable);
    }

    #[test]
    fn worktree_list_formats() {
        let z = b"worktree /r\0HEAD 1111\0branch refs/heads/main\0\0\
worktree /r/w\0HEAD 2222\0detached\0locked reason here\0prunable gitdir file points to non-existent location\0\0";
        let nl = b"worktree /bare\nbare\n\nworktree \"/r/q\\\"x\"\nHEAD 0000000000000000000000000000000000000000\nbranch refs/heads/new\nlocked\n\n";
        let a = parse_worktree_list(z, 0);
        assert_eq!(a.len(), 2);
        assert_eq!(a[0].head.as_deref(), Some("1111"));
        assert!(a[1].detached && a[1].locked && a[1].prunable);
        let b = parse_worktree_list(nl, b'\n');
        assert!(b[0].bare);
        assert_eq!(b[1].path, Path::new("/r/q\"x"));
        // An unborn branch has an all-zero HEAD.
        assert_eq!(b[1].head, None);
        assert!(b[1].locked);
        assert!(parse_worktree_list(b"", 0).is_empty());
    }

    #[test]
    fn git_versions() {
        assert_eq!(parse_git_version("git version 2.43.0"), Some((2, 43, 0)));
        assert_eq!(
            parse_git_version("git version 2.39.3 (Apple Git-145)"),
            Some((2, 39, 3))
        );
        assert_eq!(
            parse_git_version("git version 2.45.1.windows.1"),
            Some((2, 45, 1))
        );
        assert_eq!(parse_git_version("git version 3.0"), Some((3, 0, 0)));
        assert_eq!(parse_git_version("nope"), None);
    }

    #[test]
    fn name_status_parsing() {
        let out = b"M\0a\0R087\0old\0new\0A\0b c\0C100\0x\0y\0T\0l\0D\0gone\0";
        let e = parse_name_status_z(out);
        assert_eq!(e.len(), 6);
        assert_eq!(e[1].status, FileStatus::Renamed);
        assert_eq!(
            (e[1].path.as_str(), e[1].old_path.as_deref(), e[1].score),
            ("new", Some("old"), Some(87))
        );
        assert_eq!(e[3].status, FileStatus::Copied);
        assert_eq!(e[4].status, FileStatus::TypeChanged);
        assert_eq!(e[5].status, FileStatus::Deleted);
        // Cut records never panic.
        for cut in 0..out.len() {
            let _ = parse_name_status_z(&out[..cut]);
        }
    }
}
