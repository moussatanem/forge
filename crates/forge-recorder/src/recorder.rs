//! The recorder facade: wires the run logs ([`RunLog`]), the step coalescer
//! ([`Coalescer`]) and the shadow git store ([`ShadowStore`]) together.
//!
//! - [`Recorder::start_run`] writes the run header, records the baseline
//!   step and its snapshot, then starts one task per run that owns the run's
//!   [`Coalescer`]. [`Recorder::observe`] only queues: it never blocks.
//! - The run task logs steps as the coalescer completes them and takes the
//!   snapshots it asks for, serialised per worktree (the shadow's worktree
//!   lock). Requests attributed to steps that just completed (a tool call,
//!   an OSC 133 command, an explicit step) and turn-end requests are taken
//!   at once, so the next step's edits can never leak into them. Burst-end
//!   (terminal agents) and files-changed requests are debounced
//!   ([`Limits::snapshot_debounce`]); a debounced request is taken early
//!   when a request for other steps arrives, and is never merged with
//!   another step's request. When new activity starts, a waiting step
//!   request is taken at once and a waiting catch-up (no step) is dropped:
//!   the agent may already be writing, and a catch-up must never take a
//!   step's edits away from it. Catch-ups (`filesChanged`) during a turn
//!   are dropped too: the turn-end snapshot covers them.
//! - [`Recorder::end_run`] closes what is open, takes the final snapshot and
//!   only then writes the run's `end` record.
//!
//! Each run's shadow location is kept in a sidecar
//! `<root>/runs/<run>.shadow.json`, so diffs, rewind, export and GC work
//! after the run ended (even when its directory is gone, where possible).
//!
//! `RunLog` is synchronous; it is only called through `spawn_blocking`.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex as StdMutex, MutexGuard, OnceLock};
use std::time::Duration;

use forge_git::PatchSet;
use forge_protocol::agent::{AgentId, AgentStatus, AgentUpdate};
use forge_protocol::recorder::{
    Attribution, BlameOrigin, BlameResult, GcReport, MessageRole, RecorderExportResult,
    RewindPreview, RewindResult, RunId, RunInfo, RunStatus, SnapshotInfo, SnapshotState,
    StepDetail, StepDiffBase, StepInfo, StepKind, StepRef,
};
use serde::{Deserialize, Serialize};
use tokio::sync::{mpsc, oneshot};
use tokio::time::Instant;

use crate::blame::{BlameCache, BlameLimits, RawOrigin, blame_raw, resolve};
use crate::coalesce::{Coalesced, Coalescer, Observation, SnapshotRequest, SnapshotTrigger};
use crate::error::{RecorderError, Result};
use crate::export::{EXPORT_MAX_PATCH_BYTES, ExportInput, ExportStep, export_run};
use crate::fork::{ForkRequest, ForkSeed, prepare_fork};
use crate::gc::{GcOptions, GcRun, gc};
use crate::limits::Limits;
use crate::log::RunLog;
use crate::rewind::{RewindRequest, rewind, rewind_preview};
use crate::shadow::{
    CommitKind, Shadow, ShadowError, ShadowStore, SnapshotLimits, SnapshotSpec, Staged, StepTag,
    WorktreeShadow, chain_ref, path_hash,
};
use crate::summary::{ForkSummaryInput, fork_summary};
use crate::text::{cap_step_text, truncated};
use crate::{RunStart, new_run_id, now_ms};

/// Directory (under the recorder root) of default exports.
pub const EXPORTS_DIR: &str = "exports";

/// Something the recorder wants clients to know.
#[derive(Debug, Clone, PartialEq)]
pub enum RecorderEvent {
    /// A run started, ended or changed.
    RunChanged(RunInfo),
    /// A step was recorded (list form).
    StepAdded {
        /// Run.
        run: RunId,
        /// Step, text cut to [`Limits::list_text_bytes`].
        step: StepInfo,
    },
    /// A step changed (its snapshot was recorded; list form).
    StepUpdated {
        /// Run.
        run: RunId,
        /// Step, text cut to [`Limits::list_text_bytes`].
        step: StepInfo,
    },
}

/// Receiver of [`RecorderEvent`]s. Called from recorder tasks; must not
/// block.
pub type EventSink = Arc<dyn Fn(RecorderEvent) + Send + Sync>;

/// Which runs [`Recorder::runs`] lists.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RunFilter {
    /// Only this agent's runs.
    pub agent: Option<AgentId>,
    /// Only runs recorded in this directory (run dir or worktree path).
    pub worktree: Option<String>,
}

/// A fork directory prepared by [`Recorder::prepare_fork`]; hand it to
/// [`Recorder::start_run`] (in [`RunStart::fork`]) to start the fork run.
#[derive(Debug, Clone)]
pub struct PreparedFork {
    /// Id the fork run will have.
    pub run_id: RunId,
    /// Step the fork starts from.
    pub source: StepRef,
    /// Shadow repository holding the source snapshot (the fork run records
    /// into it as well, so blame crosses the fork).
    pub git_dir: PathBuf,
    /// The restored directory and the fork baseline snapshot.
    pub seed: ForkSeed,
}

/// Where a run's snapshots live (sidecar `<run>.shadow.json`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RunMeta {
    git_dir: PathBuf,
    dir: PathBuf,
    chain_ref: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    extra_excludes: Vec<String>,
}

enum Msg {
    Observe {
        at: f64,
        obs: Box<Observation>,
    },
    Rewind {
        target: String,
        to_seq: u32,
        token: String,
        reply: oneshot::Sender<Result<RewindResult>>,
    },
    Sync {
        reply: oneshot::Sender<()>,
    },
    Finish {
        at: f64,
        reply: oneshot::Sender<Option<RunInfo>>,
    },
}

struct Core {
    log: Arc<StdMutex<RunLog>>,
    store: ShadowStore,
    active: StdMutex<HashMap<RunId, mpsc::UnboundedSender<Msg>>>,
    meta: StdMutex<HashMap<RunId, RunMeta>>,
    blame_cache: BlameCache,
    /// Serialises rewinds of ended runs (active runs go through their task).
    ended_rewind: tokio::sync::Mutex<()>,
}

struct Inner {
    root: PathBuf,
    limits: Limits,
    core: std::result::Result<Core, String>,
    sink: OnceLock<EventSink>,
}

/// The flight recorder. Cheap to clone. See the module docs.
#[derive(Clone)]
pub struct Recorder {
    inner: Arc<Inner>,
}

impl std::fmt::Debug for Recorder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Recorder")
            .field("root", &self.inner.root)
            .field("disabled", &self.disabled_reason())
            .finish_non_exhaustive()
    }
}

fn lock<T>(m: &StdMutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn snapshot_limits(l: &Limits) -> SnapshotLimits {
    SnapshotLimits {
        max_file_bytes: l.max_file_bytes,
        max_snapshot_files: l.max_snapshot_files,
        max_snapshot_new_bytes: l.max_snapshot_new_bytes,
    }
}

fn skipped(reason: String) -> SnapshotInfo {
    SnapshotInfo {
        state: SnapshotState::Skipped,
        commit: None,
        tree: None,
        files: 0,
        insertions: 0,
        deletions: 0,
        skipped_paths: None,
        reason: Some(reason),
    }
}

fn has_commit(s: &SnapshotInfo) -> bool {
    matches!(s.state, SnapshotState::Taken | SnapshotState::Unchanged) && s.commit.is_some()
}

/// The snapshot commit giving the state after step `seq`: that of the
/// latest step at or before it that carries a snapshot.
fn target_of(run: &RunId, steps: &[StepInfo], seq: u32) -> Result<(u32, String)> {
    if !steps.iter().any(|s| s.seq == seq) {
        return Err(RecorderError::StepNotFound {
            run: run.clone(),
            seq,
        });
    }
    let latest = steps
        .iter()
        .rev()
        .filter(|s| s.seq <= seq)
        .find_map(|s| s.snapshot.as_ref().map(|i| (s.seq, i)));
    match latest {
        Some((at, i)) if has_commit(i) => Ok((at, i.commit.clone().unwrap_or_default())),
        Some((at, i)) => Err(ShadowError::SnapshotUnavailable(format!(
            "the snapshot of step {at} is {}",
            match i.state {
                SnapshotState::Pending => "not taken yet",
                SnapshotState::Skipped => "skipped",
                SnapshotState::Gced => "pruned",
                SnapshotState::Taken | SnapshotState::Unchanged => "missing",
            }
        ))
        .into()),
        None => Err(ShadowError::SnapshotUnavailable(format!(
            "no snapshot at or before step {seq}"
        ))
        .into()),
    }
}

/// Whether `obs` means new activity starts (a debounced snapshot must be
/// taken before it).
fn starts_activity(obs: &Observation) -> bool {
    match obs {
        Observation::PromptSent { .. } => true,
        Observation::Status(s) => matches!(s, AgentStatus::Working),
        Observation::Update(rec) => matches!(
            rec.update,
            AgentUpdate::UserMessage { .. } | AgentUpdate::ToolCall(_)
        ),
        _ => false,
    }
}

impl Recorder {
    /// Opens the recorder at `root` (`<data>/recorder`). When git is not
    /// usable the recorder is disabled (every method fails with
    /// [`RecorderError::Disabled`], `runs` is empty) rather than failing.
    pub async fn open(root: &Path, limits: Limits) -> Result<Self> {
        if let Err(reason) = forge_git::git_available().await {
            tracing::warn!(%reason, "flight recorder disabled");
            return Ok(Self::disabled(root, limits, reason));
        }
        let r = root.to_path_buf();
        let l = limits.clone();
        let log = tokio::task::spawn_blocking(move || RunLog::open(&r, l))
            .await
            .map_err(|e| RecorderError::Task(e.to_string()))??;
        Ok(Recorder {
            inner: Arc::new(Inner {
                root: root.to_path_buf(),
                limits,
                core: Ok(Core {
                    log: Arc::new(StdMutex::new(log)),
                    store: ShadowStore::new(root),
                    active: StdMutex::new(HashMap::new()),
                    meta: StdMutex::new(HashMap::new()),
                    blame_cache: BlameCache::new(),
                    ended_rewind: tokio::sync::Mutex::new(()),
                }),
                sink: OnceLock::new(),
            }),
        })
    }

    /// A disabled recorder.
    pub fn disabled(root: &Path, limits: Limits, reason: impl Into<String>) -> Self {
        Recorder {
            inner: Arc::new(Inner {
                root: root.to_path_buf(),
                limits,
                core: Err(reason.into()),
                sink: OnceLock::new(),
            }),
        }
    }

    /// Why the recorder is disabled, if it is.
    pub fn disabled_reason(&self) -> Option<&str> {
        self.inner.core.as_ref().err().map(String::as_str)
    }

    /// Sets where events go (once; later calls are ignored).
    pub fn set_sink(&self, sink: EventSink) {
        let _ = self.inner.sink.set(sink);
    }

    /// The recorder root.
    pub fn root(&self) -> &Path {
        &self.inner.root
    }

    /// Limits in use.
    pub fn limits(&self) -> &Limits {
        &self.inner.limits
    }

    fn core(&self) -> Result<&Core> {
        self.inner.core()
    }

    /// Starts recording a run: header, baseline step and snapshot, and the
    /// run task. With [`RunStart::fork`], the prepared fork baseline is
    /// used instead of a new snapshot.
    pub async fn start_run(&self, mut s: RunStart) -> Result<RunInfo> {
        let core = self.core()?;
        let fork = s.fork.take();
        let id = fork
            .as_ref()
            .map(|f| f.run_id.clone())
            .unwrap_or_else(new_run_id);
        let dir = tokio::fs::canonicalize(&s.dir)
            .await
            .map_err(|e| RecorderError::Invalid(format!("{}: {e}", s.dir.display())))?;
        s.dir = dir.clone();
        if fork.is_some() && s.forked_from.is_none() {
            s.forked_from = fork.as_ref().map(|f| f.source.clone());
        }
        let excludes = s.extra_excludes.clone();
        let (shadow, wt) = match &fork {
            Some(f) => (
                core.store.open_git_dir(&f.git_dir).await?,
                f.seed.worktree.clone(),
            ),
            None => {
                let shadow = core.store.open_for(&dir).await?;
                let wt = shadow.worktree(&dir).await?;
                (shadow, wt)
            }
        };
        let meta = RunMeta {
            git_dir: shadow.git_dir().to_path_buf(),
            dir: wt.dir.clone(),
            chain_ref: wt.chain_ref.clone(),
            extra_excludes: excludes.clone(),
        };
        self.write_meta(&id, &meta).await?;
        let mode = s.mode();
        let started_at = s.started_at;
        let info = s.into_info(id.clone());
        self.inner.with_log(move |log| log.create_run(info)).await?;

        let mut co = Coalescer::new(mode, dir.to_string_lossy().into_owned(), &self.inner.limits);
        let out = co.baseline(started_at);
        let ctx = RunCtx {
            inner: self.inner.clone(),
            id: id.clone(),
            shadow,
            wt,
            excludes,
        };
        let steps: Vec<StepInfo> = out.steps.into_iter().map(|d| d.step).collect();
        ctx.append_steps(steps).await?;
        let baseline = match fork {
            Some(f) => (f.seed.baseline.info, Vec::new()),
            None => {
                let req = SnapshotRequest {
                    trigger: SnapshotTrigger::Baseline,
                    at: started_at,
                    seqs: vec![1],
                };
                (ctx.snapshot(&req, CommitKind::Baseline).await.0, Vec::new())
            }
        };
        let info = ctx.record(&[1], baseline.0, baseline.1).await?;
        let (tx, rx) = mpsc::unbounded_channel();
        lock(&core.active).insert(id.clone(), tx);
        let last = info.clone();
        tokio::spawn(run_task(ctx, co, rx, last));
        self.inner.emit(RecorderEvent::RunChanged(info.clone()));
        tracing::info!(run = %id, dir = %dir.display(), "recording run");
        Ok(info)
    }

    /// Queues an observation for an active run (ignored for unknown or
    /// ended runs). Never blocks.
    pub fn observe(&self, run: &RunId, o: Observation) {
        self.observe_at(run, now_ms(), o);
    }

    /// [`observe`](Self::observe) with an explicit time.
    pub fn observe_at(&self, run: &RunId, at: f64, o: Observation) {
        let Ok(core) = self.core() else { return };
        if let Some(tx) = lock(&core.active).get(run) {
            let _ = tx.send(Msg::Observe {
                at,
                obs: Box::new(o),
            });
        }
    }

    /// Waits until everything observed so far for `run` is logged and its
    /// pending snapshots are taken.
    pub async fn sync(&self, run: &RunId) {
        let Ok(core) = self.core() else { return };
        let tx = lock(&core.active).get(run).cloned();
        if let Some(tx) = tx {
            let (reply, rx) = oneshot::channel();
            if tx.send(Msg::Sync { reply }).is_ok() {
                let _ = rx.await;
            }
        }
    }

    /// Ends an active run: closes open steps, takes the final snapshot, then
    /// writes the `end` record. Returns the final info (`None` when the run
    /// was not active).
    pub async fn end_run(&self, run: &RunId) -> Option<RunInfo> {
        let core = self.core().ok()?;
        let tx = lock(&core.active).remove(run)?;
        let (reply, rx) = oneshot::channel();
        tx.send(Msg::Finish {
            at: now_ms(),
            reply,
        })
        .ok()?;
        rx.await.ok().flatten()
    }

    /// Ends every active run (daemon shutdown).
    pub async fn end_all(&self) {
        let Ok(core) = self.core() else { return };
        let runs: Vec<RunId> = lock(&core.active).keys().cloned().collect();
        for r in runs {
            self.end_run(&r).await;
        }
    }

    /// Runs, oldest first.
    pub fn runs(&self, f: &RunFilter) -> Vec<RunInfo> {
        let Ok(core) = self.core() else {
            return Vec::new();
        };
        lock(&core.log).runs(f.agent.as_ref(), f.worktree.as_deref())
    }

    /// One run.
    pub fn run(&self, run: &RunId) -> Result<RunInfo> {
        let core = self.core()?;
        lock(&core.log)
            .run(run)
            .cloned()
            .ok_or_else(|| RecorderError::RunNotFound(run.clone()))
    }

    /// A page of steps with `seq > since` (text cut for lists) and whether
    /// more follow.
    pub async fn steps(
        &self,
        run: &RunId,
        since: Option<u32>,
        limit: usize,
        kinds: Option<Vec<StepKind>>,
    ) -> Result<(Vec<StepInfo>, bool)> {
        let run = run.clone();
        self.inner
            .with_log(move |log| log.list_steps(&run, since, limit, kinds.as_deref()))
            .await
    }

    /// One step, in full.
    pub async fn step(&self, run: &RunId, seq: u32) -> Result<StepInfo> {
        let run = run.clone();
        self.inner.with_log(move |log| log.step(&run, seq)).await
    }

    /// Every step of a run.
    pub async fn all_steps(&self, run: &RunId) -> Result<Vec<StepInfo>> {
        let run = run.clone();
        self.inner
            .with_log(move |log| log.steps(&run).map(<[StepInfo]>::to_vec))
            .await
    }

    /// Patch of step `seq`'s snapshot: what it changed (`previous`) or how
    /// the work tree differs from it now (`current`). At most `max_bytes` of
    /// patch text are read.
    pub async fn step_diff(
        &self,
        run: &RunId,
        seq: u32,
        against: StepDiffBase,
        max_bytes: usize,
    ) -> Result<PatchSet> {
        let step = self.step(run, seq).await?;
        let Some(snap) = step.snapshot.as_ref().filter(|s| has_commit(s)) else {
            return Err(
                ShadowError::SnapshotUnavailable(format!("step {seq} has no snapshot")).into(),
            );
        };
        let commit = snap.commit.clone().unwrap_or_default();
        let meta = self.meta(run).await?;
        let shadow = self.core()?.store.open_git_dir(&meta.git_dir).await?;
        match against {
            StepDiffBase::Previous => {
                if snap.state == SnapshotState::Unchanged {
                    return Ok(PatchSet::default());
                }
                let base = match shadow.commit_id(&format!("{commit}^")).await? {
                    Some(p) => p,
                    None => shadow.cmd().empty_tree().await?,
                };
                Ok(shadow
                    .cmd()
                    .diff_trees(&base, &commit, &[], max_bytes)
                    .await?)
            }
            StepDiffBase::Current => {
                let wt = worktree_of(&shadow, &meta).await?;
                let current =
                    current_tree(&shadow, &wt, &meta.extra_excludes, &self.inner.limits).await?;
                Ok(shadow
                    .cmd()
                    .diff_trees(&commit, &current, &[], max_bytes)
                    .await?)
            }
        }
    }

    /// What rewinding the run's directory to the state after step `seq`
    /// would change, with the confirmation token. `blockedBy` is the
    /// caller's to fill.
    pub async fn rewind_preview(&self, run: &RunId, seq: u32) -> Result<RewindPreview> {
        let steps = self.all_steps(run).await?;
        let (_, target) = target_of(run, &steps, seq)?;
        let meta = self.meta(run).await?;
        let shadow = self.core()?.store.open_git_dir(&meta.git_dir).await?;
        let wt = worktree_of(&shadow, &meta).await?;
        let plan = rewind_preview(
            &shadow,
            &wt,
            &target,
            &meta.extra_excludes,
            &snapshot_limits(&self.inner.limits),
        )
        .await?;
        Ok(RewindPreview {
            confirm_token: plan.confirm_token,
            files: plan.files,
            blocked_by: None,
        })
    }

    /// Rewinds the run's directory to the state after step `seq` if it
    /// still matches the preview `token`; records a `rewind` step. Whether
    /// the agent is busy is the caller's check.
    pub async fn rewind(&self, run: &RunId, seq: u32, token: &str) -> Result<RewindResult> {
        let core = self.core()?;
        let steps = self.all_steps(run).await?;
        let (_, target) = target_of(run, &steps, seq)?;
        let tx = lock(&core.active).get(run).cloned();
        if let Some(tx) = tx {
            let (reply, rx) = oneshot::channel();
            if tx
                .send(Msg::Rewind {
                    target: target.clone(),
                    to_seq: seq,
                    token: token.to_owned(),
                    reply,
                })
                .is_ok()
                && let Ok(r) = rx.await
            {
                return r;
            }
            // The run ended meanwhile: rewind it as an ended run.
        }
        let _guard = core.ended_rewind.lock().await;
        let steps = self.all_steps(run).await?;
        let next = steps.last().map_or(1, |s| s.seq.saturating_add(1));
        let meta = self.meta(run).await?;
        let shadow = core.store.open_git_dir(&meta.git_dir).await?;
        let wt = worktree_of(&shadow, &meta).await?;
        let ctx = RunCtx {
            inner: self.inner.clone(),
            id: run.clone(),
            shadow,
            wt,
            excludes: meta.extra_excludes.clone(),
        };
        let turn = steps.last().map_or(0, |s| s.turn);
        let (step, result) = ctx.do_rewind(&target, seq, token, next, turn).await?;
        let r = run.clone();
        let stored = self
            .inner
            .with_log(move |log| log.append_step_any(&r, step))
            .await?;
        self.inner.emit(RecorderEvent::StepAdded {
            run: run.clone(),
            step: self.inner.list_form(stored),
        });
        if let Ok(info) = self.run(run) {
            self.inner.emit(RecorderEvent::RunChanged(info));
        }
        Ok(result)
    }

    /// Restores the state after step `seq` of `run` into `target` (an
    /// existing directory: a fresh worktree at the run's base commit or an
    /// empty directory) and commits the fork baseline. Start the fork run
    /// with the result.
    pub async fn prepare_fork(
        &self,
        run: &RunId,
        seq: u32,
        target: &Path,
        extra_excludes: Vec<String>,
    ) -> Result<PreparedFork> {
        let core = self.core()?;
        let steps = self.all_steps(run).await?;
        let (_, source_commit) = target_of(run, &steps, seq)?;
        let meta = self.meta(run).await?;
        let shadow = core.store.open_git_dir(&meta.git_dir).await?;
        let run_id = new_run_id();
        let seed = prepare_fork(
            &shadow,
            target,
            &ForkRequest {
                source_commit,
                baseline_tag: StepTag::new(&run_id, 1),
                at_ms: Some(now_ms()),
                extra_excludes,
            },
            &snapshot_limits(&self.inner.limits),
        )
        .await?;
        Ok(PreparedFork {
            run_id,
            source: StepRef {
                run_id: run.clone(),
                seq,
            },
            git_dir: meta.git_dir,
            seed,
        })
    }

    /// The deterministic fork summary of `run` at step `seq` (files from the
    /// shadow when available).
    pub async fn fork_summary(&self, run: &RunId, seq: u32) -> Result<String> {
        let info = self.run(run)?;
        let steps = self.all_steps(run).await?;
        let files = self.files_since_baseline(run, &steps, seq).await.ok();
        Ok(fork_summary(ForkSummaryInput {
            run: &info,
            steps: &steps,
            seq,
            files: files.as_deref(),
            max_bytes: self.inner.limits.fork_summary_max_bytes,
        }))
    }

    async fn files_since_baseline(
        &self,
        run: &RunId,
        steps: &[StepInfo],
        seq: u32,
    ) -> Result<Vec<String>> {
        let (_, to) = target_of(run, steps, seq)?;
        let base = steps
            .iter()
            .find(|s| s.kind == StepKind::Baseline)
            .and_then(|s| s.snapshot.as_ref())
            .filter(|s| has_commit(s))
            .and_then(|s| s.commit.clone())
            .ok_or_else(|| ShadowError::SnapshotUnavailable("no baseline".into()))?;
        let meta = self.meta(run).await?;
        let shadow = self.core()?.store.open_git_dir(&meta.git_dir).await?;
        Ok(shadow
            .diff_stat(&base, &to)
            .await?
            .into_iter()
            .map(|s| s.path)
            .collect())
    }

    /// Blames `rel` (relative to `dir`, a recorded worktree) as it is now.
    pub async fn blame(&self, dir: &Path, rel: &str) -> Result<BlameResult> {
        let core = self.core()?;
        let dir = tokio::fs::canonicalize(dir)
            .await
            .map_err(|e| RecorderError::Invalid(format!("{}: {e}", dir.display())))?;
        // The shadow runs in this directory recorded into (a fork outside
        // any repository records into its source's shadow), else the
        // project's.
        let recorded = lock(&core.log)
            .runs(None, Some(&dir.to_string_lossy()))
            .last()
            .map(|r| r.id.clone());
        let git_dir = match recorded {
            Some(run) => match self.meta(&run).await {
                Ok(m) => m.git_dir,
                Err(_) => core.store.git_dir_for(&dir).await?,
            },
            None => core.store.git_dir_for(&dir).await?,
        };
        let limits = BlameLimits {
            max_file_bytes: self.inner.limits.blame_max_file_bytes,
            timeout: self.inner.limits.blame_timeout,
        };
        if tokio::fs::metadata(&git_dir).await.is_err() {
            // Never recorded: every line is unrecorded.
            crate::shadow::check_rel_path(rel)?;
            let content = tokio::fs::read(dir.join(rel))
                .await
                .map_err(|e| RecorderError::Invalid(format!("{rel}: {e}")))?;
            let lines = u32::try_from(
                content.iter().filter(|b| **b == b'\n').count()
                    + usize::from(!content.is_empty() && content.last() != Some(&b'\n')),
            )
            .unwrap_or(u32::MAX);
            let raw = crate::blame::RawBlame {
                path: rel.to_owned(),
                ranges: if lines == 0 {
                    Vec::new()
                } else {
                    vec![crate::blame::RawRange {
                        start: 1,
                        end: lines,
                        origin: RawOrigin::Unrecorded,
                    }]
                },
            };
            return Ok(resolve(&raw, |_| None));
        }
        let shadow = core.store.open_git_dir(&git_dir).await?;
        let wt = shadow.worktree(&dir).await?;
        let raw = blame_raw(&shadow, &wt, rel, &limits, &core.blame_cache).await?;
        let mut wanted: Vec<StepTag> = Vec::new();
        for r in &raw.ranges {
            if let RawOrigin::Commit { tags, .. } = &r.origin
                && let Some(t) = tags.first()
                && !wanted.contains(t)
            {
                wanted.push(t.clone());
            }
        }
        let prompt_max = self.inner.limits.blame_prompt_max_bytes;
        let origins: HashMap<StepTag, BlameOrigin> = self
            .inner
            .with_log(move |log| {
                let mut out = HashMap::new();
                for t in wanted {
                    let Some(info) = log.run(&t.run).cloned() else {
                        continue;
                    };
                    let Ok(step) = log.step(&t.run, t.seq) else {
                        continue;
                    };
                    let prompt = step
                        .prompt_seq
                        .and_then(|p| log.step(&t.run, p).ok())
                        .and_then(|p| match p.detail {
                            StepDetail::Message {
                                role: MessageRole::User,
                                text,
                            } => Some(truncated(&text, prompt_max).0),
                            _ => None,
                        });
                    let reasoning = match &step.detail {
                        StepDetail::ToolCall { reasoning, .. } => reasoning.clone(),
                        _ => None,
                    };
                    out.insert(
                        t.clone(),
                        BlameOrigin::Step {
                            run_id: t.run.clone(),
                            seq: t.seq,
                            kind: step.kind,
                            title: step.title,
                            agent_id: info.agent_id,
                            agent_name: info.agent_name,
                            harness_id: info.harness_id,
                            at: step.at,
                            prompt,
                            reasoning,
                        },
                    );
                }
                Ok(out)
            })
            .await?;
        Ok(resolve(&raw, |tags| {
            tags.first().and_then(|t| origins.get(t)).cloned()
        }))
    }

    /// Exports a run to `<dest>/<run>.forge-run.jsonl` (default
    /// `<root>/exports`).
    pub async fn export(&self, run: &RunId, dest: Option<&Path>) -> Result<RecorderExportResult> {
        let core = self.core()?;
        let info = self.run(run)?;
        let steps = self.all_steps(run).await?;
        let meta = self.meta(run).await?;
        let shadow = core.store.open_git_dir(&meta.git_dir).await?;
        let dest = match dest {
            Some(d) if d.is_absolute() => d.to_path_buf(),
            Some(d) => {
                return Err(RecorderError::Invalid(format!(
                    "export directory {} is not absolute",
                    d.display()
                )));
            }
            None => self.inner.root.join(EXPORTS_DIR),
        };
        let base_tree = steps
            .iter()
            .find(|s| s.kind == StepKind::Baseline)
            .and_then(|s| s.snapshot.as_ref())
            .filter(|s| has_commit(s))
            .and_then(|s| s.tree.clone());
        let input = ExportInput {
            run_id: run.clone(),
            run: serde_json::to_value(&info)?,
            steps: steps
                .iter()
                .map(|s| {
                    Ok(ExportStep {
                        seq: s.seq,
                        record: serde_json::to_value(s)?,
                        tree: s
                            .snapshot
                            .as_ref()
                            .filter(|i| has_commit(i))
                            .and_then(|i| i.tree.clone()),
                    })
                })
                .collect::<Result<Vec<_>>>()?,
            base_tree,
            exported_at_ms: now_ms(),
            max_patch_bytes: EXPORT_MAX_PATCH_BYTES,
        };
        Ok(export_run(&shadow, &input, &dest).await?)
    }

    /// Prunes old or excess ended runs' snapshots (D-064).
    pub async fn gc(&self, dry_run: bool) -> Result<GcReport> {
        let core = self.core()?;
        let runs = lock(&core.log).runs(None, None);
        let mut gc_runs = Vec::new();
        for r in &runs {
            let Ok(meta) = self.meta(&r.id).await else {
                continue;
            };
            gc_runs.push(GcRun {
                run: r.id.clone(),
                ended_at_ms: (r.status == RunStatus::Ended)
                    .then(|| r.ended_at.unwrap_or(r.started_at)),
                git_dir: meta.git_dir,
                chain_ref: Some(meta.chain_ref),
            });
        }
        let opts = GcOptions {
            now_ms: now_ms(),
            max_age: self.inner.limits.ended_run_max_age,
            soft_cap_bytes: self.inner.limits.shadow_soft_cap_bytes,
            dry_run,
        };
        let outcome = gc(&core.store, &gc_runs, &opts).await?;
        if !dry_run && !outcome.pruned.is_empty() {
            let pruned = outcome.pruned.clone();
            self.inner
                .with_log(move |log| {
                    for r in &pruned {
                        if let Err(e) = log.record_gc(r, &[]) {
                            tracing::warn!(run = %r, error = %e, "cannot record pruned snapshots");
                        }
                    }
                    Ok(())
                })
                .await?;
            tracing::info!(runs = outcome.pruned.len(), "recorder gc pruned runs");
        }
        Ok(outcome.report)
    }

    fn meta_path(&self, run: &RunId) -> PathBuf {
        self.inner
            .root
            .join(crate::log::RUNS_DIR)
            .join(format!("{}.shadow.json", run.0))
    }

    async fn write_meta(&self, run: &RunId, meta: &RunMeta) -> Result<()> {
        let path = self.meta_path(run);
        let bytes = serde_json::to_vec(meta)?;
        tokio::task::spawn_blocking(move || -> std::io::Result<()> {
            let mut o = std::fs::OpenOptions::new();
            o.write(true).create(true).truncate(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                o.mode(0o600);
            }
            let mut f = o.open(&path)?;
            std::io::Write::write_all(&mut f, &bytes)?;
            f.sync_all()
        })
        .await
        .map_err(|e| RecorderError::Task(e.to_string()))??;
        lock(&self.core()?.meta).insert(run.clone(), meta.clone());
        Ok(())
    }

    async fn meta(&self, run: &RunId) -> Result<RunMeta> {
        let core = self.core()?;
        if let Some(m) = lock(&core.meta).get(run) {
            return Ok(m.clone());
        }
        let info = self.run(run)?;
        let meta = match tokio::fs::read(self.meta_path(run)).await {
            Ok(bytes) => serde_json::from_slice::<RunMeta>(&bytes)?,
            Err(_) => {
                // No sidecar: derive it from the run's directory.
                let dir = tokio::fs::canonicalize(&info.dir)
                    .await
                    .map_err(|e| ShadowError::SnapshotUnavailable(format!("{}: {e}", info.dir)))?;
                RunMeta {
                    git_dir: core.store.git_dir_for(&dir).await?,
                    chain_ref: chain_ref(&path_hash(&dir)),
                    dir,
                    extra_excludes: Vec::new(),
                }
            }
        };
        lock(&core.meta).insert(run.clone(), meta.clone());
        Ok(meta)
    }
}

impl Inner {
    fn core(&self) -> Result<&Core> {
        self.core
            .as_ref()
            .map_err(|r| RecorderError::Disabled(r.clone()))
    }

    fn emit(&self, ev: RecorderEvent) {
        if let Some(s) = self.sink.get() {
            s(ev);
        }
    }

    fn list_form(&self, mut s: StepInfo) -> StepInfo {
        cap_step_text(&mut s, self.limits.list_text_bytes);
        s
    }

    async fn with_log<T, F>(&self, f: F) -> Result<T>
    where
        T: Send + 'static,
        F: FnOnce(&mut RunLog) -> Result<T> + Send + 'static,
    {
        let log = self.core()?.log.clone();
        tokio::task::spawn_blocking(move || f(&mut lock(&log)))
            .await
            .map_err(|e| RecorderError::Task(e.to_string()))?
    }
}

async fn worktree_of(shadow: &Shadow, meta: &RunMeta) -> Result<WorktreeShadow> {
    shadow.worktree(&meta.dir).await.map_err(|e| {
        RecorderError::from(ShadowError::SnapshotUnavailable(format!(
            "the run's directory {} is not available: {e}",
            meta.dir.display()
        )))
    })
}

async fn current_tree(
    shadow: &Shadow,
    wt: &WorktreeShadow,
    excludes: &[String],
    limits: &Limits,
) -> Result<String> {
    let _gate = shadow.gate_shared().await;
    let _lock = shadow.lock_wt(wt).await;
    match shadow.stage(wt, excludes, &snapshot_limits(limits)).await? {
        Staged::Tree { tree, .. } => Ok(tree),
        Staged::Skipped { reason } => Err(ShadowError::SnapshotUnavailable(format!(
            "the work tree cannot be snapshotted: {reason}"
        ))
        .into()),
    }
}

/// What a run task needs.
struct RunCtx {
    inner: Arc<Inner>,
    id: RunId,
    shadow: Arc<Shadow>,
    wt: WorktreeShadow,
    excludes: Vec<String>,
}

impl RunCtx {
    /// Logs completed steps and announces them.
    async fn append_steps(&self, steps: Vec<StepInfo>) -> Result<()> {
        if steps.is_empty() {
            return Ok(());
        }
        let run = self.id.clone();
        let stored = self
            .inner
            .with_log(move |log| {
                let mut out = Vec::with_capacity(steps.len());
                for s in steps {
                    out.push(log.append_step(&run, s)?);
                }
                Ok(out)
            })
            .await?;
        for s in stored {
            self.inner.emit(RecorderEvent::StepAdded {
                run: self.id.clone(),
                step: self.inner.list_form(s),
            });
        }
        Ok(())
    }

    /// Takes a snapshot for `req` (errors become a `skipped` snapshot).
    async fn snapshot(
        &self,
        req: &SnapshotRequest,
        kind: CommitKind,
    ) -> (SnapshotInfo, Vec<String>) {
        let spec = SnapshotSpec {
            tags: req
                .seqs
                .iter()
                .map(|&s| StepTag::new(&self.id, s))
                .collect(),
            kind,
            at_ms: Some(req.at),
            extra_excludes: self.excludes.clone(),
            parent: None,
        };
        match self
            .shadow
            .snapshot(&self.wt, &spec, &snapshot_limits(&self.inner.limits))
            .await
        {
            Ok(o) => (o.info, o.changed),
            Err(e) => {
                tracing::warn!(run = %self.id, error = %e, "snapshot failed");
                (skipped(format!("snapshot failed: {e}")), Vec::new())
            }
        }
    }

    /// Records a snapshot for `seqs` and announces the updated steps.
    /// Returns the run as it is now.
    async fn record(
        &self,
        seqs: &[u32],
        info: SnapshotInfo,
        paths: Vec<String>,
    ) -> Result<RunInfo> {
        let run = self.id.clone();
        let seqs = seqs.to_vec();
        let (steps, info) = self
            .inner
            .with_log(move |log| {
                let steps = log.record_snapshot(&run, &seqs, info, paths)?;
                let info = log
                    .run(&run)
                    .cloned()
                    .ok_or_else(|| RecorderError::RunNotFound(run.clone()))?;
                Ok((steps, info))
            })
            .await?;
        for s in steps {
            self.inner.emit(RecorderEvent::StepUpdated {
                run: self.id.clone(),
                step: self.inner.list_form(s),
            });
        }
        Ok(info)
    }

    /// Takes and records the snapshot for `req`.
    async fn take(&self, req: &SnapshotRequest) -> Option<RunInfo> {
        let (info, changed) = self.snapshot(req, CommitKind::Step).await;
        if req.seqs.is_empty() {
            return None;
        }
        match self.record(&req.seqs, info, changed).await {
            Ok(run) => Some(run),
            Err(e) => {
                tracing::warn!(run = %self.id, error = %e, "cannot record snapshot");
                None
            }
        }
    }

    /// Performs a rewind tagged with step `seq` and builds its step.
    async fn do_rewind(
        &self,
        target: &str,
        to_seq: u32,
        token: &str,
        seq: u32,
        turn: u32,
    ) -> Result<(StepInfo, RewindResult)> {
        let at = now_ms();
        let out = rewind(
            &self.shadow,
            &self.wt,
            &RewindRequest {
                target_commit: target.to_owned(),
                confirm_token: token.to_owned(),
                rewind_tag: StepTag::new(&self.id, seq),
                at_ms: Some(at),
                extra_excludes: self.excludes.clone(),
            },
            &snapshot_limits(&self.inner.limits),
        )
        .await?;
        let mut paths: Vec<String> = out.files.iter().map(|f| f.path.clone()).collect();
        paths.sort();
        paths.dedup();
        let step = StepInfo {
            seq,
            at,
            end_at: None,
            kind: StepKind::Rewind,
            turn,
            title: format!("Rewind to step {to_seq}"),
            detail: StepDetail::Rewind {
                to_seq,
                safety_commit: out.safety_commit.clone(),
            },
            snapshot: Some(SnapshotInfo {
                state: SnapshotState::Taken,
                commit: Some(out.rewind_commit.clone()),
                tree: Some(out.target_tree.clone()),
                files: u32::try_from(out.files.len()).unwrap_or(u32::MAX),
                insertions: out
                    .files
                    .iter()
                    .fold(0u32, |a, f| a.saturating_add(f.additions)),
                deletions: out
                    .files
                    .iter()
                    .fold(0u32, |a, f| a.saturating_add(f.deletions)),
                skipped_paths: None,
                reason: None,
            }),
            paths,
            attribution: Some(Attribution::Exact),
            covered_seqs: None,
            prompt_seq: None,
            truncated: None,
        };
        tracing::info!(run = %self.id, to_seq, seq, "rewound");
        Ok((
            step,
            RewindResult {
                rewind_seq: seq,
                safety_commit: out.safety_commit,
            },
        ))
    }
}

/// A debounced snapshot request.
struct Pending {
    req: SnapshotRequest,
    deadline: Instant,
}

/// State of one run task.
struct Task {
    ctx: RunCtx,
    co: Coalescer,
    pending: Option<Pending>,
    in_turn: bool,
    last: RunInfo,
}

impl Task {
    fn debounce(&self) -> Duration {
        self.ctx.inner.limits.snapshot_debounce
    }

    fn changed(&mut self, run: Option<RunInfo>) {
        if let Some(run) = run
            && (run.step_count != self.last.step_count
                || run.head_seq != self.last.head_seq
                || run.status != self.last.status)
        {
            self.last = run.clone();
            self.ctx.inner.emit(RecorderEvent::RunChanged(run));
        }
    }

    /// New activity starts: a waiting catch-up is dropped (the agent may
    /// already be writing; the next step's snapshot covers it), a waiting
    /// step snapshot is taken now.
    async fn activity(&mut self) {
        if self.pending.as_ref().is_some_and(|p| p.req.seqs.is_empty()) {
            self.pending = None;
        } else {
            self.flush().await;
        }
    }

    async fn flush(&mut self) {
        if let Some(p) = self.pending.take() {
            let run = self.ctx.take(&p.req).await;
            self.changed(run);
        }
    }

    async fn schedule(&mut self, req: SnapshotRequest) {
        if req.trigger == SnapshotTrigger::FilesChanged && self.in_turn {
            // The turn-end snapshot covers it; taking it now could catch a
            // step's edits before the step completes.
            return;
        }
        let immediate = matches!(
            req.trigger,
            SnapshotTrigger::ToolCall
                | SnapshotTrigger::Command
                | SnapshotTrigger::Explicit
                | SnapshotTrigger::Baseline
                | SnapshotTrigger::TurnEnd
        );
        if let Some(p) = &self.pending {
            if req.seqs.is_empty() || p.req.seqs == req.seqs {
                // Same step set (or a catch-up): one snapshot covers both.
                if immediate {
                    self.flush().await;
                }
                return;
            }
            if p.req.seqs.is_empty() {
                // A catch-up waiting: this snapshot covers it.
                self.pending = None;
            } else {
                // Another step set: never merged; take the waiting one now.
                self.flush().await;
            }
        }
        if immediate {
            let run = self.ctx.take(&req).await;
            self.changed(run);
        } else {
            self.pending = Some(Pending {
                req,
                deadline: Instant::now() + self.debounce(),
            });
        }
    }

    async fn apply(&mut self, out: Coalesced) {
        let steps: Vec<StepInfo> = out.steps.into_iter().map(|d| d.step).collect();
        let added = !steps.is_empty();
        if let Err(e) = self.ctx.append_steps(steps).await {
            tracing::warn!(run = %self.ctx.id, error = %e, "cannot log steps");
        }
        for req in out.snapshots {
            self.schedule(req).await;
        }
        if added {
            let id = self.ctx.id.clone();
            let run = self
                .ctx
                .inner
                .with_log(move |log| Ok(log.run(&id).cloned()))
                .await;
            self.changed(run.ok().flatten());
        }
    }

    async fn rewind(&mut self, target: &str, to_seq: u32, token: &str) -> Result<RewindResult> {
        self.flush().await;
        let seq = self.co.next_seq();
        let (step, result) = self
            .ctx
            .do_rewind(target, to_seq, token, seq, self.co.turn())
            .await?;
        // Keep the coalescer's numbering in step with the logged rewind.
        let pushed = self.co.push_step(
            step.at,
            StepKind::Rewind,
            step.title.clone(),
            step.detail.clone(),
            step.paths.clone(),
            false,
        );
        debug_assert_eq!(pushed.steps.first().map(|d| d.step.seq), Some(seq));
        self.ctx.append_steps(vec![step]).await?;
        let id = self.ctx.id.clone();
        let run = self
            .ctx
            .inner
            .with_log(move |log| Ok(log.run(&id).cloned()))
            .await;
        self.changed(run.ok().flatten());
        Ok(result)
    }
}

async fn run_task(ctx: RunCtx, co: Coalescer, mut rx: mpsc::UnboundedReceiver<Msg>, last: RunInfo) {
    let mut t = Task {
        ctx,
        co,
        pending: None,
        in_turn: false,
        last,
    };
    loop {
        let deadline = t.pending.as_ref().map(|p| p.deadline);
        let msg = tokio::select! {
            m = rx.recv() => m,
            () = async {
                match deadline {
                    Some(d) => tokio::time::sleep_until(d).await,
                    None => std::future::pending().await,
                }
            } => {
                t.flush().await;
                continue;
            }
        };
        match msg {
            None => {
                // The recorder dropped the run without ending it (shutdown
                // without `end_all`): leave the log active; it is ended on
                // the next open.
                t.flush().await;
                break;
            }
            Some(Msg::Observe { at, obs }) => {
                if starts_activity(&obs) {
                    t.activity().await;
                }
                if let Observation::Status(s) = &*obs {
                    t.in_turn = matches!(s, AgentStatus::Working | AgentStatus::WaitingApproval);
                }
                let out = t.co.observe(at, *obs);
                t.apply(out).await;
            }
            Some(Msg::Rewind {
                target,
                to_seq,
                token,
                reply,
            }) => {
                let r = t.rewind(&target, to_seq, &token).await;
                let _ = reply.send(r);
            }
            Some(Msg::Sync { reply }) => {
                t.flush().await;
                let _ = reply.send(());
            }
            Some(Msg::Finish { at, reply }) => {
                t.in_turn = false;
                let out = t.co.finish(at);
                t.apply(out).await;
                t.flush().await;
                let id = t.ctx.id.clone();
                let ended = t.ctx.inner.with_log(move |log| log.end_run(&id, at)).await;
                let info = match ended {
                    Ok(info) => {
                        t.ctx.inner.emit(RecorderEvent::RunChanged(info.clone()));
                        Some(info)
                    }
                    Err(e) => {
                        tracing::warn!(run = %t.ctx.id, error = %e, "cannot end run");
                        None
                    }
                };
                tracing::info!(run = %t.ctx.id, "run ended");
                let _ = reply.send(info);
                break;
            }
        }
    }
}
