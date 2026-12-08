//! `workspace.*` methods: projects (git repositories the user added) and their
//! worktrees, plus a read-only diff of a worktree against its base.
//!
//! Identity: projects and worktrees are keyed by the canonical absolute path
//! the daemon returns (no separate ids). A project's `path` is its main
//! worktree; a worktree's `path` is the workspace tag used by
//! `SessionCreateParams::workspace`, `SessionInfo::workspace` and
//! `AgentInfo::workspace`.

use serde::{Deserialize, Serialize};

/// A git repository added to the sidebar.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct Project {
    /// Canonical absolute path of the main worktree (the project key).
    pub path: String,
    /// Display name (the main worktree's directory name).
    pub name: String,
    /// When it was added, milliseconds since the Unix epoch.
    pub added_at: f64,
    /// Default base ref for new worktrees and diffs, when one is recorded.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub default_base: Option<String>,
}

/// Lifecycle state of a worktree as seen by the daemon.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub enum WorktreeState {
    /// `workspace.worktrees.create` accepted it; `git worktree add` is running.
    Creating,
    /// Present on disk and usable.
    Ready,
    /// Creation failed (see `error`); stays listed until dismissed with
    /// `workspace.worktrees.remove`.
    Failed,
    /// Being removed.
    Removing,
}

/// One worktree of a project.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct WorktreeEntry {
    /// Project (main worktree path) it belongs to.
    pub project: String,
    /// Canonical absolute path (the workspace key).
    pub path: String,
    /// Checked-out branch; absent when HEAD is detached (or not known yet).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub branch: Option<String>,
    /// Short commit sha of HEAD, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub head: Option<String>,
    /// `true` for the project's main worktree.
    pub is_main: bool,
    /// `true` when Forge created it (only those can be removed from the app).
    pub managed: bool,
    /// Base ref recorded at creation, when Forge created it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub base_ref: Option<String>,
    /// Lifecycle state.
    pub state: WorktreeState,
    /// Id of the in-flight create operation (state `creating`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub op_id: Option<String>,
    /// Why creation failed (state `failed`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub error: Option<String>,
    /// Number of modified + untracked files; only with
    /// `workspace.worktrees.list {status: true}`, absent if it could not be
    /// computed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub changed_files: Option<u32>,
    /// `git worktree lock`ed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub locked: Option<bool>,
    /// Its directory is gone (`git worktree prune` would drop it).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub prunable: Option<bool>,
}

/// `workspace.detect` result: whether a directory is inside a git repository.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct RepoDetection {
    /// Canonical absolute path that was inspected.
    pub path: String,
    /// `true` when `path` is inside a git work tree.
    pub is_repo: bool,
    /// Top level of the work tree containing `path`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub root: Option<String>,
    /// Main worktree of the repository (the project key it would get).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub main_worktree: Option<String>,
    /// Branch checked out at `root`, unless HEAD is detached.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub branch: Option<String>,
    /// Project path, when the repository is already a project.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub project: Option<String>,
}

/// How a file differs from the base.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub enum DiffFileStatus {
    /// New file.
    Added,
    /// Content (or mode) changed.
    Modified,
    /// Removed.
    Deleted,
    /// Renamed (possibly edited); see `oldPath`.
    Renamed,
    /// Copied from `oldPath`.
    Copied,
    /// File type changed (e.g. file to symlink).
    TypeChanged,
    /// Not tracked by git (shown as all-added).
    Untracked,
}

/// Kind of a diff line.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub enum DiffLineKind {
    /// Unchanged line.
    Context,
    /// Added line.
    Add,
    /// Deleted line.
    Del,
    /// `\ No newline at end of file` marker for the preceding line.
    NoNewline,
}

/// One line of a hunk.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct DiffLine {
    /// Line kind.
    pub kind: DiffLineKind,
    /// Text without the leading `+`/`-`/space and without the newline
    /// (invalid UTF-8 replaced).
    pub text: String,
    /// Line number in the base (context and deleted lines).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub old_no: Option<u32>,
    /// Line number in the worktree (context and added lines).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub new_no: Option<u32>,
}

/// One hunk of a file diff.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct DiffHunk {
    /// First line in the base.
    pub old_start: u32,
    /// Line count in the base.
    pub old_lines: u32,
    /// First line in the worktree.
    pub new_start: u32,
    /// Line count in the worktree.
    pub new_lines: u32,
    /// The `@@ ... @@` header line, including any section heading.
    pub header: String,
    /// The lines.
    pub lines: Vec<DiffLine>,
}

/// One changed file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct DiffFile {
    /// Path relative to the worktree root (the new path for renames).
    pub path: String,
    /// Previous path (renames and copies).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub old_path: Option<String>,
    /// How it changed.
    pub status: DiffFileStatus,
    /// Binary content (no hunks).
    pub binary: bool,
    /// Added lines.
    pub additions: u32,
    /// Deleted lines.
    pub deletions: u32,
    /// Hunks; absent with `summaryOnly`, for binary files, or when the file
    /// was over budget (`truncated`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub hunks: Option<Vec<DiffHunk>>,
    /// Hunks were omitted because of the size budget; fetch again with
    /// `paths: [path]`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub truncated: Option<bool>,
}

/// Counts for one changed file, without hunks.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct DiffFileStat {
    /// Path relative to the worktree root (the new path for renames).
    pub path: String,
    /// Previous path (renames and copies).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub old_path: Option<String>,
    /// How it changed.
    pub status: DiffFileStatus,
    /// Binary content.
    pub binary: bool,
    /// Added lines.
    pub additions: u32,
    /// Deleted lines.
    pub deletions: u32,
}

/// `workspace.diff` result: the worktree (working tree, index and untracked
/// files) against the merge base of `base` and HEAD.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct WorktreeDiff {
    /// Worktree path.
    pub worktree: String,
    /// Base ref that was used.
    pub base: String,
    /// Full sha of the merge base the diff is taken against.
    pub merge_base: String,
    /// Changed files.
    pub files: Vec<DiffFile>,
    /// Some files or hunks were left out because of the size budget.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub truncated: Option<bool>,
}

/// `workspace.detect` parameters.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceDetectParams {
    /// Directory to inspect.
    pub path: String,
}

/// `workspace.projects.add` parameters.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct ProjectAddParams {
    /// Any directory inside the repository; the project is keyed by its main
    /// worktree. Adding an existing project returns it unchanged.
    pub path: String,
}

/// `workspace.projects.remove` parameters.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct ProjectRemoveParams {
    /// Project path. Only forgets the project; nothing is deleted on disk.
    pub path: String,
}

/// `workspace.worktrees.list` parameters.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct WorktreeListParams {
    /// Only this project's worktrees; all projects when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub project: Option<String>,
    /// Also compute `changedFiles` (slower).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub status: Option<bool>,
}

/// `workspace.worktrees.create` parameters. The result (state `creating`,
/// with `opId`) is returned once the request is validated; `worktreeUpdated`
/// then reports `ready` or `failed`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct WorktreeCreateParams {
    /// Project path.
    pub project: String,
    /// Display name, used for the directory and default branch name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub name: Option<String>,
    /// New branch to create; defaults to `forge/<name>-<short id>`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub branch: Option<String>,
    /// Ref to branch from; defaults to the project's default base.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub base: Option<String>,
}

/// `workspace.worktrees.remove` parameters. Only worktrees Forge created can
/// be removed; a `failed` entry is dismissed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct WorktreeRemoveParams {
    /// Worktree path.
    pub path: String,
    /// Remove even with uncommitted changes or live agents/sessions in it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub force: Option<bool>,
    /// Also delete its branch (only when Forge created the branch).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub delete_branch: Option<bool>,
}

/// `workspace.diff` parameters.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceDiffParams {
    /// Worktree path.
    pub worktree: String,
    /// Base ref; defaults to the recorded base, then `origin/HEAD`,
    /// `main`/`master`, `HEAD`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub base: Option<String>,
    /// Only these paths (relative to the worktree root).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub paths: Option<Vec<String>>,
    /// File list and counts only, no hunks.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub summary_only: Option<bool>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn enum_spellings() {
        assert_eq!(
            serde_json::to_value(DiffFileStatus::TypeChanged).unwrap(),
            json!("typeChanged")
        );
        assert_eq!(
            serde_json::to_value(DiffLineKind::NoNewline).unwrap(),
            json!("noNewline")
        );
        assert_eq!(
            serde_json::to_value(WorktreeState::Creating).unwrap(),
            json!("creating")
        );
    }

    #[test]
    fn optionals_absent_on_the_wire() {
        let p: WorktreeListParams = serde_json::from_value(json!({})).unwrap();
        assert_eq!(p, WorktreeListParams::default());
        assert_eq!(serde_json::to_value(&p).unwrap(), json!({}));
        let p: WorkspaceDiffParams = serde_json::from_value(json!({"worktree": "/w"})).unwrap();
        assert_eq!((p.base, p.paths, p.summary_only), (None, None, None));
    }
}
