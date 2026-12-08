//! Workspace service (`workspace.*`, D-045, D-046, D-048, D-054): projects
//! (git repositories the user added), their worktrees, and a read-only diff
//! of a worktree against its base.
//!
//! Projects are persisted in `<data>/workspace/projects.json` (versioned,
//! written atomically, file 0600 in a 0700 directory; a corrupt file is set
//! aside as `.bad`). A project is keyed by its canonical main worktree path;
//! removing it only forgets it. The file also records the worktrees Forge
//! created (base ref, branch it created), which are the only ones the app may
//! remove.
//!
//! Worktree creation is validated synchronously, then `git worktree add`
//! runs in a background task (serialised per repository); `worktreeAdded`
//! (state `creating`) is followed by `worktreeUpdated` (`ready` or
//! `failed`). Failed entries stay in memory until dismissed with
//! `workspace.worktrees.remove`.
//!
//! Worktrees live under `<data>/worktrees/<repo-hash>/<slug>-<short>`, the
//! same root as agent worktrees (D-041); the helpers that name them are
//! shared with the agent manager.

use std::collections::{BTreeMap, HashMap};
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use forge_git::{FilePatch, FileStatus, GitError, LineKind};
use forge_protocol::agent::{AgentStatus, GitErrorData};
use forge_protocol::event::Event;
use forge_protocol::rpc::{ErrorCode, RpcError};
use forge_protocol::session::SessionState;
use forge_protocol::workspace::{
    DiffFile, DiffFileStatus, DiffHunk, DiffLine, DiffLineKind, Project, ProjectAddParams,
    ProjectRemoveParams, RepoDetection, WorkspaceDetectParams, WorkspaceDiffParams,
    WorktreeCreateParams, WorktreeDiff, WorktreeEntry, WorktreeListParams, WorktreeRemoveParams,
    WorktreeState,
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio::sync::{Semaphore, broadcast};
use tokio::task::JoinSet;

use crate::agent_mgr::AgentManager;
use crate::limits::{
    DIFF_FILE_MAX_BYTES, DIFF_FILE_MAX_LINES, DIFF_LIST_READ_BYTES, DIFF_MAX_FILES,
    DIFF_MAX_HUNKS_JSON, DIFF_MAX_META_JSON, DIFF_MAX_PATHS, DIFF_PATCH_READ_BYTES,
    DIFF_UNTRACKED_READ_BYTES,
};
use crate::session_mgr::{SessionManager, lock, now_ms};

/// File name of the project store (in `<data>/workspace`).
pub(crate) const STORE_NAME: &str = "projects.json";
/// Version of the store format.
const STORE_VERSION: u32 = 1;
/// Most projects.
pub(crate) const MAX_PROJECTS: usize = 256;
/// Most worktree records across all projects.
pub(crate) const MAX_WORKTREE_RECORDS: usize = 4096;
/// Most worktree creations in flight per project.
const MAX_CREATES_PER_PROJECT: usize = 4;
/// Most `git status` runs at once for `worktrees.list {status}`.
const STATUS_CONCURRENCY: usize = 4;
/// Time one worktree's status may take before it is left out.
const STATUS_TIMEOUT: Duration = Duration::from_secs(10);
/// Longest worktree display name, in bytes.
const MAX_NAME_BYTES: usize = 256;
/// Longest path accepted in `workspace.diff {paths}`, in bytes.
const MAX_DIFF_PATH_BYTES: usize = 4096;
/// Length of the short sha in `WorktreeEntry::head`.
const SHORT_SHA: usize = 7;
/// Longest branch / directory slug taken from a name.
pub(crate) const MAX_SLUG: usize = 24;

// ---------------------------------------------------------------------------
// Helpers shared with the agent manager (worktree naming, checks, errors).

fn err(code: ErrorCode, msg: impl Into<String>) -> RpcError {
    RpcError::new(code, msg)
}

/// A `GitError` (-32013) carrying git's stderr.
pub(crate) fn git_err(context: &str, e: &GitError) -> RpcError {
    let data = GitErrorData {
        stderr: e.stderr().map(|s| s.trim().to_owned()),
        dirty: None,
    };
    err(ErrorCode::GitError, format!("{context}: {e}"))
        .with_data(serde_json::to_value(data).unwrap_or_default())
}

/// Like [`git_err`], but bad revisions and branch names are the caller's
/// fault (`InvalidParams`) and "not a repository" has its own code.
fn map_git(context: &str, e: &GitError) -> RpcError {
    match e {
        GitError::BadRevision(_) | GitError::InvalidBranch(_) => {
            err(ErrorCode::InvalidParams, format!("{context}: {e}"))
        }
        GitError::NotARepo(_) => err(ErrorCode::NotARepository, e.to_string()),
        _ => git_err(context, e),
    }
}

/// Stable short hash of a path (FNV-1a 64), for directory names.
pub(crate) fn path_hash(p: &Path) -> String {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in p.as_os_str().as_encoded_bytes() {
        h ^= u64::from(*b);
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    format!("{h:016x}")
}

/// Lower-case ASCII slug for branch and directory names: `[a-z0-9-]`, at
/// most [`MAX_SLUG`] characters, no leading, trailing or doubled dashes;
/// `fallback` when nothing is left.
pub(crate) fn slug_or(s: &str, fallback: &str) -> String {
    let mut out = String::new();
    for c in s.chars() {
        if c.is_ascii_alphanumeric() {
            if out.len() >= MAX_SLUG {
                break;
            }
            out.push(c.to_ascii_lowercase());
        } else if !out.is_empty() && !out.ends_with('-') {
            out.push('-');
        }
    }
    let out = out.trim_end_matches('-');
    if out.is_empty() {
        fallback.to_owned()
    } else {
        out.to_owned()
    }
}

/// [`slug_or`] with `agent` as the fallback.
pub(crate) fn slug(s: &str) -> String {
    slug_or(s, "agent")
}

/// Last 8 hex digits of a uuid (the random part of a UUIDv7).
pub(crate) fn short_id(uuid: &str) -> String {
    let hex: String = uuid.chars().filter(char::is_ascii_hexdigit).collect();
    hex[hex.len().saturating_sub(8)..].to_owned()
}

/// Checks that `path` is an absolute directory; returns it canonicalized
/// (macOS temp dirs live behind the `/var` -> `/private/var` symlink).
pub(crate) async fn check_dir(path: &str) -> Result<PathBuf, RpcError> {
    let dir = PathBuf::from(path);
    let bad = || {
        err(
            ErrorCode::InvalidParams,
            format!("{path} is not an absolute directory"),
        )
    };
    if !dir.is_absolute() {
        return Err(bad());
    }
    let meta = tokio::fs::metadata(&dir).await.map_err(|_| bad())?;
    if !meta.is_dir() {
        return Err(bad());
    }
    tokio::fs::canonicalize(&dir).await.map_err(|_| bad())
}

/// `GitError` listing the dirty files when the worktree has changes.
pub(crate) async fn check_clean(path: &Path) -> Result<(), RpcError> {
    if tokio::fs::metadata(path).await.is_err() {
        // Already gone: nothing to lose.
        return Ok(());
    }
    let dirty = forge_git::status_porcelain(path)
        .await
        .map_err(|e| git_err("cannot check the worktree", &e))?;
    if dirty.is_empty() {
        return Ok(());
    }
    let dirty: Vec<String> = dirty
        .into_iter()
        .map(|p| p.to_string_lossy().into_owned())
        .collect();
    let data = GitErrorData {
        stderr: None,
        dirty: Some(dirty.clone()),
    };
    Err(err(
        ErrorCode::GitError,
        format!(
            "worktree {} has {} uncommitted change(s); remove with force to discard them",
            path.display(),
            dirty.len()
        ),
    )
    .with_data(serde_json::to_value(data).unwrap_or_default()))
}

fn path_str(p: &Path) -> String {
    p.to_string_lossy().into_owned()
}

/// Canonical form of `path` when it exists, else `path` as given.
async fn canonical_or_raw(path: &str) -> String {
    match tokio::fs::canonicalize(path).await {
        Ok(p) => path_str(&p),
        Err(_) => path.to_owned(),
    }
}

fn short_sha(sha: &str) -> String {
    sha.chars().take(SHORT_SHA).collect()
}

// ---------------------------------------------------------------------------
// Project store.

/// What Forge remembers about a worktree it created.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct WorktreeRecord {
    /// Base ref the worktree was created from (diff default).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    base_ref: Option<String>,
    /// Created by Forge (removable from the app).
    managed: bool,
    /// Branch Forge created for it (may be deleted with it).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    created_branch: Option<String>,
    /// Milliseconds since the Unix epoch.
    created_at: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct StoredProject {
    path: String,
    name: String,
    added_at: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    default_base: Option<String>,
    /// Keyed by canonical worktree path.
    #[serde(default)]
    worktrees: BTreeMap<String, WorktreeRecord>,
}

impl StoredProject {
    fn project(&self) -> Project {
        Project {
            path: self.path.clone(),
            name: self.name.clone(),
            added_at: self.added_at,
            default_base: self.default_base.clone(),
        }
    }
}

/// `projects.json`: `{version: 1, projects: [{path, name, addedAt,
/// worktrees: {<path>: {baseRef, managed, createdBranch, createdAt}}}]}`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct StoreFile {
    version: u32,
    #[serde(default)]
    projects: Vec<StoredProject>,
}

impl Default for StoreFile {
    fn default() -> Self {
        Self {
            version: STORE_VERSION,
            projects: Vec::new(),
        }
    }
}

impl StoreFile {
    fn find(&self, path: &str) -> Option<&StoredProject> {
        self.projects.iter().find(|p| p.path == path)
    }

    fn find_mut(&mut self, path: &str) -> Option<&mut StoredProject> {
        self.projects.iter_mut().find(|p| p.path == path)
    }

    fn record_count(&self) -> usize {
        self.projects.iter().map(|p| p.worktrees.len()).sum()
    }

    /// The project holding a record for worktree `path`.
    fn record(&self, path: &str) -> Option<(&StoredProject, &WorktreeRecord)> {
        self.projects
            .iter()
            .find_map(|p| p.worktrees.get(path).map(|r| (p, r)))
    }

    /// Drops what is over the limits (a hand-edited file).
    fn enforce_limits(&mut self) {
        self.projects.truncate(MAX_PROJECTS);
        let mut left = MAX_WORKTREE_RECORDS;
        for p in &mut self.projects {
            if p.worktrees.len() > left {
                let keep: BTreeMap<_, _> = std::mem::take(&mut p.worktrees)
                    .into_iter()
                    .take(left)
                    .collect();
                p.worktrees = keep;
            }
            left -= p.worktrees.len();
        }
    }
}

/// The persisted projects.
#[derive(Debug)]
pub(crate) struct ProjectStore {
    path: PathBuf,
    data: tokio::sync::Mutex<StoreFile>,
}

impl ProjectStore {
    /// Loads `<dir>/projects.json`, creating `dir` (0700). A missing file is
    /// empty; an unreadable or corrupt one (or another version) is set aside
    /// as `projects.json.bad` and the store starts empty.
    pub(crate) async fn load(dir: &Path) -> Self {
        if let Err(e) = crate::paths::ensure_private_dir(dir) {
            tracing::warn!(dir = %dir.display(), error = %e, "cannot prepare the workspace dir");
        }
        let path = dir.join(STORE_NAME);
        let data = match tokio::fs::read(&path).await {
            Ok(bytes) => match serde_json::from_slice::<StoreFile>(&bytes) {
                Ok(mut f) if f.version == STORE_VERSION => {
                    f.enforce_limits();
                    f
                }
                other => {
                    let why = match other {
                        Ok(f) => format!("unsupported version {}", f.version),
                        Err(e) => e.to_string(),
                    };
                    tracing::warn!(path = %path.display(), why, "corrupt project store; starting empty");
                    let _ = tokio::fs::rename(&path, path.with_extension("json.bad")).await;
                    StoreFile::default()
                }
            },
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => StoreFile::default(),
            Err(e) => {
                tracing::warn!(path = %path.display(), error = %e, "cannot read the project store; starting empty");
                let _ = tokio::fs::rename(&path, path.with_extension("json.bad")).await;
                StoreFile::default()
            }
        };
        Self {
            path,
            data: tokio::sync::Mutex::new(data),
        }
    }

    /// Writes `data` atomically (temp file 0600 + rename). Callers hold the
    /// data lock, which serialises writers.
    async fn save(&self, data: &StoreFile) -> std::io::Result<()> {
        use tokio::io::AsyncWriteExt;
        let bytes = serde_json::to_vec_pretty(data).map_err(std::io::Error::other)?;
        let tmp = self.path.with_extension("json.tmp");
        let _ = tokio::fs::remove_file(&tmp).await;
        let mut f = tokio::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&tmp)
            .await?;
        f.write_all(&bytes).await?;
        f.sync_all().await?;
        drop(f);
        tokio::fs::rename(&tmp, &self.path).await
    }
}

fn store_err(e: &std::io::Error) -> RpcError {
    err(
        ErrorCode::InternalError,
        format!("cannot save the project list: {e}"),
    )
}

// ---------------------------------------------------------------------------
// The service.

/// Owner of projects and worktree operations.
pub(crate) struct Workspace {
    store: ProjectStore,
    events: broadcast::Sender<Event>,
    /// `<data>/worktrees`.
    worktrees_dir: PathBuf,
    sessions: Arc<SessionManager>,
    agents: Arc<AgentManager>,
    /// Worktrees being created, removed, or whose creation failed, by path.
    pending: Mutex<BTreeMap<String, WorktreeEntry>>,
    /// Serialises `git worktree add` / `remove` per repository.
    repo_locks: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
}

impl std::fmt::Debug for Workspace {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Workspace")
            .field("store", &self.store.path)
            .field("pending", &lock(&self.pending).len())
            .finish_non_exhaustive()
    }
}

/// One file of a diff before budgets are applied.
struct Candidate {
    path: String,
    old_path: Option<String>,
    status: DiffFileStatus,
    /// `None`: no patch was read (over the read budget).
    patch: Option<FilePatch>,
}

impl Workspace {
    /// Loads the project store from `workspace_dir`; worktrees go under
    /// `worktrees_dir`.
    pub(crate) async fn new(
        events: broadcast::Sender<Event>,
        sessions: Arc<SessionManager>,
        agents: Arc<AgentManager>,
        workspace_dir: &Path,
        worktrees_dir: PathBuf,
    ) -> Arc<Self> {
        Arc::new(Self {
            store: ProjectStore::load(workspace_dir).await,
            events,
            worktrees_dir,
            sessions,
            agents,
            pending: Mutex::new(BTreeMap::new()),
            repo_locks: Mutex::new(HashMap::new()),
        })
    }

    fn emit(&self, event: Event) {
        // No receivers is fine.
        let _ = self.events.send(event);
    }

    fn repo_lock(&self, repo: &str) -> Arc<tokio::sync::Mutex<()>> {
        lock(&self.repo_locks)
            .entry(repo.to_owned())
            .or_default()
            .clone()
    }

    /// The stored project for `path` (canonicalised first).
    async fn project(&self, path: &str) -> Result<StoredProject, RpcError> {
        let key = canonical_or_raw(path).await;
        self.store
            .data
            .lock()
            .await
            .find(&key)
            .cloned()
            .ok_or_else(|| err(ErrorCode::ProjectNotFound, format!("no project {path}")))
    }

    /// `workspace.detect`.
    pub(crate) async fn detect(&self, p: WorkspaceDetectParams) -> Result<RepoDetection, RpcError> {
        let dir = check_dir(&p.path).await?;
        let mut d = RepoDetection {
            path: path_str(&dir),
            is_repo: false,
            root: None,
            main_worktree: None,
            branch: None,
            project: None,
        };
        let root = match forge_git::repo_root(&dir).await {
            Ok(root) => root,
            Err(GitError::NotARepo(_)) => return Ok(d),
            Err(e) => return Err(git_err("cannot inspect the directory", &e)),
        };
        let main = forge_git::main_worktree(&root)
            .await
            .map_err(|e| git_err("cannot find the main worktree", &e))?;
        d.is_repo = true;
        d.branch = forge_git::head_info(&root)
            .await
            .ok()
            .and_then(|h| h.branch);
        d.root = Some(path_str(&root));
        let main = path_str(&main);
        if self.store.data.lock().await.find(&main).is_some() {
            d.project = Some(main.clone());
        }
        d.main_worktree = Some(main);
        Ok(d)
    }

    /// `workspace.projects.list`, in the order they were added.
    pub(crate) async fn projects(&self) -> Vec<Project> {
        let list: Vec<Project> = self
            .store
            .data
            .lock()
            .await
            .projects
            .iter()
            .map(StoredProject::project)
            .collect();
        with_default_bases(list).await
    }

    /// `workspace.projects.add`: idempotent.
    pub(crate) async fn add_project(&self, p: ProjectAddParams) -> Result<Project, RpcError> {
        let dir = check_dir(&p.path).await?;
        let root = forge_git::repo_root(&dir)
            .await
            .map_err(|e| map_git("cannot inspect the directory", &e))?;
        let main = forge_git::main_worktree(&root)
            .await
            .map_err(|e| git_err("cannot find the main worktree", &e))?;
        let key = path_str(&main);
        let mut data = self.store.data.lock().await;
        if let Some(existing) = data.find(&key) {
            let project = existing.project();
            drop(data);
            return Ok(with_default_bases(vec![project.clone()])
                .await
                .pop()
                .unwrap_or(project));
        }
        if data.projects.len() >= MAX_PROJECTS {
            return Err(err(
                ErrorCode::LimitExceeded,
                format!("at most {MAX_PROJECTS} projects; remove one first"),
            ));
        }
        let name = main
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| key.clone());
        let stored = StoredProject {
            path: key.clone(),
            name,
            added_at: now_ms(),
            default_base: None,
            worktrees: BTreeMap::new(),
        };
        data.projects.push(stored.clone());
        if let Err(e) = self.store.save(&data).await {
            data.projects.retain(|p| p.path != key);
            return Err(store_err(&e));
        }
        drop(data);
        let project = with_default_bases(vec![stored.project()])
            .await
            .pop()
            .unwrap_or_else(|| stored.project());
        tracing::info!(project = %key, "project added");
        self.emit(Event::ProjectAdded {
            project: project.clone(),
        });
        Ok(project)
    }

    /// `workspace.projects.remove`: forgets the project; nothing on disk is
    /// touched.
    pub(crate) async fn remove_project(&self, p: ProjectRemoveParams) -> Result<(), RpcError> {
        let key = canonical_or_raw(&p.path).await;
        let mut data = self.store.data.lock().await;
        let Some(pos) = data.projects.iter().position(|x| x.path == key) else {
            return Err(err(
                ErrorCode::ProjectNotFound,
                format!("no project {}", p.path),
            ));
        };
        {
            let pending = lock(&self.pending);
            if pending
                .values()
                .any(|e| e.project == key && e.state != WorktreeState::Failed)
            {
                return Err(err(
                    ErrorCode::WorktreeBusy,
                    "a worktree of this project is being created or removed; retry when it is done",
                ));
            }
        }
        let removed = data.projects.remove(pos);
        if let Err(e) = self.store.save(&data).await {
            data.projects.insert(pos, removed);
            return Err(store_err(&e));
        }
        drop(data);
        lock(&self.pending).retain(|_, e| e.project != key);
        tracing::info!(project = %key, "project removed");
        self.emit(Event::ProjectRemoved { path: key });
        Ok(())
    }

    /// `workspace.worktrees.list`.
    pub(crate) async fn list_worktrees(
        &self,
        p: WorktreeListParams,
    ) -> Result<Vec<WorktreeEntry>, RpcError> {
        let projects: Vec<StoredProject> = match &p.project {
            Some(path) => vec![self.project(path).await?],
            None => self.store.data.lock().await.projects.clone(),
        };
        let mut out = Vec::new();
        for project in &projects {
            out.extend(self.project_worktrees(project).await);
        }
        if p.status.unwrap_or(false) {
            add_status(&mut out).await;
        }
        Ok(out)
    }

    /// Worktrees of one project: git's list overlaid with in-flight and
    /// failed operations. Drops records of worktrees git no longer knows.
    async fn project_worktrees(&self, project: &StoredProject) -> Vec<WorktreeEntry> {
        let started = now_ms();
        let mut out: Vec<WorktreeEntry> = Vec::new();
        let listed = match forge_git::worktree_list(Path::new(&project.path)).await {
            Ok(list) => {
                for w in list.into_iter().filter(|w| !w.bare) {
                    let path = canonical_or_raw(&path_str(&w.path)).await;
                    let rec = project.worktrees.get(&path);
                    out.push(WorktreeEntry {
                        project: project.path.clone(),
                        is_main: path == project.path,
                        managed: rec.is_some_and(|r| r.managed),
                        base_ref: rec.and_then(|r| r.base_ref.clone()),
                        path,
                        branch: w.branch,
                        head: w.head.as_deref().map(short_sha),
                        state: WorktreeState::Ready,
                        op_id: None,
                        error: None,
                        changed_files: None,
                        locked: w.locked.then_some(true),
                        prunable: w.prunable.then_some(true),
                    });
                }
                true
            }
            Err(e) => {
                tracing::warn!(project = %project.path, error = %e, "cannot list worktrees");
                false
            }
        };
        let pending: Vec<WorktreeEntry> = lock(&self.pending)
            .values()
            .filter(|e| e.project == project.path)
            .cloned()
            .collect();
        for entry in pending {
            match out.iter_mut().find(|e| e.path == entry.path) {
                Some(e) => *e = entry,
                None => out.push(entry),
            }
        }
        if listed {
            // Records of worktrees deleted behind our back. Only those that
            // existed before git was asked: a creation may finish meanwhile.
            let stale: Vec<String> = project
                .worktrees
                .iter()
                .filter(|(path, r)| r.created_at < started && !out.iter().any(|e| &e.path == *path))
                .map(|(path, _)| path.clone())
                .collect();
            if !stale.is_empty() {
                self.forget_records(&project.path, &stale).await;
            }
        }
        out
    }

    async fn forget_records(&self, project: &str, paths: &[String]) {
        let mut data = self.store.data.lock().await;
        let Some(p) = data.find_mut(project) else {
            return;
        };
        for path in paths {
            p.worktrees.remove(path);
        }
        if let Err(e) = self.store.save(&data).await {
            tracing::warn!(error = %e, "cannot save the project list");
        }
        tracing::info!(
            project,
            count = paths.len(),
            "forgot worktrees that are gone"
        );
    }

    /// `workspace.worktrees.create`: validates, then creates in the
    /// background. The returned entry is `creating`.
    pub(crate) async fn create_worktree(
        self: &Arc<Self>,
        p: WorktreeCreateParams,
    ) -> Result<WorktreeEntry, RpcError> {
        let (entry, existing) = self.begin_create(p).await?;
        let this = self.clone();
        let job = entry.clone();
        tokio::spawn(async move { this.finish_create(job, existing).await });
        Ok(entry)
    }

    /// Creates a managed worktree and waits for it (same events as
    /// [`Self::create_worktree`]: `worktreeAdded`, then `worktreeUpdated`).
    /// Returns the ready entry; a failed creation is an error (its entry
    /// stays listed as `failed` until dismissed).
    pub(crate) async fn create_worktree_now(
        self: &Arc<Self>,
        p: WorktreeCreateParams,
    ) -> Result<WorktreeEntry, RpcError> {
        let (entry, existing) = self.begin_create(p).await?;
        let done = self.clone().finish_create(entry, existing).await;
        match done.state {
            WorktreeState::Ready => Ok(done),
            _ => Err(err(
                ErrorCode::GitError,
                format!(
                    "cannot create the worktree: {}",
                    done.error.as_deref().unwrap_or("unknown error")
                ),
            )),
        }
    }

    /// The project (canonical main worktree path) `dir` belongs to, if it
    /// is a known project.
    pub(crate) async fn project_of(&self, dir: &Path) -> Option<String> {
        let main = forge_git::main_worktree(dir).await.ok()?;
        let key = path_str(&main);
        self.store
            .data
            .lock()
            .await
            .find(&key)
            .map(|p| p.path.clone())
    }

    /// Validates a creation and announces it (`creating`). Returns the
    /// entry and whether the branch already exists.
    async fn begin_create(
        self: &Arc<Self>,
        p: WorktreeCreateParams,
    ) -> Result<(WorktreeEntry, bool), RpcError> {
        let project = self.project(&p.project).await?;
        if let Some(name) = &p.name
            && (name.len() > MAX_NAME_BYTES || name.trim().is_empty())
        {
            return Err(err(
                ErrorCode::InvalidParams,
                format!("name must be 1..={MAX_NAME_BYTES} bytes"),
            ));
        }
        self.check_create_room(&project.path).await?;
        let main = PathBuf::from(&project.path);

        let op_id = uuid::Uuid::now_v7().to_string();
        let short = short_id(&op_id);
        let slug_src = p.name.as_deref().or(p.branch.as_deref()).unwrap_or("");
        let slug = slug_or(slug_src, "worktree");
        let branch = match &p.branch {
            Some(b) => {
                forge_git::check_branch_name(&main, b)
                    .await
                    .map_err(|e| err(ErrorCode::InvalidParams, e.to_string()))?;
                b.clone()
            }
            None => format!("forge/{slug}-{short}"),
        };
        let existing = forge_git::branch_exists(&main, &branch)
            .await
            .map_err(|e| git_err("cannot check the branch", &e))?;
        if existing {
            if p.branch.is_none() {
                return Err(err(
                    ErrorCode::GitError,
                    format!("branch {branch} already exists"),
                ));
            }
            let list = forge_git::worktree_list(&main)
                .await
                .map_err(|e| git_err("cannot list worktrees", &e))?;
            if let Some(w) = list.iter().find(|w| w.branch.as_deref() == Some(&branch)) {
                return Err(err(
                    ErrorCode::GitError,
                    format!(
                        "branch {branch} is already checked out at {}",
                        w.path.display()
                    ),
                ));
            }
        }
        let base = match &p.base {
            Some(b) => b.clone(),
            None => match &project.default_base {
                Some(b) => b.clone(),
                None => forge_git::default_base(&main)
                    .await
                    .map_err(|e| git_err("cannot find a base", &e))?,
            },
        };
        forge_git::rev_parse_commit(&main, &base)
            .await
            .map_err(|e| map_git("bad base", &e))?;

        let dir = self.worktrees_dir.join(path_hash(&main));
        tokio::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&dir)
            .await
            .map_err(|e| err(ErrorCode::GitError, format!("{}: {e}", dir.display())))?;
        let dir = tokio::fs::canonicalize(&dir)
            .await
            .map_err(|e| err(ErrorCode::GitError, format!("{}: {e}", dir.display())))?;
        let path = dir.join(format!("{slug}-{short}"));
        if tokio::fs::symlink_metadata(&path).await.is_ok() {
            return Err(err(
                ErrorCode::GitError,
                format!("{} already exists", path.display()),
            ));
        }
        let entry = WorktreeEntry {
            project: project.path.clone(),
            path: path_str(&path),
            branch: Some(branch.clone()),
            head: None,
            is_main: false,
            managed: true,
            base_ref: Some(base.clone()),
            state: WorktreeState::Creating,
            op_id: Some(op_id),
            error: None,
            changed_files: None,
            locked: None,
            prunable: None,
        };
        {
            let mut pending = lock(&self.pending);
            let in_flight: Vec<&WorktreeEntry> = pending
                .values()
                .filter(|e| e.project == project.path && e.state == WorktreeState::Creating)
                .collect();
            if in_flight.len() >= MAX_CREATES_PER_PROJECT {
                return Err(too_many_creates());
            }
            if in_flight
                .iter()
                .any(|e| e.branch.as_deref() == Some(&branch))
            {
                return Err(err(
                    ErrorCode::GitError,
                    format!("branch {branch} is already being checked out by another creation"),
                ));
            }
            pending.insert(entry.path.clone(), entry.clone());
        }
        tracing::info!(worktree = %entry.path, %branch, %base, project = %project.path,
            "creating worktree");
        self.emit(Event::WorktreeAdded {
            worktree: entry.clone(),
        });
        Ok((entry, existing))
    }

    async fn check_create_room(&self, project: &str) -> Result<(), RpcError> {
        let creating = lock(&self.pending)
            .values()
            .filter(|e| e.project == project && e.state == WorktreeState::Creating)
            .count();
        if creating >= MAX_CREATES_PER_PROJECT {
            return Err(too_many_creates());
        }
        if self.store.data.lock().await.record_count() + creating >= MAX_WORKTREE_RECORDS {
            return Err(err(
                ErrorCode::LimitExceeded,
                format!("at most {MAX_WORKTREE_RECORDS} Forge worktrees; remove some first"),
            ));
        }
        Ok(())
    }

    /// Background half of [`Self::create_worktree`]. Returns the final
    /// entry (`ready` or `failed`).
    async fn finish_create(
        self: Arc<Self>,
        mut entry: WorktreeEntry,
        existing: bool,
    ) -> WorktreeEntry {
        let main = PathBuf::from(&entry.project);
        let path = PathBuf::from(&entry.path);
        let branch = entry.branch.clone().unwrap_or_default();
        let base = entry.base_ref.clone().unwrap_or_else(|| "HEAD".to_owned());
        let repo_lock = self.repo_lock(&entry.project);
        let guard = repo_lock.lock().await;
        let added = if existing {
            forge_git::worktree_add_existing(&main, &path, &branch).await
        } else {
            forge_git::worktree_add_from(&main, &path, &branch, &base).await
        };
        let result = match added {
            Ok(()) => match tokio::fs::canonicalize(&path).await {
                Ok(c) if c == path => Ok(()),
                Ok(c) => Err(format!(
                    "the worktree ended up at {} instead of {}",
                    c.display(),
                    path.display()
                )),
                Err(e) => Err(format!("{}: {e}", path.display())),
            },
            Err(e) => {
                if !existing && matches!(forge_git::branch_exists(&main, &branch).await, Ok(true)) {
                    // `worktree add -b` may leave the new branch behind.
                    let _ = forge_git::branch_delete(&main, &branch).await;
                }
                Err(e.to_string())
            }
        };
        if let Err(msg) = result {
            drop(guard);
            tracing::warn!(worktree = %entry.path, error = %msg, "worktree creation failed");
            entry.state = WorktreeState::Failed;
            entry.error = Some(msg);
            lock(&self.pending).insert(entry.path.clone(), entry.clone());
            self.emit(Event::WorktreeUpdated {
                worktree: entry.clone(),
            });
            return entry;
        }
        let record = WorktreeRecord {
            base_ref: Some(base),
            managed: true,
            created_branch: (!existing).then(|| branch.clone()),
            created_at: now_ms(),
        };
        {
            let mut data = self.store.data.lock().await;
            if let Some(p) = data.find_mut(&entry.project) {
                p.worktrees.insert(entry.path.clone(), record);
                if let Err(e) = self.store.save(&data).await {
                    tracing::warn!(error = %e, "cannot save the project list");
                }
            }
        }
        drop(guard);
        if let Ok(h) = forge_git::head_info(&path).await {
            entry.branch = h.branch;
            entry.head = h.sha.as_deref().map(short_sha);
        }
        entry.state = WorktreeState::Ready;
        entry.op_id = None;
        lock(&self.pending).remove(&entry.path);
        tracing::info!(worktree = %entry.path, "worktree ready");
        self.emit(Event::WorktreeUpdated {
            worktree: entry.clone(),
        });
        entry
    }

    /// Running agents and sessions grouped under worktree `path`.
    fn users(&self, path: &str) -> (Vec<String>, Vec<String>) {
        let agents = self
            .agents
            .list()
            .into_iter()
            .filter(|a| {
                a.workspace.as_deref() == Some(path)
                    && !matches!(a.status, AgentStatus::Done | AgentStatus::Error)
            })
            .map(|a| a.id.0)
            .collect();
        let sessions = self
            .sessions
            .list()
            .into_iter()
            .filter(|s| {
                s.workspace.as_deref() == Some(path) && matches!(s.state, SessionState::Running)
            })
            .map(|s| s.id.0)
            .collect();
        (agents, sessions)
    }

    /// `workspace.worktrees.remove`.
    pub(crate) async fn remove_worktree(&self, p: WorktreeRemoveParams) -> Result<(), RpcError> {
        let key = canonical_or_raw(&p.path).await;
        let force = p.force.unwrap_or(false);
        // A failed creation is dismissed; one in progress is busy.
        let dismissed = {
            let mut pending = lock(&self.pending);
            match pending.get(&key).map(|e| e.state) {
                Some(WorktreeState::Failed) => pending.remove(&key),
                Some(_) => {
                    return Err(err(
                        ErrorCode::WorktreeBusy,
                        format!("{key} is being created or removed"),
                    ));
                }
                None => None,
            }
        };
        if let Some(e) = dismissed {
            self.emit(Event::WorktreeRemoved {
                project: e.project,
                path: e.path,
            });
            return Ok(());
        }

        let (project, record) = {
            let data = self.store.data.lock().await;
            if data.find(&key).is_some() {
                return Err(err(
                    ErrorCode::InvalidParams,
                    "the main worktree cannot be removed",
                ));
            }
            match data.record(&key) {
                Some((p, r)) => (p.path.clone(), r.clone()),
                None => {
                    drop(data);
                    return Err(self.unknown_worktree(&key).await);
                }
            }
        };
        if !record.managed {
            return Err(not_managed());
        }
        let delete_branch = p.delete_branch.unwrap_or(false);
        if delete_branch && record.created_branch.is_none() {
            return Err(err(
                ErrorCode::InvalidParams,
                "deleteBranch: the branch was not created by Forge",
            ));
        }
        if !force {
            let (agents, sessions) = self.users(&key);
            if !agents.is_empty() || !sessions.is_empty() {
                return Err(err(
                    ErrorCode::WorktreeBusy,
                    format!(
                        "{} agent(s) and {} terminal(s) are running in {key}; stop them or remove with force",
                        agents.len(),
                        sessions.len()
                    ),
                )
                .with_data(json!({"agents": agents, "sessions": sessions})));
            }
        }

        let path = PathBuf::from(&key);
        if !force {
            // git refuses a dirty tree too; this check lists the files.
            check_clean(&path).await?;
        }
        let head = forge_git::head_info(&path).await.ok();
        let mut entry = WorktreeEntry {
            project: project.clone(),
            path: key.clone(),
            branch: head
                .as_ref()
                .and_then(|h| h.branch.clone())
                .or_else(|| record.created_branch.clone()),
            head: head.and_then(|h| h.sha).as_deref().map(short_sha),
            is_main: false,
            managed: true,
            base_ref: record.base_ref.clone(),
            state: WorktreeState::Removing,
            op_id: None,
            error: None,
            changed_files: None,
            locked: None,
            prunable: None,
        };
        {
            let mut pending = lock(&self.pending);
            if pending.contains_key(&key) {
                return Err(err(
                    ErrorCode::WorktreeBusy,
                    format!("{key} is being created or removed"),
                ));
            }
            pending.insert(key.clone(), entry.clone());
        }
        self.emit(Event::WorktreeUpdated {
            worktree: entry.clone(),
        });
        if let Err(e) = self.remove_dir(&project, &path, force).await {
            lock(&self.pending).remove(&key);
            entry.state = WorktreeState::Ready;
            self.emit(Event::WorktreeUpdated { worktree: entry });
            return Err(e);
        }
        {
            let mut data = self.store.data.lock().await;
            if let Some(p) = data.find_mut(&project) {
                p.worktrees.remove(&key);
                if let Err(e) = self.store.save(&data).await {
                    tracing::warn!(error = %e, "cannot save the project list");
                }
            }
        }
        lock(&self.pending).remove(&key);
        tracing::info!(worktree = %key, "worktree removed");
        self.emit(Event::WorktreeRemoved {
            project: project.clone(),
            path: key.clone(),
        });
        if delete_branch && let Some(b) = &record.created_branch {
            forge_git::branch_delete(Path::new(&project), b)
                .await
                .map_err(|e| {
                    git_err(
                        &format!("the worktree was removed, but branch {b} was not deleted"),
                        &e,
                    )
                })?;
            tracing::info!(branch = %b, "branch deleted");
        }
        Ok(())
    }

    /// `git worktree remove`, serialised with other worktree operations of
    /// the repository. Without `force` git refuses a tree that became dirty
    /// after the check.
    async fn remove_dir(&self, project: &str, path: &Path, force: bool) -> Result<(), RpcError> {
        let repo_lock = self.repo_lock(project);
        let _guard = repo_lock.lock().await;
        match forge_git::worktree_remove(path, force).await {
            Ok(()) => Ok(()),
            Err(GitError::NotARepo(_)) if tokio::fs::metadata(path).await.is_err() => {
                forge_git::worktree_prune(Path::new(project))
                    .await
                    .map_err(|e| git_err("cannot prune worktrees", &e))
            }
            Err(e) => Err(git_err("cannot remove the worktree", &e)),
        }
    }

    /// The error for a worktree path Forge has no record of.
    async fn unknown_worktree(&self, path: &str) -> RpcError {
        if let Ok(main) = forge_git::main_worktree(Path::new(path)).await {
            let main = path_str(&main);
            if self.store.data.lock().await.find(&main).is_some() {
                return not_managed();
            }
        }
        err(
            ErrorCode::WorktreeNotFound,
            format!("no worktree {path} in any project"),
        )
    }

    /// `workspace.diff`: the worktree (working tree, index, untracked files)
    /// against the merge base of the base ref and HEAD.
    pub(crate) async fn diff(&self, p: WorkspaceDiffParams) -> Result<WorktreeDiff, RpcError> {
        let paths = check_diff_paths(p.paths.unwrap_or_default())?;
        let wt = check_dir(&p.worktree).await?;
        let key = path_str(&wt);
        let not_found = || {
            err(
                ErrorCode::WorktreeNotFound,
                format!("no worktree {} in any project", p.worktree),
            )
        };
        let root = forge_git::repo_root(&wt).await.map_err(|e| match e {
            GitError::NotARepo(_) => not_found(),
            e => git_err("cannot inspect the worktree", &e),
        })?;
        if root != wt {
            return Err(not_found());
        }
        let main = forge_git::main_worktree(&wt)
            .await
            .map_err(|e| git_err("cannot find the main worktree", &e))?;
        let (recorded, default) = {
            let data = self.store.data.lock().await;
            let project = data.find(&path_str(&main)).ok_or_else(not_found)?;
            (
                project.worktrees.get(&key).and_then(|r| r.base_ref.clone()),
                project.default_base.clone(),
            )
        };
        let base = match p.base {
            Some(b) => {
                forge_git::rev_parse_commit(&wt, &b)
                    .await
                    .map_err(|e| map_git("bad base", &e))?;
                b
            }
            None => resolve_base(&wt, [recorded, default]).await?,
        };
        let merge_base = forge_git::merge_base(&wt, &base, "HEAD")
            .await
            .map_err(|e| map_git("cannot find the merge base", &e))?
            .ok_or_else(|| {
                err(
                    ErrorCode::GitError,
                    format!("{base} and HEAD have no common history"),
                )
            })?;

        let names = forge_git::diff_name_status(&wt, &merge_base, &paths, DIFF_LIST_READ_BYTES)
            .await
            .map_err(|e| git_err("cannot diff", &e))?;
        let patches = forge_git::diff_patch(&wt, &merge_base, &paths, DIFF_PATCH_READ_BYTES)
            .await
            .map_err(|e| git_err("cannot diff", &e))?;
        let untracked = forge_git::untracked(&wt, &paths, DIFF_LIST_READ_BYTES)
            .await
            .map_err(|e| git_err("cannot list untracked files", &e))?;

        let mut by_path = merge_patches(patches.files);
        let mut cands: Vec<Candidate> = names
            .entries
            .into_iter()
            .map(|e| Candidate {
                patch: by_path.remove(&e.path),
                status: map_status(e.status),
                path: e.path,
                old_path: e.old_path,
            })
            .collect();
        let room = DIFF_MAX_FILES.saturating_sub(cands.len());
        let mut read_left = DIFF_UNTRACKED_READ_BYTES;
        let mut cut = names.truncated || untracked.truncated;
        for (i, rel) in untracked.paths.into_iter().enumerate() {
            if i >= room {
                cut = true;
                break;
            }
            let patch = if read_left == 0 {
                None
            } else {
                let cap = read_left.min(DIFF_FILE_MAX_BYTES);
                match forge_git::untracked_file_patch(&wt, &rel, cap).await {
                    Ok(fp) => {
                        read_left = read_left.saturating_sub(fp.bytes);
                        Some(fp)
                    }
                    Err(e) => {
                        tracing::debug!(file = %rel, error = %e, "cannot read untracked file");
                        None
                    }
                }
            };
            cands.push(Candidate {
                path: rel,
                old_path: None,
                status: DiffFileStatus::Untracked,
                patch,
            });
        }
        let (files, truncated) = build_files(cands, p.summary_only.unwrap_or(false));
        Ok(WorktreeDiff {
            worktree: key,
            base,
            merge_base,
            files,
            truncated: (truncated || cut).then_some(true),
        })
    }
}

fn too_many_creates() -> RpcError {
    err(
        ErrorCode::LimitExceeded,
        format!(
            "at most {MAX_CREATES_PER_PROJECT} worktree creations in progress per project; retry"
        ),
    )
}

fn not_managed() -> RpcError {
    err(
        ErrorCode::InvalidParams,
        "the worktree was not created by Forge; remove it with git",
    )
}

/// First of the recorded candidates that still names a commit, else the
/// repository default (`origin/HEAD`, `main`/`master`, `HEAD`).
async fn resolve_base<const N: usize>(
    wt: &Path,
    candidates: [Option<String>; N],
) -> Result<String, RpcError> {
    for b in candidates.into_iter().flatten() {
        if forge_git::rev_parse_commit(wt, &b).await.is_ok() {
            return Ok(b);
        }
    }
    forge_git::default_base(wt)
        .await
        .map_err(|e| git_err("cannot find a base", &e))
}

/// `diff {paths}`: relative, normal components only, bounded.
fn check_diff_paths(paths: Vec<String>) -> Result<Vec<String>, RpcError> {
    if paths.len() > DIFF_MAX_PATHS {
        return Err(err(
            ErrorCode::InvalidParams,
            format!("at most {DIFF_MAX_PATHS} paths"),
        ));
    }
    for p in &paths {
        let ok = !p.is_empty()
            && p.len() <= MAX_DIFF_PATH_BYTES
            && !p.contains('\0')
            && Path::new(p)
                .components()
                .all(|c| matches!(c, Component::Normal(_)));
        if !ok {
            return Err(err(
                ErrorCode::InvalidParams,
                format!("{p:?} is not a path relative to the worktree root"),
            ));
        }
    }
    Ok(paths)
}

/// Fills `default_base` (when none is recorded) with the repository
/// default, a few projects at a time.
async fn with_default_bases(mut projects: Vec<Project>) -> Vec<Project> {
    let slots = Arc::new(Semaphore::new(STATUS_CONCURRENCY));
    let mut set = JoinSet::new();
    for (i, p) in projects.iter().enumerate() {
        if p.default_base.is_some() {
            continue;
        }
        let path = PathBuf::from(&p.path);
        let slots = slots.clone();
        set.spawn(async move {
            let _slot = slots.acquire_owned().await.ok();
            let base = tokio::time::timeout(STATUS_TIMEOUT, forge_git::default_base(&path))
                .await
                .ok()
                .and_then(Result::ok);
            (i, base)
        });
    }
    while let Some(done) = set.join_next().await {
        if let Ok((i, base)) = done
            && let Some(p) = projects.get_mut(i)
        {
            p.default_base = base;
        }
    }
    projects
}

/// Sets `changed_files` on ready worktrees, a few at a time; left absent
/// when git fails or is too slow.
async fn add_status(entries: &mut [WorktreeEntry]) {
    let slots = Arc::new(Semaphore::new(STATUS_CONCURRENCY));
    let mut set = JoinSet::new();
    for (i, e) in entries.iter().enumerate() {
        if e.state != WorktreeState::Ready || e.prunable == Some(true) {
            continue;
        }
        let path = PathBuf::from(&e.path);
        let slots = slots.clone();
        set.spawn(async move {
            let _slot = slots.acquire_owned().await.ok();
            let n = tokio::time::timeout(STATUS_TIMEOUT, forge_git::status_porcelain(&path))
                .await
                .ok()
                .and_then(Result::ok)
                .map(|files| u32::try_from(files.len()).unwrap_or(u32::MAX));
            (i, n)
        });
    }
    while let Some(done) = set.join_next().await {
        if let Ok((i, n)) = done
            && let Some(e) = entries.get_mut(i)
        {
            e.changed_files = n;
        }
    }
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

fn map_line_kind(k: LineKind) -> DiffLineKind {
    match k {
        LineKind::Context => DiffLineKind::Context,
        LineKind::Add => DiffLineKind::Add,
        LineKind::Del => DiffLineKind::Del,
        LineKind::NoNewline => DiffLineKind::NoNewline,
    }
}

fn map_hunks(hunks: Vec<forge_git::Hunk>) -> Vec<DiffHunk> {
    hunks
        .into_iter()
        .map(|h| {
            let mut header = format!(
                "@@ -{},{} +{},{} @@",
                h.old_start, h.old_lines, h.new_start, h.new_lines
            );
            if !h.header.is_empty() {
                header.push(' ');
                header.push_str(&h.header);
            }
            DiffHunk {
                old_start: h.old_start,
                old_lines: h.old_lines,
                new_start: h.new_start,
                new_lines: h.new_lines,
                header,
                lines: h
                    .lines
                    .into_iter()
                    .map(|l| DiffLine {
                        kind: map_line_kind(l.kind),
                        text: l.text,
                        old_no: l.old_no,
                        new_no: l.new_no,
                    })
                    .collect(),
            }
        })
        .collect()
}

/// Patches by path. git prints a type change as two blocks for one path (a
/// deletion and an addition); they are merged into one.
fn merge_patches(files: Vec<FilePatch>) -> HashMap<String, FilePatch> {
    let mut out: HashMap<String, FilePatch> = HashMap::new();
    for f in files {
        match out.get_mut(&f.path) {
            Some(prev) => {
                prev.status = FileStatus::TypeChanged;
                prev.binary |= f.binary;
                prev.additions = prev.additions.saturating_add(f.additions);
                prev.deletions = prev.deletions.saturating_add(f.deletions);
                prev.hunks.extend(f.hunks);
                prev.bytes = prev.bytes.saturating_add(f.bytes);
                prev.truncated |= f.truncated;
            }
            None => {
                out.insert(f.path.clone(), f);
            }
        }
    }
    out
}

fn json_len<T: Serialize>(v: &T) -> usize {
    serde_json::to_vec(v).map_or(usize::MAX, |b| b.len())
}

/// Parsed patches (e.g. of the flight recorder's snapshots) as protocol
/// diff files, under the same budgets as `workspace.diff`. Returns the
/// files and whether anything was left out.
pub(crate) fn patch_set_files(set: forge_git::PatchSet) -> (Vec<DiffFile>, bool) {
    let cands = set
        .files
        .into_iter()
        .map(|p| Candidate {
            path: p.path.clone(),
            old_path: p.old_path.clone(),
            status: map_status(p.status),
            patch: Some(p),
        })
        .collect();
    let (files, cut) = build_files(cands, false);
    (files, cut || set.truncated)
}

/// Applies the diff budgets (see `limits.rs`): at most [`DIFF_MAX_FILES`]
/// files and [`DIFF_MAX_META_JSON`] of file entries; hunks only for files
/// within the per-file limits and while the total stays under
/// [`DIFF_MAX_HUNKS_JSON`]. Returns the files and whether anything was
/// left out.
fn build_files(cands: Vec<Candidate>, summary_only: bool) -> (Vec<DiffFile>, bool) {
    // Room for the `truncated` flag added after measuring.
    const FLAG_COST: usize = 24;
    let mut files = Vec::new();
    let mut truncated = false;
    let mut meta_used = 0usize;
    let mut hunks_used = 0usize;
    for c in cands {
        if files.len() >= DIFF_MAX_FILES {
            truncated = true;
            break;
        }
        let (binary, additions, deletions, cut) = match &c.patch {
            Some(p) => (p.binary, p.additions, p.deletions, p.truncated),
            None => (false, 0, 0, true),
        };
        let mut f = DiffFile {
            path: c.path,
            old_path: c.old_path,
            status: c.status,
            binary,
            additions,
            deletions,
            hunks: None,
            truncated: None,
        };
        let meta = json_len(&f).saturating_add(FLAG_COST);
        if meta_used.saturating_add(meta) > DIFF_MAX_META_JSON {
            truncated = true;
            break;
        }
        meta_used += meta;
        if cut {
            f.truncated = Some(true);
        } else if !summary_only
            && !binary
            && let Some(p) = c.patch
        {
            if p.bytes > DIFF_FILE_MAX_BYTES || p.line_count() > DIFF_FILE_MAX_LINES {
                f.truncated = Some(true);
            } else {
                let hunks = map_hunks(p.hunks);
                let size = json_len(&hunks);
                if hunks_used.saturating_add(size) > DIFF_MAX_HUNKS_JSON {
                    f.truncated = Some(true);
                } else {
                    hunks_used += size;
                    f.hunks = Some(hunks);
                }
            }
        }
        truncated |= f.truncated.is_some();
        files.push(f);
    }
    (files, truncated)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;
    use forge_git::{Hunk, Line};

    #[test]
    fn naming_helpers() {
        assert_eq!(slug("Fix the Bug!"), "fix-the-bug");
        assert_eq!(slug("  --ÄÖ--  "), "agent");
        assert_eq!(slug_or("", "worktree"), "worktree");
        assert_eq!(slug(&"x".repeat(100)).len(), MAX_SLUG);
        assert_eq!(slug("Feature-X"), slug("feature-x"));
        assert_eq!(short_id("0193b6a2-7c1d-7e00-8a1b-0123456789ab"), "456789ab");
        let h = path_hash(Path::new("/repo"));
        assert_eq!(h.len(), 16);
        assert_eq!(h, path_hash(Path::new("/repo")));
        assert_ne!(h, path_hash(Path::new("/repo2")));
        // FNV-1a 64 of the empty input is the offset basis: the hash is
        // fixed, not seeded per process.
        assert_eq!(path_hash(Path::new("")), "cbf29ce484222325");
    }

    fn patch(path: &str, lines: usize, line_len: usize) -> FilePatch {
        let text = "x".repeat(line_len);
        let n = u32::try_from(lines).unwrap();
        FilePatch {
            path: path.to_owned(),
            old_path: None,
            status: FileStatus::Modified,
            binary: false,
            old_mode: None,
            new_mode: None,
            similarity: None,
            additions: n,
            deletions: 0,
            hunks: vec![Hunk {
                old_start: 0,
                old_lines: 0,
                new_start: 1,
                new_lines: n,
                header: "fn main()".into(),
                lines: (0..lines)
                    .map(|k| Line {
                        kind: LineKind::Add,
                        text: text.clone(),
                        old_no: None,
                        new_no: Some(u32::try_from(k + 1).unwrap()),
                    })
                    .collect(),
            }],
            bytes: lines * (line_len + 2),
            truncated: false,
        }
    }

    fn cand(p: FilePatch) -> Candidate {
        Candidate {
            path: p.path.clone(),
            old_path: None,
            status: DiffFileStatus::Modified,
            patch: Some(p),
        }
    }

    #[test]
    fn hunk_header_is_rebuilt() {
        let h = map_hunks(patch("a", 1, 1).hunks);
        assert_eq!(h[0].header, "@@ -0,0 +1,1 @@ fn main()");
        assert_eq!(h[0].lines[0].kind, DiffLineKind::Add);
        assert_eq!(h[0].lines[0].new_no, Some(1));
    }

    #[test]
    fn budgets_keep_replies_under_a_frame() {
        // Many medium files: the total hunk budget cuts in.
        let cands: Vec<Candidate> = (0..40)
            .map(|i| cand(patch(&format!("f{i}"), 1000, 60)))
            .collect();
        let (files, truncated) = build_files(cands, false);
        assert!(truncated);
        assert_eq!(files.len(), 40);
        assert!(files[0].hunks.is_some());
        assert!(
            files
                .iter()
                .any(|f| f.truncated == Some(true) && f.hunks.is_none())
        );
        let size = json_len(&files);
        assert!(
            size < forge_protocol::frame::MAX_FRAME_LEN - 64 * 1024,
            "{size}"
        );

        // One file over the per-file line limit.
        let (files, truncated) = build_files(vec![cand(patch("big", 6000, 1))], false);
        assert!(truncated);
        assert_eq!(files[0].hunks, None);
        assert_eq!(files[0].truncated, Some(true));
        assert_eq!(files[0].additions, 6000);

        // Summary only: counts, no hunks, nothing truncated.
        let (files, truncated) = build_files(vec![cand(patch("a", 3, 1))], true);
        assert!(!truncated);
        assert_eq!((files[0].additions, files[0].hunks.as_ref()), (3, None));

        // Too many files.
        let cands: Vec<Candidate> = (0..DIFF_MAX_FILES + 5)
            .map(|i| cand(patch(&format!("f{i}"), 1, 1)))
            .collect();
        let (files, truncated) = build_files(cands, true);
        assert!(truncated);
        assert_eq!(files.len(), DIFF_MAX_FILES);

        // Long paths: the metadata budget cuts in.
        let cands: Vec<Candidate> = (0..1000)
            .map(|i| cand(patch(&format!("{i}{}", "p".repeat(4000)), 1, 1)))
            .collect();
        let (files, truncated) = build_files(cands, true);
        assert!(truncated);
        assert!(files.len() < 100);
        assert!(json_len(&files) <= DIFF_MAX_META_JSON);
    }

    #[test]
    fn type_change_blocks_merge() {
        let mut a = patch("link", 1, 1);
        a.status = FileStatus::Deleted;
        a.additions = 0;
        a.deletions = 1;
        let b = patch("link", 1, 1);
        let m = merge_patches(vec![a, b, patch("other", 1, 1)]);
        let l = &m["link"];
        assert_eq!(l.status, FileStatus::TypeChanged);
        assert_eq!((l.additions, l.deletions, l.hunks.len()), (1, 1, 2));
        assert_eq!(m["other"].status, FileStatus::Modified);
    }

    #[test]
    fn diff_path_rules() {
        assert!(check_diff_paths(vec!["a/b.txt".into(), "c d".into()]).is_ok());
        for bad in ["", "/etc/passwd", "../x", "a/../b", "./a"] {
            assert!(check_diff_paths(vec![bad.into()]).is_err(), "{bad}");
        }
        assert!(check_diff_paths(vec!["a".into(); DIFF_MAX_PATHS + 1]).is_err());
    }

    #[tokio::test]
    async fn store_round_trip_modes_and_corruption() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let ws = dir.path().join("workspace");
        let store = ProjectStore::load(&ws).await;
        assert_eq!(
            std::fs::metadata(&ws).unwrap().permissions().mode() & 0o777,
            0o700
        );
        {
            let mut data = store.data.lock().await;
            data.projects.push(StoredProject {
                path: "/r".into(),
                name: "r".into(),
                added_at: 1.0,
                default_base: None,
                worktrees: BTreeMap::from([(
                    "/w".to_owned(),
                    WorktreeRecord {
                        base_ref: Some("main".into()),
                        managed: true,
                        created_branch: Some("forge/x".into()),
                        created_at: 2.0,
                    },
                )]),
            });
            store.save(&data).await.unwrap();
        }
        let file = ws.join(STORE_NAME);
        assert_eq!(
            std::fs::metadata(&file).unwrap().permissions().mode() & 0o777,
            0o600
        );
        let v: serde_json::Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
        assert_eq!(v["version"], 1);
        assert_eq!(v["projects"][0]["addedAt"], 1.0);
        assert_eq!(
            v["projects"][0]["worktrees"]["/w"],
            json!({"baseRef": "main", "managed": true, "createdBranch": "forge/x", "createdAt": 2.0})
        );
        let again = ProjectStore::load(&ws).await;
        assert_eq!(*again.data.lock().await, *store.data.lock().await);

        std::fs::write(&file, b"{not json").unwrap();
        let fresh = ProjectStore::load(&ws).await;
        assert!(fresh.data.lock().await.projects.is_empty());
        assert!(ws.join("projects.json.bad").exists());

        std::fs::write(&file, br#"{"version": 99, "projects": []}"#).unwrap();
        let fresh = ProjectStore::load(&ws).await;
        assert_eq!(fresh.data.lock().await.version, STORE_VERSION);
    }

    #[test]
    fn store_limits_on_load() {
        let mut f = StoreFile::default();
        for i in 0..(MAX_PROJECTS + 3) {
            f.projects.push(StoredProject {
                path: format!("/p{i}"),
                name: "p".into(),
                added_at: 0.0,
                default_base: None,
                worktrees: (0..20)
                    .map(|k| {
                        (
                            format!("/p{i}/w{k}"),
                            WorktreeRecord {
                                base_ref: None,
                                managed: true,
                                created_branch: None,
                                created_at: 0.0,
                            },
                        )
                    })
                    .collect(),
            });
        }
        f.enforce_limits();
        assert_eq!(f.projects.len(), MAX_PROJECTS);
        assert_eq!(f.record_count(), MAX_WORKTREE_RECORDS);
    }
}
