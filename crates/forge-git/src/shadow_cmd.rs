//! Hardened git commands for a private ("shadow") repository (D-051,
//! D-056): the flight recorder snapshots an agent's work tree into a bare
//! repository of its own, through git plumbing, without ever touching the
//! user's repository or running anything the user's or the repository's
//! configuration chose.
//!
//! [`GitCmd`] describes one shadow setup (git dir, optional work tree and
//! index) and runs git with:
//!
//! - an environment rebuilt from scratch: only `PATH` and `TMPDIR` (plus
//!   `DEVELOPER_DIR` on macOS) are inherited, so nothing like `GIT_DIR`,
//!   `GIT_CONFIG_PARAMETERS`, `GIT_CONFIG_COUNT` or `HOME` of the parent can
//!   redirect or reconfigure it; `GIT_DIR`, `GIT_WORK_TREE` and
//!   `GIT_INDEX_FILE` are always explicit;
//! - no global, XDG or system config (`GIT_CONFIG_GLOBAL=/dev/null`,
//!   `GIT_CONFIG_NOSYSTEM=1`) and no system attributes (`GIT_ATTR_NOSYSTEM`);
//! - the crate's [`HARDENING`](crate::HARDENING) settings plus
//!   [`SHADOW_SETTINGS`]: no hooks, no fsmonitor, no untracked cache, no line
//!   ending conversion, no automatic gc, no signing, no reflogs, symlinks and
//!   the executable bit recorded as they are; on macOS also
//!   `core.precomposeunicode=true`, and `core.ignorecase` as probed by the
//!   caller ([`probe_ignorecase`]);
//! - a fixed identity ([`RECORDER_NAME`] / [`RECORDER_EMAIL`]) and dates in
//!   git's internal format, fixed by the caller or "now";
//! - literal pathspecs (by default), a timeout and output caps, with the
//!   whole process group killed on timeout or cut.
//!
//! [`GitCmd::init_bare`] creates the repository (mode 0700 on Unix, no
//! template, so no sample hooks) and writes `info/attributes` turning off
//! every content conversion (`text`, `eol`, `ident`, `filter`,
//! `working-tree-encoding`): snapshots hold the exact bytes of the work
//! tree whatever its own `.gitattributes` say, and a checkout writes them
//! back unchanged.

use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use tokio::process::Command;

use crate::{
    FileStatus, GitError, HARDENING, PatchSet, Result, check_rev, command_words, exec,
    parse_git_version, parse_unified, trim_line,
};

/// Author and committer name of shadow commits.
pub const RECORDER_NAME: &str = "forge-recorder";
/// Author and committer email of shadow commits.
pub const RECORDER_EMAIL: &str = "recorder@forge.invalid";

/// Default timeout of a shadow command (a snapshot of a large tree reads
/// every changed file).
pub const SHADOW_TIMEOUT: Duration = Duration::from_secs(120);

/// `-c` settings of every shadow command, on top of
/// [`HARDENING`](crate::HARDENING).
pub const SHADOW_SETTINGS: &[&str] = &[
    "core.hooksPath=/dev/null",
    "core.fsmonitor=false",
    "core.untrackedCache=false",
    "core.splitIndex=false",
    "core.sparseCheckout=false",
    "core.autocrlf=false",
    "core.safecrlf=false",
    "core.symlinks=true",
    "core.filemode=true",
    "core.quotePath=false",
    "core.attributesFile=/dev/null",
    // Reflogs would keep pruned snapshots alive past GC (D-064).
    "core.logAllRefUpdates=false",
    "gc.auto=0",
    "maintenance.auto=false",
    "commit.gpgsign=false",
    "tag.gpgsign=false",
    "user.useConfigOnly=false",
    "init.defaultBranch=forge",
];

/// Contents of the shadow's `info/attributes` (highest precedence): no
/// content conversion of any kind, in either direction.
pub const SHADOW_ATTRIBUTES: &str = "* -text !eol -ident -filter -working-tree-encoding\n";

/// Environment variables inherited from the parent; everything else is
/// dropped.
#[cfg(target_os = "macos")]
const INHERITED_ENV: &[&str] = &["PATH", "TMPDIR", "DEVELOPER_DIR"];
#[cfg(not(target_os = "macos"))]
const INHERITED_ENV: &[&str] = &["PATH", "TMPDIR"];

/// Raw result of a shadow command whose exit status the caller interprets.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitOutput {
    /// Exit status was success.
    pub success: bool,
    /// Exit code, if any.
    pub code: Option<i32>,
    /// stdout.
    pub stdout: Vec<u8>,
    /// The start of stderr (lossy UTF-8).
    pub stderr: String,
}

/// One changed file between two trees ([`GitCmd::diff_tree_stat`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiffStat {
    /// Status (unmerged and unknown entries are reported as modified).
    pub status: FileStatus,
    /// Repository-relative path (the new one for renames and copies).
    pub path: String,
    /// Previous path, for renames and copies.
    pub old_path: Option<String>,
    /// Similarity of a rename or copy, in percent.
    pub score: Option<u8>,
    /// Old mode as git writes it (`100644`, `100755`, `120000`, …;
    /// `000000` for an added file).
    pub old_mode: String,
    /// New mode (`000000` for a deleted file).
    pub new_mode: String,
    /// Old blob id (all zeros for an added file).
    pub old_oid: String,
    /// New blob id (all zeros for a deleted file).
    pub new_oid: String,
    /// git counts the file as binary (no line counts).
    pub binary: bool,
    /// Added lines.
    pub additions: u32,
    /// Deleted lines.
    pub deletions: u32,
}

/// Changed files between two trees, possibly cut short.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct DiffStatList {
    /// Entries in git's order.
    pub entries: Vec<DiffStat>,
    /// git's output was larger than the byte limit; entries are missing.
    pub truncated: bool,
}

/// A hardened git command line for a shadow repository. Cheap to clone;
/// configure with the builder methods, then call [`run`](Self::run),
/// [`run_capped`](Self::run_capped), [`run_with_stdin`](Self::run_with_stdin)
/// or [`output`](Self::output) with the subcommand and its arguments.
///
/// Without a work tree git runs bare (commands that need one fail). With a
/// work tree, git runs from its root, so relative pathspecs are
/// work-tree-relative; set a private [`index_file`](Self::index_file) too,
/// or the shadow's default index is shared by every work tree.
#[derive(Debug, Clone)]
pub struct GitCmd {
    git_dir: PathBuf,
    work_tree: Option<PathBuf>,
    index_file: Option<PathBuf>,
    excludes_file: Option<PathBuf>,
    ignorecase: Option<bool>,
    date: Option<i64>,
    literal_pathspecs: bool,
    timeout: Duration,
    settings: Vec<String>,
}

impl GitCmd {
    /// Commands on the shadow repository at `git_dir` (absolute).
    pub fn new(git_dir: impl Into<PathBuf>) -> Self {
        GitCmd {
            git_dir: git_dir.into(),
            work_tree: None,
            index_file: None,
            excludes_file: None,
            ignorecase: None,
            date: None,
            literal_pathspecs: true,
            timeout: SHADOW_TIMEOUT,
            settings: Vec::new(),
        }
    }

    /// The work tree to snapshot or restore (absolute; `GIT_WORK_TREE`).
    #[must_use]
    pub fn work_tree(mut self, dir: impl Into<PathBuf>) -> Self {
        self.work_tree = Some(dir.into());
        self
    }

    /// The private index file (absolute; `GIT_INDEX_FILE`).
    #[must_use]
    pub fn index_file(mut self, file: impl Into<PathBuf>) -> Self {
        self.index_file = Some(file.into());
        self
    }

    /// Extra exclude patterns (`core.excludesFile`); none by default. The
    /// work tree's own `.gitignore` files always apply.
    #[must_use]
    pub fn excludes_file(mut self, file: impl Into<PathBuf>) -> Self {
        self.excludes_file = Some(file.into());
        self
    }

    /// `core.ignorecase`, from [`probe_ignorecase`] on the work tree. Left
    /// to git's default when not set.
    #[must_use]
    pub fn ignorecase(mut self, value: bool) -> Self {
        self.ignorecase = Some(value);
        self
    }

    /// Author and committer date, in seconds since the Unix epoch (UTC).
    /// Without it, commits are dated when the command runs.
    #[must_use]
    pub fn date(mut self, unix_secs: i64) -> Self {
        self.date = Some(unix_secs);
        self
    }

    /// Whether pathspecs are literal (`GIT_LITERAL_PATHSPECS`, default
    /// true): a file named `:(glob)*` is just that file.
    #[must_use]
    pub fn literal_pathspecs(mut self, value: bool) -> Self {
        self.literal_pathspecs = value;
        self
    }

    /// Timeout of each command ([`SHADOW_TIMEOUT`] by default); git and
    /// everything it started are killed when it expires.
    #[must_use]
    pub fn timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    /// An extra `-c key=value` setting, applied after the fixed ones (so it
    /// can override them; use with care).
    #[must_use]
    pub fn config(mut self, setting: impl Into<String>) -> Self {
        self.settings.push(setting.into());
        self
    }

    /// The shadow git dir.
    pub fn git_dir(&self) -> &Path {
        &self.git_dir
    }

    /// The work tree, if any.
    pub fn work_tree_path(&self) -> Option<&Path> {
        self.work_tree.as_deref()
    }

    /// The full command for `args`: words for messages and the process.
    fn build(&self, args: &[OsString]) -> (String, Command) {
        let command = command_words(args);
        let mut cmd = Command::new("git");
        cmd.env_clear();
        for name in INHERITED_ENV {
            if let Some(v) = std::env::var_os(name) {
                cmd.env(name, v);
            }
        }
        cmd.arg("--no-pager");
        for setting in HARDENING.iter().chain(SHADOW_SETTINGS) {
            cmd.arg("-c").arg(setting);
        }
        let mut excludes = OsString::from("core.excludesFile=");
        excludes.push(
            self.excludes_file
                .as_deref()
                .unwrap_or_else(|| Path::new("/dev/null")),
        );
        cmd.arg("-c").arg(excludes);
        if let Some(v) = self.ignorecase {
            cmd.arg("-c").arg(format!("core.ignorecase={v}"));
        }
        #[cfg(target_os = "macos")]
        cmd.arg("-c").arg("core.precomposeunicode=true");
        for setting in &self.settings {
            cmd.arg("-c").arg(setting);
        }
        cmd.args(args);

        let date = format!("@{} +0000", self.date.unwrap_or_else(now_secs));
        cmd.env("GIT_DIR", &self.git_dir)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_ATTR_NOSYSTEM", "1")
            .env("GIT_NO_REPLACE_OBJECTS", "1")
            // Nothing should be read from a home directory; point it at the
            // shadow, which only we write.
            .env("HOME", &self.git_dir)
            .env("XDG_CONFIG_HOME", &self.git_dir)
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("GIT_PAGER", "cat")
            .env("PAGER", "cat")
            .env("LC_ALL", "C")
            .env("LANGUAGE", "C")
            .env("GIT_EDITOR", "true")
            .env("GIT_ASKPASS", "")
            .env("SSH_ASKPASS", "")
            .env("GIT_PROTOCOL_FROM_USER", "0")
            .env("GIT_AUTHOR_NAME", RECORDER_NAME)
            .env("GIT_AUTHOR_EMAIL", RECORDER_EMAIL)
            .env("GIT_COMMITTER_NAME", RECORDER_NAME)
            .env("GIT_COMMITTER_EMAIL", RECORDER_EMAIL)
            .env("GIT_AUTHOR_DATE", &date)
            .env("GIT_COMMITTER_DATE", &date);
        if self.literal_pathspecs {
            cmd.env("GIT_LITERAL_PATHSPECS", "1");
        }
        if let Some(index) = &self.index_file {
            cmd.env("GIT_INDEX_FILE", index);
        }
        match &self.work_tree {
            Some(wt) => {
                cmd.env("GIT_WORK_TREE", wt).current_dir(wt);
            }
            None => {
                cmd.current_dir(&self.git_dir);
            }
        }
        (command, cmd)
    }

    async fn exec_args<I, S>(
        &self,
        args: I,
        stdin: Option<Vec<u8>>,
        max_bytes: Option<usize>,
    ) -> Result<crate::Exec>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<OsStr>,
    {
        // A missing directory would otherwise surface as a spawn error
        // (the child's working directory), which reads like "no git".
        if !tokio::fs::metadata(&self.git_dir)
            .await
            .is_ok_and(|m| m.is_dir())
        {
            return Err(GitError::NotARepo(self.git_dir.clone()));
        }
        if let Some(wt) = &self.work_tree
            && !tokio::fs::metadata(wt).await.is_ok_and(|m| m.is_dir())
        {
            return Err(GitError::Unexpected(format!(
                "work tree {} is not a directory",
                wt.display()
            )));
        }
        let args: Vec<OsString> = args.into_iter().map(|a| a.as_ref().to_owned()).collect();
        let (command, cmd) = self.build(&args);
        exec(command, cmd, stdin, self.timeout, max_bytes).await
    }

    /// Runs git with `args`; stdout, or an error on a non-zero exit.
    pub async fn run<I, S>(&self, args: I) -> Result<Vec<u8>>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<OsStr>,
    {
        self.exec_args(args, None, None).await?.into_stdout()
    }

    /// Like [`run`](Self::run), with `input` on stdin (`commit-tree`
    /// messages, `hash-object --stdin`, `update-index --index-info`, …).
    pub async fn run_with_stdin<I, S>(&self, args: I, input: impl Into<Vec<u8>>) -> Result<Vec<u8>>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<OsStr>,
    {
        self.exec_args(args, Some(input.into()), None)
            .await?
            .into_stdout()
    }

    /// Like [`run`](Self::run), reading at most `max_bytes` of stdout. When
    /// git writes more it is killed and the first `max_bytes` are returned
    /// with `true`; a failure exit is then not an error.
    pub async fn run_capped<I, S>(&self, args: I, max_bytes: usize) -> Result<(Vec<u8>, bool)>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<OsStr>,
    {
        self.exec_args(args, None, Some(max_bytes))
            .await?
            .into_capped()
    }

    /// Runs git and returns its output whatever the exit status (spawn
    /// failures and timeouts are still errors), for commands that answer
    /// with their exit code (`diff --quiet`, `rev-parse --verify`).
    pub async fn output<I, S>(&self, args: I) -> Result<GitOutput>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<OsStr>,
    {
        let out = self.exec_args(args, None, None).await?;
        Ok(GitOutput {
            success: out.ok,
            code: out.code,
            stdout: out.stdout,
            stderr: out.stderr,
        })
    }

    /// Creates the bare shadow repository at the git dir if needed (mode
    /// 0700 on Unix, no template: no sample hooks) and (re)writes its
    /// `info/attributes` ([`SHADOW_ATTRIBUTES`]). Idempotent.
    pub async fn init_bare(&self) -> Result<()> {
        let io =
            |p: &Path, e: std::io::Error| GitError::Unexpected(format!("{}: {e}", p.display()));
        let dir = &self.git_dir;
        tokio::fs::create_dir_all(dir)
            .await
            .map_err(|e| io(dir, e))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            tokio::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))
                .await
                .map_err(|e| io(dir, e))?;
        }
        let bare = GitCmd {
            work_tree: None,
            index_file: None,
            ..self.clone()
        };
        bare.run(["init", "--bare", "--quiet", "--template="])
            .await?;
        let info = dir.join("info");
        tokio::fs::create_dir_all(&info)
            .await
            .map_err(|e| io(&info, e))?;
        let attrs = info.join("attributes");
        tokio::fs::write(&attrs, SHADOW_ATTRIBUTES)
            .await
            .map_err(|e| io(&attrs, e))?;
        Ok(())
    }

    /// Full object id `rev` names (`rev-parse --verify`; any object type,
    /// add `^{commit}` / `^{tree}` to require one). `None` when it names
    /// nothing; [`GitError::BadRevision`] for a revision git could take for
    /// an option.
    pub async fn rev_parse(&self, rev: &str) -> Result<Option<String>> {
        check_rev(rev)?;
        let out = self
            .output(["rev-parse", "--verify", "--quiet", rev])
            .await?;
        if out.success {
            return Ok(Some(trim_line(&out.stdout)));
        }
        if out.stderr.trim().is_empty() || !out.stderr.contains("not a git repository") {
            // Exit 1 (unknown) or 128 for malformed revisions (`a..b`).
            return Ok(None);
        }
        Err(GitError::Failed {
            command: "rev-parse".into(),
            code: out.code,
            stderr: out.stderr,
        })
    }

    /// Id of the empty tree in this repository's object format, to diff a
    /// first snapshot against.
    pub async fn empty_tree(&self) -> Result<String> {
        let out = self
            .run_with_stdin(["hash-object", "-t", "tree", "--stdin"], Vec::new())
            .await?;
        Ok(trim_line(&out))
    }

    /// `diff-tree` arguments shared by [`diff_trees`](Self::diff_trees) and
    /// [`diff_tree_stat`](Self::diff_tree_stat).
    fn diff_tree_args(mode: &[&str], a: &str, b: &str, paths: &[String]) -> Result<Vec<OsString>> {
        check_rev(a)?;
        check_rev(b)?;
        let mut args: Vec<OsString> = vec!["--literal-pathspecs".into(), "diff-tree".into()];
        args.extend(
            [
                "-r",
                "--no-ext-diff",
                "--no-textconv",
                "--no-color",
                "-M",
                "--src-prefix=a/",
                "--dst-prefix=b/",
                "--ignore-submodules=dirty",
            ]
            .iter()
            .map(OsString::from),
        );
        args.extend(mode.iter().map(OsString::from));
        args.push(a.into());
        args.push(b.into());
        args.push("--".into());
        args.extend(paths.iter().map(OsString::from));
        Ok(args)
    }

    /// Unified patch (3 lines of context, renames detected) between trees
    /// or commits `a` and `b` of the shadow, parsed per file with the same
    /// parser as work tree diffs. `paths` (repository-relative, literal)
    /// limits the files; empty means all. At most `max_bytes` of patch text
    /// are read; the file cut by the limit is dropped.
    pub async fn diff_trees(
        &self,
        a: &str,
        b: &str,
        paths: &[String],
        max_bytes: usize,
    ) -> Result<PatchSet> {
        let args = Self::diff_tree_args(&["-p", "--unified=3"], a, b, paths)?;
        let (out, truncated) = self.run_capped(args, max_bytes).await?;
        let mut files = parse_unified(&out);
        if truncated {
            files.pop();
        }
        Ok(PatchSet { files, truncated })
    }

    /// Status, modes, blob ids and line counts of the files that differ
    /// between trees or commits `a` and `b` (`diff-tree --raw --numstat`),
    /// without the patch text. Same `paths` rule as
    /// [`diff_trees`](Self::diff_trees); at most `max_bytes` of output are
    /// read.
    pub async fn diff_tree_stat(
        &self,
        a: &str,
        b: &str,
        paths: &[String],
        max_bytes: usize,
    ) -> Result<DiffStatList> {
        let args = Self::diff_tree_args(&["--raw", "--numstat", "-z"], a, b, paths)?;
        let (out, truncated) = self.run_capped(args, max_bytes).await?;
        let mut entries = parse_raw_numstat_z(&out);
        if truncated {
            // The last complete pair may be followed by a cut one; both
            // sections must be complete for an entry to be kept, and the
            // parser already drops entries without counts. Drop the last
            // one too in case its count record was cut.
            entries.pop();
        }
        Ok(DiffStatList { entries, truncated })
    }
}

/// Parses `diff-tree --raw --numstat -z`: every raw record first, then one
/// numstat record per file, in the same order. Entries without a numstat
/// record (cut output) are dropped.
fn parse_raw_numstat_z(out: &[u8]) -> Vec<DiffStat> {
    let mut fields = out.split(|b| *b == 0).peekable();
    let mut entries = Vec::new();
    // Raw section.
    while let Some(meta) = fields.next_if(|f| f.first() == Some(&b':')) {
        let meta = String::from_utf8_lossy(&meta[1..]);
        let parts: Vec<&str> = meta.split(' ').collect();
        let [old_mode, new_mode, old_oid, new_oid, code] = parts[..] else {
            break;
        };
        let letter = code.as_bytes().first().copied().unwrap_or(b'M');
        let score = code.get(1..).and_then(|s| s.parse::<u8>().ok());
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
        let (path, old_path) = if matches!(status, FileStatus::Renamed | FileStatus::Copied) {
            let Some(second) = fields.next() else { break };
            (String::from_utf8_lossy(second).into_owned(), Some(first))
        } else {
            (first, None)
        };
        entries.push(DiffStat {
            status,
            path,
            old_path,
            score: if matches!(status, FileStatus::Renamed | FileStatus::Copied) {
                score
            } else {
                None
            },
            old_mode: old_mode.to_owned(),
            new_mode: new_mode.to_owned(),
            old_oid: old_oid.to_owned(),
            new_oid: new_oid.to_owned(),
            binary: false,
            additions: 0,
            deletions: 0,
        });
    }
    // Numstat section, one record per raw entry.
    let mut counted = 0;
    for entry in entries.iter_mut() {
        let Some(rec) = fields.next() else { break };
        if rec.is_empty() {
            break;
        }
        let rec = String::from_utf8_lossy(rec);
        let mut parts = rec.splitn(3, '\t');
        let (Some(add), Some(del), Some(path)) = (parts.next(), parts.next(), parts.next()) else {
            break;
        };
        if path.is_empty() {
            // Rename or copy: old and new paths follow.
            if fields.next().is_none() || fields.next().is_none() {
                break;
            }
        }
        if add == "-" && del == "-" {
            entry.binary = true;
        } else {
            entry.additions = add.parse().unwrap_or(0);
            entry.deletions = del.parse().unwrap_or(0);
        }
        counted += 1;
    }
    entries.truncate(counted);
    entries
}

fn now_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX))
        .unwrap_or(0)
}

/// Full object id `rev` names in the repository at `git_dir`, with the
/// shadow hardening ([`GitCmd::rev_parse`]).
pub async fn rev_parse(git_dir: &Path, rev: &str) -> Result<Option<String>> {
    GitCmd::new(git_dir).rev_parse(rev).await
}

/// Timeout of the availability probe.
const PROBE_TIMEOUT: Duration = Duration::from_secs(10);

/// Whether a usable `git` is installed: its version, or why not (a message
/// for the user). On macOS, when `git` resolves to the `/usr/bin/git`
/// shim, `xcode-select -p` is checked first: running the shim without the
/// Command Line Tools would pop up their install dialog. Not cached: the
/// answer changes when the user installs git.
pub async fn git_available() -> std::result::Result<(u32, u32, u32), String> {
    let Some(git) = find_in_path("git").await else {
        return Err("git was not found on PATH".into());
    };
    #[cfg(target_os = "macos")]
    check_macos_shim(&git).await?;
    #[cfg(not(target_os = "macos"))]
    let _ = &git;
    let mut cmd = Command::new(&git);
    cmd.env_clear();
    for name in INHERITED_ENV {
        if let Some(v) = std::env::var_os(name) {
            cmd.env(name, v);
        }
    }
    cmd.arg("version")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("LC_ALL", "C");
    let out = exec("version".into(), cmd, None, PROBE_TIMEOUT, Some(4096))
        .await
        .map_err(|e| format!("cannot run {}: {e}", git.display()))?;
    if !out.ok {
        return Err(format!(
            "{} version failed: {}",
            git.display(),
            out.stderr.trim()
        ));
    }
    let text = trim_line(&out.stdout);
    parse_git_version(&text).ok_or_else(|| format!("unexpected `git version` output {text:?}"))
}

/// On macOS `/usr/bin/git` is a shim that asks to install the Command Line
/// Tools when no developer directory is set up; `xcode-select -p` tells
/// without side effects.
#[cfg(target_os = "macos")]
async fn check_macos_shim(git: &Path) -> std::result::Result<(), String> {
    let resolved = tokio::fs::canonicalize(git)
        .await
        .unwrap_or_else(|_| git.to_path_buf());
    if resolved != Path::new("/usr/bin/git") {
        return Ok(());
    }
    let mut cmd = Command::new("/usr/bin/xcode-select");
    cmd.arg("-p");
    match exec("xcode-select".into(), cmd, None, PROBE_TIMEOUT, Some(4096)).await {
        Ok(out) if out.ok && !trim_line(&out.stdout).is_empty() => Ok(()),
        _ => Err(
            "git needs the Xcode Command Line Tools, which are not installed \
                  (run `xcode-select --install`)"
                .into(),
        ),
    }
}

/// First executable `name` on `PATH`.
async fn find_in_path(name: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path) {
        if dir.as_os_str().is_empty() {
            continue;
        }
        let candidate = dir.join(name);
        let Ok(meta) = tokio::fs::metadata(&candidate).await else {
            continue;
        };
        if !meta.is_file() {
            continue;
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            if meta.permissions().mode() & 0o111 == 0 {
                continue;
            }
        }
        return Some(candidate);
    }
    None
}

/// Whether the file system holding `dir` ignores case (APFS and HFS+ by
/// default, case-folding ext4 directories), for
/// [`GitCmd::ignorecase`]. Looks for an existing entry whose case-swapped
/// name resolves to the same file; when `dir` has none, creates and removes
/// a probe file in it.
pub async fn probe_ignorecase(dir: &Path) -> std::io::Result<bool> {
    let dir = dir.to_path_buf();
    tokio::task::spawn_blocking(move || probe_ignorecase_blocking(&dir))
        .await
        .map_err(std::io::Error::other)?
}

fn swap_case(name: &str) -> Option<String> {
    if !name.chars().any(|c| c.is_ascii_alphabetic()) {
        return None;
    }
    Some(
        name.chars()
            .map(|c| {
                if c.is_ascii_lowercase() {
                    c.to_ascii_uppercase()
                } else {
                    c.to_ascii_lowercase()
                }
            })
            .collect(),
    )
}

/// `Some(answer)` when `swapped` tells: same file → case-insensitive,
/// missing or another file → case-sensitive.
fn same_file(original: &Path, swapped: &Path) -> std::io::Result<Option<bool>> {
    let a = std::fs::symlink_metadata(original)?;
    match std::fs::symlink_metadata(swapped) {
        Ok(b) => {
            #[cfg(unix)]
            {
                use std::os::unix::fs::MetadataExt;
                Ok(Some(a.dev() == b.dev() && a.ino() == b.ino()))
            }
            #[cfg(not(unix))]
            {
                let _ = (a, b);
                Ok(None)
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Some(false)),
        Err(e) => Err(e),
    }
}

fn probe_ignorecase_blocking(dir: &Path) -> std::io::Result<bool> {
    for entry in std::fs::read_dir(dir)?.take(64) {
        let entry = entry?;
        let name = entry.file_name();
        let Some(swapped) = name.to_str().and_then(swap_case) else {
            continue;
        };
        if let Some(answer) = same_file(&entry.path(), &dir.join(swapped))? {
            return Ok(answer);
        }
    }
    let probe = dir.join(format!(".forge-case-probe-{}", std::process::id()));
    std::fs::write(&probe, b"")?;
    let upper = dir.join(format!(".FORGE-CASE-PROBE-{}", std::process::id()));
    let answer = same_file(&probe, &upper);
    let removed = std::fs::remove_file(&probe);
    let answer = answer?.unwrap_or(false);
    removed?;
    Ok(answer)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;

    #[test]
    fn parses_raw_numstat() {
        let out = b":100644 100644 aaaa bbbb M\0a\0\
:000000 100644 0000 cccc A\0bin\0\
:100644 100644 dddd dddd R100\0b\0c\0\
:100644 120000 eeee ffff T\0link\0\
1\t2\ta\0-\t-\tbin\0\
0\t0\t\0b\0c\0\
1\t1\tlink\0";
        let e = parse_raw_numstat_z(out);
        assert_eq!(e.len(), 4);
        assert_eq!(e[0].status, FileStatus::Modified);
        assert_eq!((e[0].additions, e[0].deletions), (1, 2));
        assert_eq!(e[1].status, FileStatus::Added);
        assert!(e[1].binary);
        assert_eq!(e[1].old_mode, "000000");
        assert_eq!(e[2].status, FileStatus::Renamed);
        assert_eq!(e[2].path, "c");
        assert_eq!(e[2].old_path.as_deref(), Some("b"));
        assert_eq!(e[2].score, Some(100));
        assert_eq!(e[3].status, FileStatus::TypeChanged);
        assert_eq!(e[3].new_mode, "120000");
        assert_eq!(e[3].old_oid, "eeee");
    }

    #[test]
    fn cut_numstat_drops_uncounted() {
        let out = b":100644 100644 aaaa bbbb M\0a\0:100644 100644 aaaa bbbb M\0b\0\
1\t2\ta\0";
        let e = parse_raw_numstat_z(out);
        assert_eq!(e.len(), 1);
        assert_eq!(e[0].path, "a");
        assert!(parse_raw_numstat_z(b"").is_empty());
        assert!(parse_raw_numstat_z(b":garbage\0").is_empty());
    }

    #[test]
    fn swaps_case() {
        assert_eq!(swap_case("aB1").as_deref(), Some("Ab1"));
        assert_eq!(swap_case("123"), None);
    }

    #[tokio::test]
    async fn probes_case_of_temp_dir() {
        let dir = tempfile::tempdir().unwrap();
        // Empty dir: the probe file path.
        let a = probe_ignorecase(dir.path()).await.unwrap();
        assert!(std::fs::read_dir(dir.path()).unwrap().next().is_none());
        // With an entry: same answer.
        std::fs::write(dir.path().join("File"), "x").unwrap();
        assert_eq!(probe_ignorecase(dir.path()).await.unwrap(), a);
        #[cfg(target_os = "linux")]
        assert!(!a, "tmpfs/ext4 are case-sensitive");
    }

    #[tokio::test]
    async fn git_is_available() {
        let v = git_available().await.unwrap();
        assert!(v.0 >= 2);
    }
}
