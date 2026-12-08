//! Fork preparation (D-062): restore a snapshot into a fresh directory (a new
//! git worktree at the run's base commit, or an empty directory) and record
//! the fork run's baseline commit parented on the source snapshot, so blame
//! follows lines back across the fork.

use std::path::Path;

use crate::shadow::{
    CommitKind, Shadow, ShadowError, ShadowResult, SnapshotLimits, SnapshotOutcome, SnapshotSpec,
    Staged, StepTag, WorktreeShadow, run_ref,
};

/// What [`prepare_fork`] needs.
#[derive(Debug, Clone)]
pub struct ForkRequest {
    /// Snapshot commit the fork starts from.
    pub source_commit: String,
    /// Baseline step of the fork run (normally `seq` 1).
    pub baseline_tag: StepTag,
    /// Time, milliseconds since the Unix epoch.
    pub at_ms: Option<f64>,
    /// Extra exclude patterns (e.g. the primer file).
    pub extra_excludes: Vec<String>,
}

/// A prepared fork directory.
#[derive(Debug, Clone)]
pub struct ForkSeed {
    /// The fork directory, recorded into the shadow.
    pub worktree: WorktreeShadow,
    /// Source snapshot commit (full id).
    pub source_commit: String,
    /// Tree restored.
    pub tree: String,
    /// The fork run's baseline snapshot (state `taken`, parented on
    /// `source_commit`).
    pub baseline: SnapshotOutcome,
}

/// Restores `req.source_commit` into `target` (an existing directory: a fresh
/// worktree or an empty directory) and commits the fork baseline.
///
/// The target's current content is staged first (temporary snapshot S0),
/// then a two-tree `read-tree -m -u S0 source` makes it match the source:
/// files of the base checkout that the source lacks are removed, the others
/// written.
pub async fn prepare_fork(
    shadow: &Shadow,
    target: &Path,
    req: &ForkRequest,
    limits: &SnapshotLimits,
) -> ShadowResult<ForkSeed> {
    run_ref(&req.baseline_tag.run)?;
    let wt = shadow.worktree(target).await?;
    let _gate = shadow.gate_shared().await;
    let _lock = shadow.lock_wt(&wt).await;
    let source_commit = shadow.commit_id(&req.source_commit).await?.ok_or_else(|| {
        ShadowError::SnapshotUnavailable(format!("no snapshot {}", req.source_commit))
    })?;
    let tree = shadow.tree_of(&source_commit).await?;
    let s0 = match shadow.stage(&wt, &req.extra_excludes, limits).await? {
        Staged::Tree { tree, .. } => tree,
        Staged::Skipped { reason } => {
            return Err(ShadowError::SnapshotUnavailable(format!(
                "the fork directory cannot be snapshotted: {reason}"
            )));
        }
    };
    if s0 != tree {
        shadow.switch_tree(&wt, &s0, &tree).await?;
    }
    let baseline = shadow
        .snapshot_locked(
            &wt,
            &SnapshotSpec {
                tags: vec![req.baseline_tag.clone()],
                kind: CommitKind::Baseline,
                at_ms: req.at_ms,
                extra_excludes: req.extra_excludes.clone(),
                parent: Some(source_commit.clone()),
            },
            limits,
        )
        .await?;
    Ok(ForkSeed {
        worktree: wt,
        source_commit,
        tree,
        baseline,
    })
}
