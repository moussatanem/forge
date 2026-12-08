//! Flight recorder service (D-055..D-064): records every agent as a run
//! (started before the agent launches, ended when it exits), feeds it what
//! the daemon observes (transcript updates, status changes, prompts sent,
//! resolved inbox items, OSC 133 command blocks from agent terminals,
//! changed files), publishes `recorder` events, serves the `recorder.*`
//! methods and runs GC (at startup and every 6 hours).
//!
//! Fork orchestration: a run recorded in a known project forks into a new
//! managed project worktree at the run's base commit (so the sidebar shows
//! it); otherwise into `<data>/forks/<id>`. The snapshot is restored there,
//! a new agent is created with the deterministic fork summary as its first
//! prompt (or as `forge-fork-context.md` for harnesses that cannot take
//! one), and its run starts with `forkedFrom`.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use forge_protocol::agent::{
    AgentCreateParams, AgentId, AgentLocation, AgentStatus, HarnessKind, WorktreeInfo,
};
use forge_protocol::event::Event;
use forge_protocol::recorder::{
    BlameResult, GcReport, RECORDER_STEPS_DEFAULT_LIMIT, RECORDER_STEPS_MAX_LIMIT,
    RecorderBlameParams, RecorderDiffResult, RecorderExportParams, RecorderExportResult,
    RecorderForkParams, RecorderForkResult, RecorderGcParams, RecorderRewindConfirmParams,
    RecorderRewindParams, RecorderRunsParams, RecorderStepDiffParams, RecorderStepParams,
    RecorderStepsParams, RecorderStepsResult, RewindPreview, RewindResult, RunId, RunInfo,
    StepDiffBase, StepInfo,
};
use forge_protocol::rpc::{ErrorCode, RpcError};
use forge_protocol::workspace::WorktreeCreateParams;
use forge_pty::osc133::CommandTracker;
use forge_recorder::shadow::ShadowError;
use forge_recorder::{
    Limits, Observation, PreparedFork, Recorder, RecorderError, RecorderEvent, RunFilter, RunStart,
    fork_prompt,
};
use tokio::sync::broadcast;

use crate::agent_mgr::{AgentManager, CreateExtra};
use crate::limits::DIFF_PATCH_READ_BYTES;
use crate::session_mgr::{OutputTap, SessionManager, lock, now_ms};
use crate::workspace::{Workspace, short_id, slug_or};

/// Exclude pattern of the fork primer file in fork runs' snapshots.
const PRIMER_EXCLUDE: &str = "/forge-fork-context.md";

fn err(code: ErrorCode, msg: impl Into<String>) -> RpcError {
    RpcError::new(code, msg)
}

/// Maps a recorder error to its protocol error.
pub(crate) fn rpc_err(e: RecorderError) -> RpcError {
    let msg = e.to_string();
    let code = match e {
        RecorderError::RunNotFound(_) => ErrorCode::RunNotFound,
        RecorderError::StepNotFound { .. } => ErrorCode::StepNotFound,
        RecorderError::Shadow(ShadowError::SnapshotUnavailable(_)) => {
            ErrorCode::SnapshotUnavailable
        }
        RecorderError::Shadow(ShadowError::RewindConflict { .. }) => ErrorCode::RewindConflict,
        RecorderError::Shadow(ShadowError::Invalid(_)) | RecorderError::Invalid(_) => {
            ErrorCode::InvalidParams
        }
        _ => ErrorCode::RecorderError,
    };
    err(code, msg)
}

/// The daemon's flight recorder.
pub(crate) struct RecorderSvc {
    rec: Recorder,
    /// Run recording each agent.
    runs: Mutex<HashMap<AgentId, RunId>>,
    /// `<data>/forks`.
    forks_dir: PathBuf,
}

impl std::fmt::Debug for RecorderSvc {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RecorderSvc")
            .field("rec", &self.rec)
            .field("runs", &lock(&self.runs).len())
            .finish_non_exhaustive()
    }
}

/// What the agent manager tells the recorder about a new agent.
#[derive(Debug)]
pub(crate) struct AgentRun {
    pub(crate) agent_id: AgentId,
    pub(crate) agent_name: String,
    pub(crate) harness_id: String,
    pub(crate) harness_kind: HarnessKind,
    pub(crate) dir: PathBuf,
    pub(crate) worktree: Option<WorktreeInfo>,
    pub(crate) fork: Option<PreparedFork>,
    pub(crate) extra_excludes: Vec<String>,
}

impl RecorderSvc {
    /// Opens the recorder at `dir` (`<data>/recorder`); disabled (with the
    /// reason logged) when git is missing or the store cannot be opened.
    pub(crate) async fn open(
        dir: &Path,
        forks_dir: PathBuf,
        events: broadcast::Sender<Event>,
    ) -> Arc<Self> {
        Self::open_with(dir, forks_dir, events, Limits::default()).await
    }

    pub(crate) async fn open_with(
        dir: &Path,
        forks_dir: PathBuf,
        events: broadcast::Sender<Event>,
        limits: Limits,
    ) -> Arc<Self> {
        let rec = match Recorder::open(dir, limits.clone()).await {
            Ok(r) => r,
            Err(e) => {
                tracing::warn!(error = %e, "flight recorder disabled");
                Recorder::disabled(dir, limits, e.to_string())
            }
        };
        rec.set_sink(Arc::new(move |ev| {
            let ev = match ev {
                RecorderEvent::RunChanged(run) => Event::RecorderRunChanged { run },
                RecorderEvent::StepAdded { run, step } => {
                    Event::RecorderStepAdded { run_id: run, step }
                }
                RecorderEvent::StepUpdated { run, step } => {
                    Event::RecorderStepUpdated { run_id: run, step }
                }
            };
            // No subscribers is fine.
            let _ = events.send(ev);
        }));
        Arc::new(RecorderSvc {
            rec,
            runs: Mutex::new(HashMap::new()),
            forks_dir,
        })
    }

    /// Hooks the recorder into the agent manager (transcript, status,
    /// prompts), the inbox (resolutions) and agent terminals (OSC 133).
    pub(crate) fn wire(self: &Arc<Self>, agents: &AgentManager, sessions: &SessionManager) {
        if self.rec.disabled_reason().is_some() {
            return;
        }
        agents.set_recorder(self.clone());
        let me = self.clone();
        agents
            .inbox()
            .set_observer(Arc::new(move |item, resolution| {
                me.observe(
                    &item.agent_id,
                    Observation::Permission {
                        item: item.clone(),
                        resolution: *resolution,
                    },
                );
            }));
        let me = Arc::downgrade(self);
        sessions.set_tap_observer(Arc::new(move |agent, tap| {
            tokio::spawn(scan_tap(me.clone(), agent.clone(), tap));
        }));
    }

    /// Starts GC: now, then every [`Limits::gc_interval`].
    pub(crate) fn spawn_gc(self: &Arc<Self>) {
        if self.rec.disabled_reason().is_some() {
            return;
        }
        let me = Arc::downgrade(self);
        let every = self.rec.limits().gc_interval;
        tokio::spawn(async move {
            loop {
                let Some(svc) = me.upgrade() else { break };
                match svc.rec.gc(false).await {
                    Ok(r) if r.runs_pruned > 0 => {
                        tracing::info!(
                            runs = r.runs_pruned,
                            before = r.bytes_before,
                            after = r.bytes_after,
                            "recorder gc"
                        );
                    }
                    Ok(_) => {}
                    Err(e) => tracing::warn!(error = %e, "recorder gc failed"),
                }
                drop(svc);
                tokio::time::sleep(every).await;
            }
        });
    }

    /// Run recording `agent`, if any.
    pub(crate) fn run_of(&self, agent: &AgentId) -> Option<RunId> {
        lock(&self.runs).get(agent).cloned()
    }

    /// Starts the run of a new agent (before it launches). Failures only
    /// disable recording of that agent.
    pub(crate) async fn start_agent(&self, a: AgentRun) -> Option<RunInfo> {
        if self.rec.disabled_reason().is_some() {
            return None;
        }
        let base_commit = forge_git::head_info(&a.dir).await.ok().and_then(|h| h.sha);
        let start = RunStart {
            agent_id: a.agent_id.clone(),
            agent_name: a.agent_name,
            harness_id: a.harness_id,
            harness_kind: a.harness_kind,
            dir: a.dir,
            worktree: a.worktree,
            base_commit,
            forked_from: a.fork.as_ref().map(|f| f.source.clone()),
            started_at: now_ms(),
            extra_excludes: a.extra_excludes,
            fork: a.fork,
        };
        match self.rec.start_run(start).await {
            Ok(info) => {
                lock(&self.runs).insert(a.agent_id, info.id.clone());
                Some(info)
            }
            Err(e) => {
                tracing::warn!(agent = %a.agent_id, error = %e, "cannot record agent");
                None
            }
        }
    }

    /// Queues an observation for `agent`'s run. Never blocks.
    pub(crate) fn observe(&self, agent: &AgentId, o: Observation) {
        if let Some(run) = self.run_of(agent) {
            self.rec.observe(&run, o);
        }
    }

    /// The agent exited (or never launched): end its run in the background.
    pub(crate) fn agent_exited(self: &Arc<Self>, agent: &AgentId) {
        let Some(run) = lock(&self.runs).remove(agent) else {
            return;
        };
        let rec = self.rec.clone();
        tokio::spawn(async move {
            rec.end_run(&run).await;
        });
    }

    /// Ends every run (daemon shutdown).
    pub(crate) async fn shutdown(&self) {
        lock(&self.runs).clear();
        self.rec.end_all().await;
    }

    // ------------------------------------------------------------ methods

    /// `recorder.runs`.
    pub(crate) async fn runs(&self, p: RecorderRunsParams) -> Vec<RunInfo> {
        let worktree = match p.worktree {
            Some(w) => Some(
                tokio::fs::canonicalize(&w)
                    .await
                    .map(|c| c.to_string_lossy().into_owned())
                    .unwrap_or(w),
            ),
            None => None,
        };
        self.rec.runs(&RunFilter {
            agent: p.agent_id,
            worktree,
        })
    }

    /// `recorder.steps`.
    pub(crate) async fn steps(
        &self,
        p: RecorderStepsParams,
    ) -> Result<RecorderStepsResult, RpcError> {
        let limit = p
            .limit
            .unwrap_or(RECORDER_STEPS_DEFAULT_LIMIT)
            .clamp(1, RECORDER_STEPS_MAX_LIMIT) as usize;
        let (steps, more) = self
            .rec
            .steps(&p.run_id, p.since, limit, p.kinds)
            .await
            .map_err(rpc_err)?;
        Ok(RecorderStepsResult { steps, more })
    }

    /// `recorder.step`.
    pub(crate) async fn step(&self, p: RecorderStepParams) -> Result<StepInfo, RpcError> {
        self.rec.step(&p.run_id, p.seq).await.map_err(rpc_err)
    }

    /// `recorder.stepDiff`.
    pub(crate) async fn step_diff(
        &self,
        p: RecorderStepDiffParams,
    ) -> Result<RecorderDiffResult, RpcError> {
        let set = self
            .rec
            .step_diff(
                &p.run_id,
                p.seq,
                p.against.unwrap_or(StepDiffBase::Previous),
                DIFF_PATCH_READ_BYTES,
            )
            .await
            .map_err(rpc_err)?;
        let (files, cut) = crate::workspace::patch_set_files(set);
        Ok(RecorderDiffResult {
            files,
            truncated: cut.then_some(true),
        })
    }

    /// The agent of `run` if it is busy (working or waiting for approval).
    fn busy_agent(&self, agents: &AgentManager, run: &RunId) -> Result<Option<AgentId>, RpcError> {
        let info = self.rec.run(run).map_err(rpc_err)?;
        Ok(agents
            .info(&info.agent_id)
            .filter(|a| {
                matches!(
                    a.status,
                    AgentStatus::Working | AgentStatus::WaitingApproval
                )
            })
            .map(|a| a.id))
    }

    /// `recorder.rewindPreview`.
    pub(crate) async fn rewind_preview(
        &self,
        agents: &AgentManager,
        p: RecorderRewindParams,
    ) -> Result<RewindPreview, RpcError> {
        let blocked_by = self.busy_agent(agents, &p.run_id)?;
        let mut preview = self
            .rec
            .rewind_preview(&p.run_id, p.seq)
            .await
            .map_err(rpc_err)?;
        preview.blocked_by = blocked_by;
        Ok(preview)
    }

    /// `recorder.rewind`: refused while the run's agent is busy.
    pub(crate) async fn rewind(
        &self,
        agents: &AgentManager,
        p: RecorderRewindConfirmParams,
    ) -> Result<RewindResult, RpcError> {
        if let Some(agent) = self.busy_agent(agents, &p.run_id)? {
            return Err(err(
                ErrorCode::InvalidAgentState,
                format!("agent {agent} is working; stop or wait for it before rewinding"),
            ));
        }
        self.rec
            .rewind(&p.run_id, p.seq, &p.confirm_token)
            .await
            .map_err(rpc_err)
    }

    /// `recorder.fork`.
    pub(crate) async fn fork(
        &self,
        agents: &AgentManager,
        workspace: &Arc<Workspace>,
        p: RecorderForkParams,
    ) -> Result<RecorderForkResult, RpcError> {
        let run = self.rec.run(&p.run_id).map_err(rpc_err)?;
        self.rec.step(&p.run_id, p.seq).await.map_err(rpc_err)?;
        let harness_id = p
            .harness_id
            .clone()
            .unwrap_or_else(|| run.harness_id.clone());
        let name = p
            .name
            .clone()
            .unwrap_or_else(|| format!("{} fork", run.agent_name));
        let uuid = uuid::Uuid::now_v7().to_string();
        let short = short_id(&uuid);
        let fork_slug = slug_or(&name, "fork");

        // Where the fork goes.
        let run_dir = PathBuf::from(&run.dir);
        let (dir, worktree) = match workspace.project_of(&run_dir).await {
            Some(project) => {
                let branch = format!("forge/fork-{fork_slug}-{short}");
                let entry = workspace
                    .create_worktree_now(WorktreeCreateParams {
                        project: project.clone(),
                        name: Some(format!("fork-{fork_slug}")),
                        branch: Some(branch.clone()),
                        base: run.base_commit.clone(),
                    })
                    .await?;
                let info = WorktreeInfo {
                    path: entry.path.clone(),
                    branch: entry.branch.clone().unwrap_or(branch),
                    repo: project,
                };
                (PathBuf::from(&entry.path), Some(info))
            }
            None => {
                let dir = self.forks_dir.join(&uuid);
                tokio::fs::DirBuilder::new()
                    .recursive(true)
                    .mode(0o700)
                    .create(&dir)
                    .await
                    .map_err(|e| {
                        err(ErrorCode::RecorderError, format!("{}: {e}", dir.display()))
                    })?;
                let dir = tokio::fs::canonicalize(&dir).await.map_err(|e| {
                    err(ErrorCode::RecorderError, format!("{}: {e}", dir.display()))
                })?;
                (dir, None)
            }
        };

        let excludes = vec![PRIMER_EXCLUDE.to_owned()];
        let prepared = self
            .rec
            .prepare_fork(&p.run_id, p.seq, &dir, excludes.clone())
            .await
            .map_err(rpc_err)?;
        let summary = self
            .rec
            .fork_summary(&p.run_id, p.seq)
            .await
            .map_err(rpc_err)?;
        let primer = fork_prompt(&summary, p.prompt.as_deref());
        let created = agents
            .create_with(
                AgentCreateParams {
                    harness_id,
                    name: Some(name),
                    location: AgentLocation::Dir {
                        path: dir.to_string_lossy().into_owned(),
                    },
                    prompt: None,
                    allow_npx: p.allow_npx,
                    command: None,
                },
                CreateExtra {
                    fork: Some(prepared),
                    primer: Some(primer),
                    extra_excludes: excludes,
                },
            )
            .await?;
        let run_id = created
            .info
            .run_id
            .clone()
            .ok_or_else(|| err(ErrorCode::RecorderError, "the fork's run did not start"))?;
        tracing::info!(source = %p.run_id, seq = p.seq, fork = %run_id, agent = %created.info.id,
            dir = %dir.display(), "forked run");
        Ok(RecorderForkResult {
            agent: created.info,
            run_id,
            worktree,
            primer_path: created
                .primer_path
                .map(|p| p.to_string_lossy().into_owned()),
        })
    }

    /// `recorder.blame`.
    pub(crate) async fn blame(&self, p: RecorderBlameParams) -> Result<BlameResult, RpcError> {
        let dir = Path::new(&p.dir);
        if !dir.is_absolute() {
            return Err(err(ErrorCode::InvalidParams, "dir must be absolute"));
        }
        self.rec.blame(dir, &p.path).await.map_err(rpc_err)
    }

    /// `recorder.export`.
    pub(crate) async fn export(
        &self,
        p: RecorderExportParams,
    ) -> Result<RecorderExportResult, RpcError> {
        self.rec
            .export(&p.run_id, p.dest.as_deref().map(Path::new))
            .await
            .map_err(rpc_err)
    }

    /// `recorder.gc`.
    pub(crate) async fn gc(&self, p: RecorderGcParams) -> Result<GcReport, RpcError> {
        self.rec
            .gc(p.dry_run.unwrap_or(false))
            .await
            .map_err(rpc_err)
    }
}

/// Reads an agent terminal's tap for OSC 133 command blocks.
async fn scan_tap(svc: std::sync::Weak<RecorderSvc>, agent: AgentId, mut tap: OutputTap) {
    let mut tracker = CommandTracker::new();
    loop {
        match tap.recv().await {
            Ok(chunk) => {
                let blocks = tracker.feed(&chunk, now_ms());
                if blocks.is_empty() {
                    continue;
                }
                let Some(svc) = svc.upgrade() else { break };
                for b in blocks {
                    svc.observe(
                        &agent,
                        Observation::CommandBlock {
                            command: b.command.unwrap_or_else(|| "command".to_owned()),
                            cwd: b.cwd,
                            exit: b.exit,
                            start: b.start,
                            end: b.end,
                        },
                    );
                }
            }
            Err(broadcast::error::RecvError::Lagged(n)) => {
                tracing::debug!(agent = %agent, missed = n, "osc 133 scanner lagged");
                tracker.reset();
            }
            Err(broadcast::error::RecvError::Closed) => break,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use forge_protocol::recorder::RunId;

    #[test]
    fn recorder_errors_map_to_protocol_codes() {
        let run = RunId("r".into());
        let cases = [
            (
                RecorderError::RunNotFound(run.clone()),
                ErrorCode::RunNotFound,
            ),
            (
                RecorderError::StepNotFound { run, seq: 3 },
                ErrorCode::StepNotFound,
            ),
            (
                ShadowError::SnapshotUnavailable("gone".into()).into(),
                ErrorCode::SnapshotUnavailable,
            ),
            (
                ShadowError::RewindConflict {
                    expected: "a".into(),
                    found: "b".into(),
                }
                .into(),
                ErrorCode::RewindConflict,
            ),
            (
                ShadowError::Invalid("../x".into()).into(),
                ErrorCode::InvalidParams,
            ),
            (RecorderError::Invalid("x".into()), ErrorCode::InvalidParams),
            (
                RecorderError::Disabled("no git".into()),
                ErrorCode::RecorderError,
            ),
            (
                RecorderError::Task("panicked".into()),
                ErrorCode::RecorderError,
            ),
        ];
        for (e, want) in cases {
            assert_eq!(rpc_err(e).error_code(), Some(want));
        }
    }
}
