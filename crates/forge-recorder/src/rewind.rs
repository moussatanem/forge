//! Rewind (D-052, D-061): restore a worktree to an earlier snapshot.
//!
//! The preview stages the current work tree and returns its tree id as the
//! confirmation token; the rewind stages again, refuses if the tree changed
//! ([`ShadowError::RewindConflict`]), saves the current state as a safety
//! commit (`refs/forge/safety/<run>/<seq>`), then switches the work tree with
//! a two-tree `read-tree -m -u current target`: only files tracked in either
//! tree change; ignored files and nested repositories are left alone. The
//! chain is re-parented on the target snapshot so later snapshots and blame
//! continue from it.

use forge_protocol::workspace::DiffFileStat;

use crate::shadow::{
    CommitKind, Shadow, ShadowError, ShadowResult, SnapshotLimits, Staged, StepTag, WorktreeShadow,
    safety_ref,
};

/// What a rewind would do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RewindPlan {
    /// Current tree id: pass it back to [`rewind`].
    pub confirm_token: String,
    /// Files that would change (current → target).
    pub files: Vec<DiffFileStat>,
    /// Tree the work tree would be restored to.
    pub target_tree: String,
}

/// A confirmed rewind.
#[derive(Debug, Clone)]
pub struct RewindRequest {
    /// Snapshot commit to restore.
    pub target_commit: String,
    /// Token from [`rewind_preview`].
    pub confirm_token: String,
    /// The `rewind` step being recorded (its run and seq name the safety
    /// ref and tag the re-parented chain commit).
    pub rewind_tag: StepTag,
    /// Time, milliseconds since the Unix epoch.
    pub at_ms: Option<f64>,
    /// Extra exclude patterns (as for snapshots).
    pub extra_excludes: Vec<String>,
}

/// Result of [`rewind`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RewindOutcome {
    /// Commit holding the state just before the rewind.
    pub safety_commit: String,
    /// New chain head (target tree, parented on the target snapshot).
    pub rewind_commit: String,
    /// Tree restored.
    pub target_tree: String,
    /// Files changed.
    pub files: Vec<DiffFileStat>,
}

async fn current_tree(
    shadow: &Shadow,
    wt: &WorktreeShadow,
    extra_excludes: &[String],
    limits: &SnapshotLimits,
) -> ShadowResult<String> {
    match shadow.stage(wt, extra_excludes, limits).await? {
        Staged::Tree { tree, .. } => Ok(tree),
        Staged::Skipped { reason } => Err(ShadowError::SnapshotUnavailable(format!(
            "the work tree cannot be snapshotted: {reason}"
        ))),
    }
}

/// Files a rewind of `wt` to `target_commit` would change, and the token
/// naming the current state.
pub async fn rewind_preview(
    shadow: &Shadow,
    wt: &WorktreeShadow,
    target_commit: &str,
    extra_excludes: &[String],
    limits: &SnapshotLimits,
) -> ShadowResult<RewindPlan> {
    let _gate = shadow.gate_shared().await;
    let _lock = shadow.lock_wt(wt).await;
    let target_tree = shadow.tree_of(target_commit).await?;
    let current = current_tree(shadow, wt, extra_excludes, limits).await?;
    let files = shadow.diff_stat(&current, &target_tree).await?;
    Ok(RewindPlan {
        confirm_token: current,
        files,
        target_tree,
    })
}

/// Restores `wt` to `req.target_commit` if it still matches the preview.
pub async fn rewind(
    shadow: &Shadow,
    wt: &WorktreeShadow,
    req: &RewindRequest,
    limits: &SnapshotLimits,
) -> ShadowResult<RewindOutcome> {
    let safety_name = safety_ref(&req.rewind_tag.run, req.rewind_tag.seq)?;
    let _gate = shadow.gate_shared().await;
    let _lock = shadow.lock_wt(wt).await;
    let target_commit = shadow.commit_id(&req.target_commit).await?.ok_or_else(|| {
        ShadowError::SnapshotUnavailable(format!("no snapshot {}", req.target_commit))
    })?;
    let target_tree = shadow.tree_of(&target_commit).await?;
    let current = current_tree(shadow, wt, &req.extra_excludes, limits).await?;
    if current != req.confirm_token {
        return Err(ShadowError::RewindConflict {
            expected: req.confirm_token.clone(),
            found: current,
        });
    }
    let files = shadow.diff_stat(&current, &target_tree).await?;

    // Safety snapshot of the current state (reuse the head when it matches).
    let head = shadow.chain_head(wt).await?;
    let safety_commit = match &head {
        Some(h) if shadow.tree_of(h).await? == current => h.clone(),
        _ => {
            let parents: Vec<&str> = head.iter().map(String::as_str).collect();
            shadow
                .commit(&current, &parents, CommitKind::Safety, &[], req.at_ms)
                .await?
        }
    };
    shadow
        .update_ref(&safety_name, &safety_commit, None)
        .await?;

    shadow.switch_tree(wt, &current, &target_tree).await?;

    let tags = std::slice::from_ref(&req.rewind_tag);
    let rewind_commit = shadow
        .commit(
            &target_tree,
            &[&target_commit],
            CommitKind::Rewind,
            tags,
            req.at_ms,
        )
        .await?;
    shadow
        .update_ref(
            &wt.chain_ref,
            &rewind_commit,
            Some(head.as_deref().unwrap_or("")),
        )
        .await?;
    shadow.update_run_refs(tags, &rewind_commit).await?;
    Ok(RewindOutcome {
        safety_commit,
        rewind_commit,
        target_tree,
        files,
    })
}
