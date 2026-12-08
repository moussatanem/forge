//! `forge-recorder`: Flight recorder: event log, shadow-git snapshots and rewind.
//!
//! This crate records what agents do from outside the harness (D-050,
//! D-055..D-064):
//!
//! - [`coalesce`]: a pure state machine turning [`Observation`]s into steps
//!   ([`StepDraft`]) and snapshot requests ([`SnapshotRequest`]);
//! - [`log`]: the append-only JSONL run logs ([`RunLog`]);
//! - [`summary`]: the deterministic fork summary;
//! - [`limits`]: every size / time limit ([`Limits`]).
//!
//! The shadow-git half (snapshots, rewind, fork, blame, export, GC) plugs
//! into [`RunLog::record_snapshot`] / [`RunLog::record_gc`]; the
//! [`Recorder`] facade ([`recorder`]) wires everything together and drives
//! one [`Coalescer`] per active run.

pub mod coalesce;
pub mod error;
pub mod limits;
pub mod log;
pub mod recorder;
pub mod summary;
pub mod text;

// Shadow-git half (S3b).
pub mod blame;
pub mod export;
pub mod fork;
pub mod gc;
pub mod rewind;
pub mod shadow;

use std::path::PathBuf;

use forge_protocol::agent::{AgentId, HarnessKind, WorktreeInfo};
use forge_protocol::recorder::{RunId, RunInfo, RunStatus, StepRef};

pub use coalesce::{
    Coalesced, Coalescer, Observation, RunMode, SnapshotRequest, SnapshotTrigger, StepDraft,
};
pub use error::{RecorderError, Result};
pub use limits::Limits;
pub use log::{Record, RunLog};
pub use recorder::{EventSink, PreparedFork, Recorder, RecorderEvent, RunFilter};
pub use summary::{ForkSummaryInput, fork_prompt, fork_summary};

/// Name of this crate, used in diagnostics.
pub const CRATE_NAME: &str = env!("CARGO_PKG_NAME");

/// What starting a run needs.
#[derive(Debug, Clone)]
pub struct RunStart {
    /// Agent being recorded.
    pub agent_id: AgentId,
    /// Its display name.
    pub agent_name: String,
    /// Harness id.
    pub harness_id: String,
    /// Harness kind (selects the [`RunMode`]).
    pub harness_kind: HarnessKind,
    /// Canonical absolute directory to record.
    pub dir: PathBuf,
    /// Worktree the agent owns, if any.
    pub worktree: Option<WorktreeInfo>,
    /// User repository HEAD when the run starts (absent outside a repo).
    pub base_commit: Option<String>,
    /// Step this run is forked from.
    pub forked_from: Option<StepRef>,
    /// Start time, ms since the epoch.
    pub started_at: f64,
    /// Extra gitignore-style patterns left out of this run's snapshots
    /// (e.g. `/forge-fork-context.md`).
    pub extra_excludes: Vec<String>,
    /// A prepared fork: its baseline is used instead of a new snapshot and
    /// its run id is the run's.
    pub fork: Option<PreparedFork>,
}

impl RunStart {
    /// The run's initial info.
    pub fn into_info(self, id: RunId) -> RunInfo {
        RunInfo {
            id,
            agent_id: self.agent_id,
            agent_name: self.agent_name,
            harness_id: self.harness_id,
            harness_kind: self.harness_kind,
            dir: self.dir.to_string_lossy().into_owned(),
            worktree: self.worktree,
            base_commit: self.base_commit,
            started_at: self.started_at,
            ended_at: None,
            status: RunStatus::Active,
            step_count: 0,
            head_seq: None,
            forked_from: self.forked_from,
        }
    }

    /// Run mode of its harness.
    pub fn mode(&self) -> RunMode {
        RunMode::for_harness(self.harness_kind)
    }
}

/// A fresh run id (UUIDv7).
pub fn new_run_id() -> RunId {
    RunId(uuid::Uuid::now_v7().to_string())
}

/// Milliseconds since the Unix epoch.
pub fn now_ms() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs_f64() * 1000.0)
        .unwrap_or(0.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crate_name_matches() {
        assert_eq!(CRATE_NAME, "forge-recorder");
    }

    #[test]
    fn run_ids_are_valid_file_stems() {
        let id = new_run_id();
        assert!(log::valid_run_id(&id));
        assert_ne!(id, new_run_id());
    }
}
