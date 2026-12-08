//! Shadow garbage collection (D-064): prune ended runs older than the age
//! limit, then, while the shadow storage is over its soft cap, the oldest
//! remaining ended runs; pruning deletes the run's refs (run head, safety
//! refs, and the worktree chain once every run recorded on it is pruned),
//! then `git gc --prune=now` drops what nothing reaches any more.
//!
//! Snapshots still reachable from a kept run (an older run on the same
//! worktree chain, or the source of a kept fork) stay: they are the kept
//! run's history.
//!
//! The space a set of runs would free is estimated with `git rev-list
//! --objects --disk-usage <their refs> --not <every other ref>`.

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use forge_protocol::recorder::{GcReport, RunId};

use crate::shadow::{Shadow, ShadowResult, ShadowStore, io_err, run_ref, trim_out};

/// Timeout of `git gc` on one shadow.
const GC_TIMEOUT: Duration = Duration::from_secs(30 * 60);

/// A run known to the recorder, as GC sees it.
#[derive(Debug, Clone)]
pub struct GcRun {
    /// Run.
    pub run: RunId,
    /// End time, milliseconds since the Unix epoch (`None`: still active,
    /// never pruned).
    pub ended_at_ms: Option<f64>,
    /// Shadow git dir holding its snapshots.
    pub git_dir: PathBuf,
    /// Chain ref of the worktree it recorded.
    pub chain_ref: Option<String>,
}

/// GC settings.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GcOptions {
    /// Current time, milliseconds since the Unix epoch.
    pub now_ms: f64,
    /// Ended runs older than this are pruned.
    pub max_age: Duration,
    /// Shadow storage soft cap, bytes.
    pub soft_cap_bytes: u64,
    /// Only report.
    pub dry_run: bool,
}

/// Result of [`gc`].
#[derive(Debug, Clone, PartialEq)]
pub struct GcOutcome {
    /// Protocol report.
    pub report: GcReport,
    /// Runs pruned (or that would be).
    pub pruned: Vec<RunId>,
}

/// Total size of the files under `dir` (symlinks not followed).
pub async fn dir_size(dir: &Path) -> u64 {
    let dir = dir.to_path_buf();
    tokio::task::spawn_blocking(move || {
        let mut total: u64 = 0;
        let mut stack = vec![dir];
        while let Some(d) = stack.pop() {
            let Ok(rd) = std::fs::read_dir(&d) else {
                continue;
            };
            for entry in rd.flatten() {
                let Ok(meta) = entry.path().symlink_metadata() else {
                    continue;
                };
                if meta.is_dir() {
                    stack.push(entry.path());
                } else {
                    total = total.saturating_add(meta.len());
                }
            }
        }
        total
    })
    .await
    .unwrap_or(0)
}

/// Refs of `shadow` that pruning `runs` deletes.
async fn refs_to_delete(
    shadow: &Shadow,
    runs: &BTreeSet<RunId>,
    chains: &BTreeSet<String>,
) -> ShadowResult<Vec<String>> {
    let out = shadow
        .cmd()
        .run(["for-each-ref", "--format=%(refname)", "refs/forge/"])
        .await?;
    let all: HashSet<String> = String::from_utf8_lossy(&out)
        .lines()
        .map(str::to_owned)
        .collect();
    let mut del = Vec::new();
    for run in runs {
        let r = run_ref(run)?;
        if all.contains(&r) {
            del.push(r);
        }
        let prefix = format!("refs/forge/safety/{run}/");
        let mut safety: Vec<String> = all
            .iter()
            .filter(|n| n.starts_with(&prefix))
            .cloned()
            .collect();
        safety.sort();
        del.extend(safety);
    }
    for c in chains {
        if all.contains(c) {
            del.push(c.clone());
        }
    }
    Ok(del)
}

/// Bytes only reachable from `del` (0 when git cannot tell).
async fn exclusive_usage(shadow: &Shadow, del: &[String]) -> u64 {
    if del.is_empty() {
        return 0;
    }
    let Ok(out) = shadow
        .cmd()
        .run(["for-each-ref", "--format=%(refname)"])
        .await
    else {
        return 0;
    };
    let delete: HashSet<&String> = del.iter().collect();
    let mut input = String::new();
    for d in del {
        input.push_str(d);
        input.push('\n');
    }
    input.push_str("--not\n");
    for r in String::from_utf8_lossy(&out).lines() {
        if !delete.contains(&r.to_owned()) {
            input.push_str(r);
            input.push('\n');
        }
    }
    match shadow
        .cmd()
        .run_with_stdin(
            ["rev-list", "--objects", "--disk-usage", "--stdin"],
            input.into_bytes(),
        )
        .await
    {
        Ok(out) => trim_out(&out).parse().unwrap_or(0),
        Err(e) => {
            tracing::debug!(error = %e, "shadow disk usage estimate failed");
            0
        }
    }
}

/// Per shadow: the runs to prune there and the chains that go with them.
#[derive(Debug, Default)]
struct Plan {
    runs: BTreeSet<RunId>,
    chains: BTreeSet<String>,
}

fn chains_freed(all: &[GcRun], git_dir: &Path, pruned: &BTreeSet<RunId>) -> BTreeSet<String> {
    let mut by_chain: BTreeMap<&str, bool> = BTreeMap::new();
    for r in all.iter().filter(|r| r.git_dir == git_dir) {
        if let Some(c) = &r.chain_ref {
            let gone = pruned.contains(&r.run);
            by_chain
                .entry(c)
                .and_modify(|all_gone| *all_gone &= gone)
                .or_insert(gone);
        }
    }
    by_chain
        .into_iter()
        .filter(|(_, gone)| *gone)
        .map(|(c, _)| c.to_owned())
        .collect()
}

/// Chains freed by pruning `pruned` in the shadow at `dir`, and the bytes
/// that would free.
async fn estimate(
    all: &[GcRun],
    dir: &Path,
    pruned: &BTreeSet<RunId>,
    shadow: &Shadow,
) -> ShadowResult<(BTreeSet<String>, u64)> {
    let chains = chains_freed(all, dir, pruned);
    let del = refs_to_delete(shadow, pruned, &chains).await?;
    Ok((chains, exclusive_usage(shadow, &del).await))
}

/// Prunes runs as described in the module docs.
pub async fn gc(store: &ShadowStore, runs: &[GcRun], opts: &GcOptions) -> ShadowResult<GcOutcome> {
    let bytes_before = dir_size(store.root()).await;
    let shadow_before = dir_size(&store.shadow_dir()).await;

    let mut ended: Vec<&GcRun> = runs.iter().filter(|r| r.ended_at_ms.is_some()).collect();
    ended.sort_by(|a, b| {
        let (a, b) = (a.ended_at_ms.unwrap_or(0.0), b.ended_at_ms.unwrap_or(0.0));
        a.total_cmp(&b)
    });
    let max_age_ms = opts.max_age.as_secs_f64() * 1000.0;

    let mut plans: BTreeMap<PathBuf, Plan> = BTreeMap::new();
    let mut shadows: BTreeMap<PathBuf, Arc<Shadow>> = BTreeMap::new();
    let mut pruned: Vec<RunId> = Vec::new();
    let mut rest: Vec<&GcRun> = Vec::new();
    for r in ended {
        let age = opts.now_ms - r.ended_at_ms.unwrap_or(opts.now_ms);
        if age > max_age_ms {
            plans
                .entry(r.git_dir.clone())
                .or_default()
                .runs
                .insert(r.run.clone());
            pruned.push(r.run.clone());
        } else {
            rest.push(r);
        }
    }
    for dir in runs.iter().map(|r| r.git_dir.clone()) {
        if !shadows.contains_key(&dir) && tokio::fs::metadata(&dir).await.is_ok() {
            shadows.insert(dir.clone(), store.open_git_dir(&dir).await?);
        }
    }

    // Estimated bytes freed, per shadow.
    let mut freed: BTreeMap<PathBuf, u64> = BTreeMap::new();
    for (dir, plan) in plans.iter_mut() {
        if let Some(s) = shadows.get(dir) {
            let (chains, bytes) = estimate(runs, dir, &plan.runs, s).await?;
            plan.chains = chains;
            freed.insert(dir.clone(), bytes);
        }
    }
    for r in rest {
        let total: u64 = freed.values().sum();
        if shadow_before.saturating_sub(total) <= opts.soft_cap_bytes {
            break;
        }
        let plan = plans.entry(r.git_dir.clone()).or_default();
        plan.runs.insert(r.run.clone());
        pruned.push(r.run.clone());
        if let Some(s) = shadows.get(&r.git_dir) {
            let (chains, bytes) = estimate(runs, &r.git_dir, &plan.runs, s).await?;
            plan.chains = chains;
            freed.insert(r.git_dir.clone(), bytes);
        }
    }

    if opts.dry_run {
        let total: u64 = freed.values().sum();
        return Ok(GcOutcome {
            report: GcReport {
                runs_pruned: u32::try_from(pruned.len()).unwrap_or(u32::MAX),
                bytes_before: bytes_before as f64,
                bytes_after: bytes_before.saturating_sub(total) as f64,
            },
            pruned,
        });
    }

    for (dir, plan) in &plans {
        let Some(shadow) = shadows.get(dir) else {
            continue;
        };
        let _gate = shadow.gate_exclusive().await;
        let del = refs_to_delete(shadow, &plan.runs, &plan.chains).await?;
        if del.is_empty() {
            continue;
        }
        let mut input = String::new();
        for r in &del {
            input.push_str("delete ");
            input.push_str(r);
            input.push('\n');
        }
        shadow
            .cmd()
            .run_with_stdin(["update-ref", "--stdin"], input.into_bytes())
            .await?;
        for c in &plan.chains {
            if let Some(hash) = c.strip_prefix("refs/forge/wt/") {
                for sub in ["forge/index", "forge/excludes"] {
                    let p = shadow.git_dir().join(sub).join(hash);
                    if let Err(e) = tokio::fs::remove_file(&p).await
                        && e.kind() != std::io::ErrorKind::NotFound
                    {
                        return Err(io_err(p.display(), e));
                    }
                }
            }
        }
        shadow
            .cmd()
            .timeout(GC_TIMEOUT)
            .run(["gc", "--prune=now", "--quiet"])
            .await?;
    }
    let bytes_after = dir_size(store.root()).await;
    Ok(GcOutcome {
        report: GcReport {
            runs_pruned: u32::try_from(pruned.len()).unwrap_or(u32::MAX),
            bytes_before: bytes_before as f64,
            bytes_after: bytes_after as f64,
        },
        pruned,
    })
}
