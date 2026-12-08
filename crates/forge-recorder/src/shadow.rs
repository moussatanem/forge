//! Shadow git store (D-051, D-056): one private bare repository per project
//! at `<root>/shadow/<hash>.git`, a persistent private index per worktree,
//! and snapshots committed on a per-worktree chain ref.
//!
//! Every git command goes through [`forge_git::GitCmd`] (no user or system
//! config, no hooks, fixed identity), with `GIT_DIR` pointing at the shadow:
//! the user's repository is only ever read as a plain directory, never
//! written.
//!
//! Refs:
//! - `refs/forge/wt/<wt-hash>`: chain of snapshots of one worktree;
//! - `refs/forge/runs/<run>`: latest snapshot commit of a run;
//! - `refs/forge/safety/<run>/<seq>`: state saved just before a rewind.
//!
//! Commits carry `Forge-Step: <run>:<seq>` trailers (several when one
//! snapshot covers several steps) and a `Forge-Kind:` trailer, which blame
//! reads back.

use std::collections::{BTreeSet, HashMap};
use std::fmt::Display;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex as StdMutex};

use forge_git::{FileStatus, GitCmd, GitError};
use forge_protocol::recorder::{RunId, SnapshotInfo, SnapshotState};
use forge_protocol::workspace::{DiffFileStat, DiffFileStatus};
use sha2::{Digest, Sha256};
use tokio::sync::{Mutex, OwnedMutexGuard, RwLock, RwLockReadGuard, RwLockWriteGuard};

/// Directory under the recorder root holding the shadow repositories.
pub const SHADOW_DIR: &str = "shadow";

/// Patterns always left out of snapshots.
const BUILTIN_EXCLUDES: &[&str] = &[".DS_Store", ".git"];

/// Most bytes of `diff-tree --raw --numstat` output read for stats.
const STAT_MAX_BYTES: usize = 8 * 1024 * 1024;

/// Most paths left out by pathspec before a snapshot is skipped instead.
const MAX_EXCLUDED_PATHS: usize = 10_000;

/// Errors of the shadow store.
#[derive(Debug, thiserror::Error)]
pub enum ShadowError {
    /// A git command failed.
    #[error(transparent)]
    Git(#[from] GitError),
    /// A file system operation failed.
    #[error("{context}: {source}")]
    Io {
        /// What was being done.
        context: String,
        /// The error.
        #[source]
        source: std::io::Error,
    },
    /// The snapshot needed does not exist (pruned, never taken) or the work
    /// tree cannot be snapshotted (over a limit).
    #[error("snapshot unavailable: {0}")]
    SnapshotUnavailable(String),
    /// The work tree changed between the rewind preview and the rewind.
    #[error("the work tree changed since the preview (expected {expected}, found {found})")]
    RewindConflict {
        /// Token from the preview.
        expected: String,
        /// Current tree id.
        found: String,
    },
    /// A caller-supplied value is not acceptable.
    #[error("invalid argument: {0}")]
    Invalid(String),
}

/// Result alias of the shadow store.
pub type ShadowResult<T> = std::result::Result<T, ShadowError>;

pub(crate) fn io_err(context: impl Display, source: std::io::Error) -> ShadowError {
    ShadowError::Io {
        context: context.to_string(),
        source,
    }
}

/// Size limits of a snapshot (D-064).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SnapshotLimits {
    /// Files larger than this are left out (reported in `skippedPaths`).
    pub max_file_bytes: u64,
    /// A work tree with more files than this is not snapshotted.
    pub max_snapshot_files: u64,
    /// A snapshot that would add more bytes of new or changed files than
    /// this is not taken.
    pub max_snapshot_new_bytes: u64,
}

impl Default for SnapshotLimits {
    fn default() -> Self {
        SnapshotLimits {
            max_file_bytes: 8 * 1024 * 1024,
            max_snapshot_files: 100_000,
            max_snapshot_new_bytes: 256 * 1024 * 1024,
        }
    }
}

/// A step a snapshot commit belongs to.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct StepTag {
    /// Run.
    pub run: RunId,
    /// Step.
    pub seq: u32,
}

impl StepTag {
    /// A tag for `seq` of `run`.
    pub fn new(run: &RunId, seq: u32) -> Self {
        StepTag {
            run: run.clone(),
            seq,
        }
    }

    /// Parses the value of a `Forge-Step:` trailer (`<run>:<seq>`).
    pub fn parse(value: &str) -> Option<Self> {
        let (run, seq) = value.trim().rsplit_once(':')?;
        if !valid_run_id(run) {
            return None;
        }
        Some(StepTag {
            run: RunId(run.to_owned()),
            seq: seq.parse().ok()?,
        })
    }
}

/// What a shadow commit records.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CommitKind {
    /// Files written during the tagged steps.
    #[default]
    Step,
    /// State when a run started (lines it holds are "base" for blame).
    Baseline,
    /// State saved just before a rewind (not attributed to any step).
    Safety,
    /// The state a rewind restored.
    Rewind,
}

impl CommitKind {
    /// Trailer value.
    pub fn as_str(self) -> &'static str {
        match self {
            CommitKind::Step => "step",
            CommitKind::Baseline => "baseline",
            CommitKind::Safety => "safety",
            CommitKind::Rewind => "rewind",
        }
    }

    /// Parses a trailer value.
    pub fn parse(value: &str) -> Option<Self> {
        Some(match value.trim() {
            "step" => CommitKind::Step,
            "baseline" => CommitKind::Baseline,
            "safety" => CommitKind::Safety,
            "rewind" => CommitKind::Rewind,
            _ => return None,
        })
    }
}

/// Commit message of a shadow commit.
pub(crate) fn commit_message(kind: CommitKind, tags: &[StepTag]) -> String {
    let mut msg = format!("forge {} snapshot\n\n", kind.as_str());
    for t in tags {
        msg.push_str(&format!("Forge-Step: {}:{}\n", t.run, t.seq));
    }
    msg.push_str(&format!("Forge-Kind: {}\n", kind.as_str()));
    msg
}

/// Trailers of a shadow commit message.
pub(crate) fn parse_trailers(message: &str) -> (Vec<StepTag>, Option<CommitKind>) {
    let mut tags = Vec::new();
    let mut kind = None;
    for line in message.lines() {
        if let Some(v) = line.strip_prefix("Forge-Step:") {
            if let Some(t) = StepTag::parse(v) {
                tags.push(t);
            }
        } else if let Some(v) = line.strip_prefix("Forge-Kind:") {
            kind = CommitKind::parse(v);
        }
    }
    (tags, kind)
}

/// Run ids become ref name components: only `[A-Za-z0-9_-]`, ≤ 64 chars.
pub fn valid_run_id(run: &str) -> bool {
    !run.is_empty()
        && run.len() <= 64
        && !run.starts_with('-')
        && run
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

fn check_run(run: &RunId) -> ShadowResult<()> {
    if valid_run_id(&run.0) {
        Ok(())
    } else {
        Err(ShadowError::Invalid(format!("run id {:?}", run.0)))
    }
}

/// `refs/forge/runs/<run>`.
pub fn run_ref(run: &RunId) -> ShadowResult<String> {
    check_run(run)?;
    Ok(format!("refs/forge/runs/{run}"))
}

/// `refs/forge/safety/<run>/<seq>`.
pub fn safety_ref(run: &RunId, seq: u32) -> ShadowResult<String> {
    check_run(run)?;
    Ok(format!("refs/forge/safety/{run}/{seq}"))
}

/// Short stable hash of a path (hex, 32 chars).
pub fn path_hash(path: &Path) -> String {
    #[cfg(unix)]
    let bytes = {
        use std::os::unix::ffi::OsStrExt;
        path.as_os_str().as_bytes().to_vec()
    };
    #[cfg(not(unix))]
    let bytes = path.to_string_lossy().as_bytes().to_vec();
    let digest = Sha256::digest(&bytes);
    hex(&digest[..16])
}

pub(crate) fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write;
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        let _ = write!(s, "{b:02x}");
    }
    s
}

pub(crate) fn trim_out(out: &[u8]) -> String {
    String::from_utf8_lossy(out).trim().to_owned()
}

/// Canonical directory identifying the project of `dir`: the main worktree
/// of its repository, or `dir` itself outside a repository.
pub async fn project_key(dir: &Path) -> ShadowResult<PathBuf> {
    if let Ok(main) = forge_git::main_worktree(dir).await {
        return Ok(main);
    }
    tokio::fs::canonicalize(dir)
        .await
        .map_err(|e| io_err(dir.display(), e))
}

async fn create_private_dir(dir: &Path) -> ShadowResult<()> {
    tokio::fs::create_dir_all(dir)
        .await
        .map_err(|e| io_err(dir.display(), e))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        tokio::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))
            .await
            .map_err(|e| io_err(dir.display(), e))?;
    }
    Ok(())
}

/// All shadow repositories of a recorder root, opened at most once each so
/// their locks are shared.
#[derive(Debug)]
pub struct ShadowStore {
    root: PathBuf,
    shadows: StdMutex<HashMap<PathBuf, Arc<Shadow>>>,
}

impl ShadowStore {
    /// Store under `recorder_root` (shadows in `<recorder_root>/shadow`).
    pub fn new(recorder_root: impl Into<PathBuf>) -> Self {
        ShadowStore {
            root: recorder_root.into(),
            shadows: StdMutex::new(HashMap::new()),
        }
    }

    /// The recorder root.
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Directory of the shadow repositories.
    pub fn shadow_dir(&self) -> PathBuf {
        self.root.join(SHADOW_DIR)
    }

    /// Shadow git dir of the project `dir` belongs to.
    pub async fn git_dir_for(&self, dir: &Path) -> ShadowResult<PathBuf> {
        let key = project_key(dir).await?;
        Ok(self.shadow_dir().join(format!("{}.git", path_hash(&key))))
    }

    /// Opens (creating if needed) the shadow of the project `dir` belongs to.
    pub async fn open_for(&self, dir: &Path) -> ShadowResult<Arc<Shadow>> {
        let git_dir = self.git_dir_for(dir).await?;
        self.open_git_dir(&git_dir).await
    }

    /// Opens (creating if needed) the shadow at `git_dir`.
    pub async fn open_git_dir(&self, git_dir: &Path) -> ShadowResult<Arc<Shadow>> {
        if let Some(s) = self.cached(git_dir) {
            return Ok(s);
        }
        create_private_dir(&self.root).await?;
        create_private_dir(&self.shadow_dir()).await?;
        GitCmd::new(git_dir).init_bare().await?;
        for sub in ["forge/index", "forge/excludes"] {
            create_private_dir(&git_dir.join(sub)).await?;
        }
        let mut map = self.shadows.lock().unwrap_or_else(|e| e.into_inner());
        Ok(map
            .entry(git_dir.to_path_buf())
            .or_insert_with(|| Arc::new(Shadow::new(git_dir.to_path_buf())))
            .clone())
    }

    fn cached(&self, git_dir: &Path) -> Option<Arc<Shadow>> {
        let map = self.shadows.lock().unwrap_or_else(|e| e.into_inner());
        map.get(git_dir).cloned()
    }

    /// Every existing shadow repository.
    pub async fn list(&self) -> ShadowResult<Vec<Arc<Shadow>>> {
        let dir = self.shadow_dir();
        let mut out = Vec::new();
        let mut rd = match tokio::fs::read_dir(&dir).await {
            Ok(rd) => rd,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(out),
            Err(e) => return Err(io_err(dir.display(), e)),
        };
        while let Some(entry) = rd
            .next_entry()
            .await
            .map_err(|e| io_err(dir.display(), e))?
        {
            let path = entry.path();
            if path.extension().is_some_and(|e| e == "git") && path.is_dir() {
                out.push(self.open_git_dir(&path).await?);
            }
        }
        Ok(out)
    }
}

/// One project's shadow repository.
#[derive(Debug)]
pub struct Shadow {
    git_dir: PathBuf,
    /// Snapshots and restores take it shared; GC takes it exclusively (so
    /// `gc --prune=now` never races a half-written snapshot).
    gate: RwLock<()>,
    wt_locks: StdMutex<HashMap<String, Arc<Mutex<()>>>>,
}

/// Result of staging a work tree into its private index.
#[derive(Debug)]
pub(crate) enum Staged {
    /// Tree written.
    Tree {
        tree: String,
        skipped_paths: Vec<String>,
        nested: Vec<String>,
    },
    /// Over a limit; the index was not touched.
    Skipped { reason: String },
}

/// Outcome of [`Shadow::snapshot`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SnapshotOutcome {
    /// The snapshot, as recorded in a step (`taken`, `unchanged` or
    /// `skipped`). For `unchanged`, `commit`/`tree` name the chain head.
    pub info: SnapshotInfo,
    /// Nested repositories (and submodules) left out, relative paths.
    pub nested_repos: Vec<String>,
    /// Paths the snapshot changed relative to its parent (`taken` only).
    pub changed: Vec<String>,
}

/// What to snapshot and how to label it.
#[derive(Debug, Clone, Default)]
pub struct SnapshotSpec {
    /// Steps covered (several: merged attribution).
    pub tags: Vec<StepTag>,
    /// Commit kind.
    pub kind: CommitKind,
    /// Commit time, milliseconds since the Unix epoch (now when absent).
    pub at_ms: Option<f64>,
    /// Extra gitignore-style patterns to leave out (e.g. the fork primer
    /// file `/forge-fork-context.md`).
    pub extra_excludes: Vec<String>,
    /// Parent to use instead of the chain head (a fork baseline is
    /// parented on its source snapshot). A commit is then always made.
    pub parent: Option<String>,
}

/// A worktree (or plain directory) recorded into a shadow.
#[derive(Debug, Clone)]
pub struct WorktreeShadow {
    /// Canonical directory.
    pub dir: PathBuf,
    /// Hash of `dir`.
    pub hash: String,
    /// `refs/forge/wt/<hash>`.
    pub chain_ref: String,
    index: PathBuf,
    excludes: PathBuf,
    ignorecase: bool,
    user_exclude: Option<PathBuf>,
}

impl WorktreeShadow {
    /// The private index file.
    pub fn index_path(&self) -> &Path {
        &self.index
    }
}

/// Chain ref of the worktree with hash `hash`.
pub fn chain_ref(hash: &str) -> String {
    format!("refs/forge/wt/{hash}")
}

/// `info/exclude` of the repository `dir` is in, found by reading `.git`
/// files only (no git command touches the user's repository).
async fn user_info_exclude(dir: &Path) -> Option<PathBuf> {
    for anc in dir.ancestors() {
        let dotgit = anc.join(".git");
        let Ok(meta) = tokio::fs::symlink_metadata(&dotgit).await else {
            continue;
        };
        if meta.is_dir() {
            return Some(dotgit.join("info").join("exclude"));
        }
        let text = tokio::fs::read_to_string(&dotgit).await.ok()?;
        let gitdir = text.lines().find_map(|l| l.strip_prefix("gitdir:"))?.trim();
        let gitdir = anc.join(gitdir);
        let common = match tokio::fs::read_to_string(gitdir.join("commondir")).await {
            Ok(c) => gitdir.join(c.trim()),
            Err(_) => gitdir,
        };
        return Some(common.join("info").join("exclude"));
    }
    None
}

fn map_status(s: FileStatus) -> DiffFileStatus {
    match s {
        FileStatus::Added => DiffFileStatus::Added,
        FileStatus::Modified => DiffFileStatus::Modified,
        FileStatus::Deleted => DiffFileStatus::Deleted,
        FileStatus::Renamed => DiffFileStatus::Renamed,
        FileStatus::Copied => DiffFileStatus::Copied,
        FileStatus::TypeChanged => DiffFileStatus::TypeChanged,
        FileStatus::Untracked => DiffFileStatus::Untracked,
    }
}

fn secs(at_ms: f64) -> i64 {
    if at_ms.is_finite() && at_ms > 0.0 {
        (at_ms / 1000.0) as i64
    } else {
        0
    }
}

/// Whether `rel` is a plain relative path inside the work tree.
pub(crate) fn check_rel_path(rel: &str) -> ShadowResult<()> {
    let p = Path::new(rel);
    let ok = !rel.is_empty()
        && !rel.contains('\0')
        && p.components()
            .all(|c| matches!(c, std::path::Component::Normal(_)));
    if ok {
        Ok(())
    } else {
        Err(ShadowError::Invalid(format!("path {rel:?}")))
    }
}

impl Shadow {
    fn new(git_dir: PathBuf) -> Self {
        Shadow {
            git_dir,
            gate: RwLock::new(()),
            wt_locks: StdMutex::new(HashMap::new()),
        }
    }

    /// The shadow git dir.
    pub fn git_dir(&self) -> &Path {
        &self.git_dir
    }

    /// A bare command on the shadow.
    pub fn cmd(&self) -> GitCmd {
        GitCmd::new(&self.git_dir)
    }

    /// Command on the shadow with `wt` as work tree and its private index.
    pub(crate) fn wt_cmd(&self, wt: &WorktreeShadow) -> GitCmd {
        GitCmd::new(&self.git_dir)
            .work_tree(&wt.dir)
            .index_file(&wt.index)
            .excludes_file(&wt.excludes)
            .ignorecase(wt.ignorecase)
    }

    pub(crate) async fn gate_shared(&self) -> RwLockReadGuard<'_, ()> {
        self.gate.read().await
    }

    pub(crate) async fn gate_exclusive(&self) -> RwLockWriteGuard<'_, ()> {
        self.gate.write().await
    }

    pub(crate) async fn lock_wt(&self, wt: &WorktreeShadow) -> OwnedMutexGuard<()> {
        let lock = {
            let mut map = self.wt_locks.lock().unwrap_or_else(|e| e.into_inner());
            map.entry(wt.hash.clone()).or_default().clone()
        };
        lock.lock_owned().await
    }

    /// The worktree (or plain directory) `dir`, recorded into this shadow.
    pub async fn worktree(&self, dir: &Path) -> ShadowResult<WorktreeShadow> {
        let dir = tokio::fs::canonicalize(dir)
            .await
            .map_err(|e| io_err(dir.display(), e))?;
        let hash = path_hash(&dir);
        #[cfg(target_os = "macos")]
        let ignorecase = forge_git::probe_ignorecase(&dir).await.unwrap_or(true);
        #[cfg(not(target_os = "macos"))]
        let ignorecase = false;
        let user_exclude = user_info_exclude(&dir).await;
        Ok(WorktreeShadow {
            chain_ref: chain_ref(&hash),
            index: self.git_dir.join("forge/index").join(&hash),
            excludes: self.git_dir.join("forge/excludes").join(&hash),
            hash,
            dir,
            ignorecase,
            user_exclude,
        })
    }

    /// Full id of the commit `rev` names, if any.
    pub async fn commit_id(&self, rev: &str) -> ShadowResult<Option<String>> {
        Ok(self.cmd().rev_parse(&format!("{rev}^{{commit}}")).await?)
    }

    /// Tree of `commit`.
    pub async fn tree_of(&self, commit: &str) -> ShadowResult<String> {
        self.cmd()
            .rev_parse(&format!("{commit}^{{tree}}"))
            .await?
            .ok_or_else(|| ShadowError::SnapshotUnavailable(format!("no commit {commit}")))
    }

    /// Head of the worktree's chain.
    pub async fn chain_head(&self, wt: &WorktreeShadow) -> ShadowResult<Option<String>> {
        self.commit_id(&wt.chain_ref).await
    }

    /// Files differing between trees or commits `a` and `b`.
    pub async fn diff_stat(&self, a: &str, b: &str) -> ShadowResult<Vec<DiffFileStat>> {
        let list = self.cmd().diff_tree_stat(a, b, &[], STAT_MAX_BYTES).await?;
        Ok(list
            .entries
            .into_iter()
            .map(|e| DiffFileStat {
                path: e.path,
                old_path: e.old_path,
                status: map_status(e.status),
                binary: e.binary,
                additions: e.additions,
                deletions: e.deletions,
            })
            .collect())
    }

    /// Sets `refname` to `new`; when `old` is given the update only happens
    /// if the ref still has that value (`Some("")`: must not exist).
    pub(crate) async fn update_ref(
        &self,
        refname: &str,
        new: &str,
        old: Option<&str>,
    ) -> ShadowResult<()> {
        let mut args = vec!["update-ref", "--no-deref", refname, new];
        if let Some(old) = old {
            args.push(old);
        }
        self.cmd().run(args).await?;
        Ok(())
    }

    /// Writes a commit of `tree`.
    pub(crate) async fn commit(
        &self,
        tree: &str,
        parents: &[&str],
        kind: CommitKind,
        tags: &[StepTag],
        at_ms: Option<f64>,
    ) -> ShadowResult<String> {
        let mut args: Vec<String> = vec!["commit-tree".into(), tree.into()];
        for p in parents {
            args.push("-p".into());
            args.push((*p).to_owned());
        }
        let mut cmd = self.cmd();
        if let Some(at) = at_ms {
            cmd = cmd.date(secs(at));
        }
        let out = cmd
            .run_with_stdin(args, commit_message(kind, tags).into_bytes())
            .await?;
        Ok(trim_out(&out))
    }

    /// Points the run head refs of `tags` at `commit`.
    pub(crate) async fn update_run_refs(&self, tags: &[StepTag], commit: &str) -> ShadowResult<()> {
        let runs: BTreeSet<&RunId> = tags.iter().map(|t| &t.run).collect();
        for run in runs {
            self.update_ref(&run_ref(run)?, commit, None).await?;
        }
        Ok(())
    }

    async fn write_excludes(&self, wt: &WorktreeShadow, extra: &[String]) -> ShadowResult<()> {
        let mut text = String::new();
        for p in BUILTIN_EXCLUDES {
            text.push_str(p);
            text.push('\n');
        }
        if let Some(user) = &wt.user_exclude
            && let Ok(user) = tokio::fs::read_to_string(user).await
        {
            text.push_str(&user);
            if !user.ends_with('\n') {
                text.push('\n');
            }
        }
        for p in extra {
            if !p.contains('\n') {
                text.push_str(p);
                text.push('\n');
            }
        }
        tokio::fs::write(&wt.excludes, text)
            .await
            .map_err(|e| io_err(wt.excludes.display(), e))
    }

    /// Stages the work tree into its private index and writes the tree.
    /// Caller holds the worktree lock and the shared gate.
    pub(crate) async fn stage(
        &self,
        wt: &WorktreeShadow,
        extra_excludes: &[String],
        limits: &SnapshotLimits,
    ) -> ShadowResult<Staged> {
        match self.stage_once(wt, extra_excludes, limits).await {
            Err(ShadowError::Git(e)) => {
                // A GC may have pruned blobs the index still names (staged
                // by a preview, never committed): start from a fresh index.
                tracing::debug!(error = %e, "shadow staging failed; retrying with a fresh index");
                let _ = tokio::fs::remove_file(&wt.index).await;
                self.stage_once(wt, extra_excludes, limits).await
            }
            other => other,
        }
    }

    async fn stage_once(
        &self,
        wt: &WorktreeShadow,
        extra_excludes: &[String],
        limits: &SnapshotLimits,
    ) -> ShadowResult<Staged> {
        self.write_excludes(wt, extra_excludes).await?;
        let cmd = self.wt_cmd(wt);
        let listing = cmd
            .run([
                "ls-files",
                "-z",
                "-t",
                "--cached",
                "--others",
                "--modified",
                "--exclude-standard",
            ])
            .await?;
        let mut cached: u64 = 0;
        let mut nested = Vec::new();
        let mut candidates = BTreeSet::new();
        let mut others: BTreeSet<String> = BTreeSet::new();
        for rec in listing.split(|b| *b == 0) {
            if rec.len() < 3 || rec[1] != b' ' {
                continue;
            }
            let path = String::from_utf8_lossy(&rec[2..]).into_owned();
            match rec[0] {
                b'H' | b'S' | b'M' => cached += 1,
                b'?' => {
                    if let Some(dir) = path.strip_suffix('/') {
                        nested.push(dir.to_owned());
                    } else {
                        others.insert(path.clone());
                        candidates.insert(path);
                    }
                }
                b'C' => {
                    candidates.insert(path);
                }
                _ => {}
            }
        }

        let root = wt.dir.clone();
        let max_file = limits.max_file_bytes;
        let (oversize, new_bytes) = tokio::task::spawn_blocking(move || {
            let mut oversize = Vec::new();
            let mut bytes: u64 = 0;
            for p in candidates {
                let Ok(meta) = std::fs::symlink_metadata(root.join(&p)) else {
                    continue;
                };
                if meta.is_file() && meta.len() > max_file {
                    oversize.push(p);
                } else {
                    bytes = bytes.saturating_add(meta.len());
                }
            }
            (oversize, bytes)
        })
        .await
        .map_err(|e| io_err("size scan", std::io::Error::other(e)))?;

        let new_untracked_oversize = oversize.iter().filter(|p| others.contains(*p)).count();
        let files = cached + (others.len() - new_untracked_oversize) as u64;
        if files > limits.max_snapshot_files {
            return Ok(Staged::Skipped {
                reason: format!(
                    "{files} files, over the limit of {}",
                    limits.max_snapshot_files
                ),
            });
        }
        if new_bytes > limits.max_snapshot_new_bytes {
            return Ok(Staged::Skipped {
                reason: format!(
                    "{new_bytes} bytes of new or changed files, over the limit of {}",
                    limits.max_snapshot_new_bytes
                ),
            });
        }
        if oversize.len() + nested.len() > MAX_EXCLUDED_PATHS {
            return Ok(Staged::Skipped {
                reason: format!(
                    "{} files over {max_file} bytes or nested repositories",
                    oversize.len() + nested.len()
                ),
            });
        }

        let mut spec = b".\0".to_vec();
        for p in oversize.iter().chain(nested.iter()) {
            spec.extend_from_slice(b":(exclude,literal)");
            spec.extend_from_slice(p.as_bytes());
            spec.push(0);
        }
        cmd.clone()
            .literal_pathspecs(false)
            .run_with_stdin(
                [
                    "add",
                    "-A",
                    "--ignore-errors",
                    "--pathspec-from-file=-",
                    "--pathspec-file-nul",
                ],
                spec,
            )
            .await?;
        let tree = trim_out(&cmd.run(["write-tree"]).await?);
        let mut skipped_paths = oversize;
        skipped_paths.sort();
        nested.sort();
        Ok(Staged::Tree {
            tree,
            skipped_paths,
            nested,
        })
    }

    /// Snapshots the work tree of `wt`: no commit when its tree equals the
    /// chain head's (`unchanged`), else a commit on the chain.
    pub async fn snapshot(
        &self,
        wt: &WorktreeShadow,
        req: &SnapshotSpec,
        limits: &SnapshotLimits,
    ) -> ShadowResult<SnapshotOutcome> {
        for t in &req.tags {
            check_run(&t.run)?;
        }
        let _gate = self.gate_shared().await;
        let _lock = self.lock_wt(wt).await;
        self.snapshot_locked(wt, req, limits).await
    }

    /// [`snapshot`](Self::snapshot) with the locks held.
    pub(crate) async fn snapshot_locked(
        &self,
        wt: &WorktreeShadow,
        req: &SnapshotSpec,
        limits: &SnapshotLimits,
    ) -> ShadowResult<SnapshotOutcome> {
        let (tree, skipped_paths, nested) =
            match self.stage(wt, &req.extra_excludes, limits).await? {
                Staged::Skipped { reason } => {
                    return Ok(SnapshotOutcome {
                        info: SnapshotInfo {
                            state: SnapshotState::Skipped,
                            commit: None,
                            tree: None,
                            files: 0,
                            insertions: 0,
                            deletions: 0,
                            skipped_paths: None,
                            reason: Some(reason),
                        },
                        nested_repos: Vec::new(),
                        changed: Vec::new(),
                    });
                }
                Staged::Tree {
                    tree,
                    skipped_paths,
                    nested,
                } => (tree, skipped_paths, nested),
            };
        let mut reported: Vec<String> = skipped_paths.clone();
        reported.extend(nested.iter().map(|n| format!("{n}/")));
        let reason = match (skipped_paths.is_empty(), nested.is_empty()) {
            (true, true) => None,
            (false, true) => Some(format!(
                "files over {} bytes left out",
                limits.max_file_bytes
            )),
            (true, false) => Some("nested repositories left out".to_owned()),
            (false, false) => Some(format!(
                "files over {} bytes and nested repositories left out",
                limits.max_file_bytes
            )),
        };

        let head = self.chain_head(wt).await?;
        if let Some(head) = head.as_ref().filter(|_| req.parent.is_none()) {
            let head_tree = self.tree_of(head).await?;
            if head_tree == tree {
                self.update_run_refs(&req.tags, head).await?;
                return Ok(SnapshotOutcome {
                    info: SnapshotInfo {
                        state: SnapshotState::Unchanged,
                        commit: Some(head.clone()),
                        tree: Some(tree),
                        files: 0,
                        insertions: 0,
                        deletions: 0,
                        skipped_paths: (!reported.is_empty()).then_some(reported),
                        reason,
                    },
                    nested_repos: nested,
                    changed: Vec::new(),
                });
            }
        }
        let parent = match &req.parent {
            Some(p) => Some(self.commit_id(p).await?.ok_or_else(|| {
                ShadowError::SnapshotUnavailable(format!("no parent commit {p}"))
            })?),
            None => head.clone(),
        };
        let parents: Vec<&str> = parent.iter().map(String::as_str).collect();
        let commit = self
            .commit(&tree, &parents, req.kind, &req.tags, req.at_ms)
            .await?;
        self.update_ref(&wt.chain_ref, &commit, Some(head.as_deref().unwrap_or("")))
            .await?;
        self.update_run_refs(&req.tags, &commit).await?;
        let base = match &parent {
            Some(p) => self.tree_of(p).await?,
            None => self.cmd().empty_tree().await?,
        };
        let stat = self.diff_stat(&base, &tree).await?;
        Ok(SnapshotOutcome {
            info: SnapshotInfo {
                state: SnapshotState::Taken,
                commit: Some(commit),
                tree: Some(tree),
                files: u32::try_from(stat.len()).unwrap_or(u32::MAX),
                insertions: stat.iter().fold(0u32, |a, s| a.saturating_add(s.additions)),
                deletions: stat.iter().fold(0u32, |a, s| a.saturating_add(s.deletions)),
                skipped_paths: (!reported.is_empty()).then_some(reported),
                reason,
            },
            nested_repos: nested,
            changed: stat.into_iter().map(|s| s.path).collect(),
        })
    }

    /// Two-tree `read-tree -m -u from to` in the work tree of `wt`: files
    /// that differ between the trees are updated, files only in `from` are
    /// removed, everything else (ignored files included) is left alone. The
    /// index must match `from`.
    pub(crate) async fn switch_tree(
        &self,
        wt: &WorktreeShadow,
        from: &str,
        to: &str,
    ) -> ShadowResult<()> {
        self.wt_cmd(wt)
            .run(["read-tree", "-m", "-u", from, to])
            .await?;
        Ok(())
    }
}
