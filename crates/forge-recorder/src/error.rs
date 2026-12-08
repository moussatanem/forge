//! Recorder errors.

use forge_protocol::recorder::RunId;

use crate::shadow::ShadowError;

/// Errors of the flight recorder.
#[derive(Debug, thiserror::Error)]
pub enum RecorderError {
    /// No such run (or an invalid run id).
    #[error("run {0} not found")]
    RunNotFound(RunId),
    /// No such step in the run.
    #[error("step {seq} of run {run} not found")]
    StepNotFound {
        /// Run.
        run: RunId,
        /// Step.
        seq: u32,
    },
    /// The run already exists.
    #[error("run {0} already exists")]
    RunExists(RunId),
    /// The run has ended; it is read-only.
    #[error("run {0} has ended")]
    RunEnded(RunId),
    /// The run is still active (e.g. GC asked to delete it).
    #[error("run {0} is still active")]
    RunActive(RunId),
    /// A log file could not be understood.
    #[error("run log {path}: {msg}")]
    Corrupt {
        /// File.
        path: String,
        /// What is wrong.
        msg: String,
    },
    /// File system error.
    #[error("recorder storage: {0}")]
    Io(#[from] std::io::Error),
    /// Serialization error.
    #[error("recorder encoding: {0}")]
    Json(#[from] serde_json::Error),
    /// Shadow git error (snapshot unavailable, rewind conflict, git
    /// failure, invalid argument).
    #[error(transparent)]
    Shadow(#[from] ShadowError),
    /// A caller-supplied value is not acceptable.
    #[error("invalid argument: {0}")]
    Invalid(String),
    /// The recorder is disabled (e.g. git is not installed).
    #[error("the flight recorder is disabled: {0}")]
    Disabled(String),
    /// A background task failed.
    #[error("recorder task failed: {0}")]
    Task(String),
}

/// Recorder result.
pub type Result<T, E = RecorderError> = std::result::Result<T, E>;

impl From<forge_git::GitError> for RecorderError {
    fn from(e: forge_git::GitError) -> Self {
        RecorderError::Shadow(ShadowError::Git(e))
    }
}
