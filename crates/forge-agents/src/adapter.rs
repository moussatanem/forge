//! The harness-neutral agent interface.
//!
//! One actor per agent: [`Adapter::launch`] starts the harness and returns an
//! [`AgentHandle`]. Commands go in through `AgentHandle::cmd`; everything the
//! agent does comes out as [`AgentEvent`]s on the channel given to `launch`.
//! Nothing here knows about a vendor; vendor and protocol details stay in the
//! adapter modules (`acp/`, `pty/`).

use std::ffi::OsString;
use std::fmt;
use std::path::PathBuf;
use std::sync::Arc;

use forge_protocol::session::SessionId;
use tokio::sync::{broadcast, mpsc, oneshot};

pub use forge_protocol::agent::{AgentId, Capabilities};
use forge_protocol::agent::{AgentStatus, AgentUpdate, ToolContent, ToolKind};
use forge_protocol::inbox::InboxOption;

use crate::status::InvalidTransition;

/// Id of one permission request, unique per agent.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct PermReqId(pub u64);

/// The tool call a permission request is about.
#[derive(Debug, Clone, PartialEq)]
pub struct PermissionToolCall {
    /// Harness tool call id.
    pub tool_call_id: String,
    /// Title, if the harness sent one.
    pub title: Option<String>,
    /// Kind, if the harness sent one.
    pub tool_kind: Option<ToolKind>,
    /// Command line, when the request is about running a command and the
    /// harness exposes it.
    pub command: Option<String>,
    /// Paths involved (absolute).
    pub locations: Vec<String>,
    /// Attached content (diffs for edits).
    pub content: Vec<ToolContent>,
}

/// A permission request waiting for an answer.
#[derive(Debug, Clone, PartialEq)]
pub struct PermissionPayload {
    /// Id to answer with.
    pub req: PermReqId,
    /// What the harness wants to do.
    pub tool_call: PermissionToolCall,
    /// Offered answers, as the harness sent them.
    pub options: Vec<InboxOption>,
    /// Stable digest of the tool call's raw input (the exact arguments),
    /// when the harness sent one: lowercase hex SHA-256 of the input as
    /// canonical JSON (object keys sorted, no whitespace). Equal inputs give
    /// equal digests whatever the key order, so "always" rules can be keyed
    /// on what the tool will actually do, not only on its title.
    pub input_digest: Option<String>,
}

/// How the agent process ended.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ExitInfo {
    /// Exit code, if it exited normally.
    pub code: Option<i32>,
    /// Signal number, if it was killed by a signal.
    pub signal: Option<i32>,
    /// `true` when the exit followed a user stop.
    pub stopped: bool,
    /// Error that ended the agent, if any (handshake, transport, crash).
    pub error: Option<String>,
    /// Last bytes of stderr (lossy UTF-8).
    pub stderr_tail: String,
}

/// A command for a running agent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AgentCommand {
    /// Start a turn with this prompt text. Ignored while a turn runs.
    Prompt(String),
    /// Cancel the running turn.
    Cancel,
    /// Stop the agent: graceful (cancel, close stdin, wait, SIGTERM, SIGKILL)
    /// or `force` (SIGKILL the process group right away).
    Stop {
        /// Skip the graceful steps.
        force: bool,
    },
    /// Answer a permission request with one of its option ids.
    RespondPermission {
        /// The request.
        req: PermReqId,
        /// One of the offered `option_id`s.
        option_id: String,
    },
}

/// Something an agent did.
#[derive(Debug, Clone, PartialEq)]
pub enum AgentEvent {
    /// New status, with an optional short activity text (tool title, error).
    Status(AgentStatus, Option<String>),
    /// A structured update.
    Update(AgentUpdate),
    /// The harness asks for permission.
    PermissionRequested(PermissionPayload),
    /// A permission request was withdrawn (turn cancelled or ended).
    PermissionCancelled(PermReqId),
    /// A live-terminal agent appears to wait for an answer in its terminal
    /// (heuristic, D-040). Replaces any earlier attention request of the same
    /// agent. The user answers in the terminal; Forge never types an answer.
    /// Sent before the matching `Status(WaitingApproval, _)`. Also sent,
    /// with no status change, when a prompt could not be typed safely (the
    /// terminal showed a dialog, an input prompt or nothing) and was dropped.
    AttentionRequested {
        /// Short summary: the question line, e.g. `Do you want to proceed?`.
        title: String,
        /// Last lines of the terminal around the prompt (ANSI-stripped).
        excerpt: String,
    },
    /// The prompt of the last [`AgentEvent::AttentionRequested`] is gone
    /// (answered in the terminal, or the agent exited). Sent before the
    /// status that leaves `WaitingApproval`.
    AttentionCleared,
    /// The agent process is gone. Always the last event.
    Exited(ExitInfo),
}

/// How to start a harness.
#[derive(Debug, Clone)]
pub struct LaunchSpec {
    /// Agent this launch belongs to.
    pub agent_id: AgentId,
    /// Executable (absolute path preferred).
    pub program: PathBuf,
    /// Arguments.
    pub args: Vec<OsString>,
    /// Extra environment variables on top of the daemon's environment.
    pub env: Vec<(OsString, OsString)>,
    /// The agent's working directory (its worktree); must be absolute. ACP
    /// harnesses get it as the `session/new` cwd.
    pub cwd: PathBuf,
    /// Working directory of the harness process when it must differ from
    /// `cwd` (e.g. `npx` runs in a Forge-owned directory so repo files cannot
    /// change what it executes). Must be absolute. `None` means `cwd`.
    /// Only the ACP adapter honours it; terminal agents run in `cwd`.
    pub process_cwd: Option<PathBuf>,
    /// Prompt to send as soon as the agent is ready. Terminal harnesses
    /// that take a prompt argument get it on their command line (see
    /// [`crate::pty::preset::InitialPromptMode`]); others get it typed once
    /// they have shown output and gone quiet with no prompt rule matching,
    /// else it is dropped with an [`AgentEvent::AttentionRequested`].
    pub initial_prompt: Option<String>,
}

/// Handle to a launched agent.
#[derive(Debug, Clone)]
pub struct AgentHandle {
    /// Command channel into the agent actor.
    pub cmd: mpsc::Sender<AgentCommand>,
    /// Forge PTY session backing the agent, for live-terminal adapters.
    pub session_id: Option<SessionId>,
}

/// Errors from adapters.
#[derive(Debug, thiserror::Error)]
pub enum AgentError {
    /// The harness process could not be spawned.
    #[error("cannot spawn harness: {0}")]
    Spawn(#[source] std::io::Error),
    /// `launch` was called outside a Tokio runtime.
    #[error("no tokio runtime available")]
    NoRuntime,
    /// The launch spec is unusable.
    #[error("invalid launch spec: {0}")]
    InvalidSpec(String),
    /// The harness broke the protocol or the connection failed.
    #[error("protocol error: {0}")]
    Protocol(String),
    /// A status transition was refused.
    #[error(transparent)]
    Transition(#[from] InvalidTransition),
    /// PTY host failure.
    #[error("pty error: {0}")]
    Pty(String),
    /// The agent is gone.
    #[error("agent is not running")]
    NotRunning,
}

/// A harness adapter.
pub trait Adapter: Send + Sync {
    /// Static capabilities of this adapter.
    fn capabilities(&self) -> Capabilities;

    /// How `primer` (e.g. fork context) can reach this harness before its
    /// first turn without anything being typed into a terminal. The default
    /// suits protocol adapters, which send the initial prompt as a message.
    fn primer_delivery(&self, primer: &str) -> crate::primer::PrimerDelivery {
        let _ = primer;
        crate::primer::PrimerDelivery::InitialPrompt
    }

    /// Launches the harness. Must be called inside a Tokio runtime. Events
    /// flow to `events` until [`AgentEvent::Exited`].
    fn launch(
        &self,
        spec: LaunchSpec,
        host: Arc<dyn PtyHost>,
        events: mpsc::Sender<AgentEvent>,
    ) -> Result<AgentHandle, AgentError>;
}

/// How to start a process in a forge PTY session.
#[derive(Debug, Clone)]
pub struct SpawnSpec {
    /// Executable.
    pub program: PathBuf,
    /// Arguments.
    pub args: Vec<OsString>,
    /// Extra environment variables.
    pub env: Vec<(OsString, OsString)>,
    /// Working directory.
    pub cwd: PathBuf,
    /// Initial size (cols, rows); host default when `None`.
    pub size: Option<(u16, u16)>,
}

/// Write side of a PTY session owned by an agent.
pub trait PtyControl: Send + Sync {
    /// Writes bytes to the PTY input.
    fn write(&self, data: &[u8]) -> Result<(), AgentError>;
    /// Closes the session (hangs up the PTY).
    fn close(&self) -> Result<(), AgentError>;
}

/// How the process in a PTY session ended.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PtyExit {
    /// Exit code, if it exited normally.
    pub code: Option<i32>,
    /// Signal number, if it was killed by a signal.
    pub signal: Option<i32>,
}

/// An agent's view of a PTY session: lossy output tap, exit status and
/// input control.
pub struct PtyTap {
    /// The forge session id (for live-terminal attach).
    pub session_id: SessionId,
    /// Output chunks; lossy (lagging receivers skip data).
    pub output: broadcast::Receiver<Arc<[u8]>>,
    /// Input and lifecycle control.
    pub control: Arc<dyn PtyControl>,
    /// Exit status of the session's process, sent once it has been reaped.
    /// A dropped sender means "unknown". The host should close `output`
    /// (drop its sender) no later than it sends this.
    pub exit: oneshot::Receiver<PtyExit>,
}

impl fmt::Debug for PtyTap {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PtyTap")
            .field("session_id", &self.session_id)
            .finish_non_exhaustive()
    }
}

/// Spawns PTY sessions on behalf of agents. Implemented by `forged` over its
/// session manager, so agent terminals are ordinary sessions.
pub trait PtyHost: Send + Sync {
    /// Spawns `spec` in a new session owned by `owner`.
    fn spawn(&self, spec: SpawnSpec, owner: AgentId) -> Result<PtyTap, AgentError>;
}

/// A [`PtyHost`] that refuses everything; for adapters that never use a PTY
/// and for tests.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoPtyHost;

impl PtyHost for NoPtyHost {
    fn spawn(&self, _spec: SpawnSpec, _owner: AgentId) -> Result<PtyTap, AgentError> {
        Err(AgentError::Pty("no PTY host configured".to_owned()))
    }
}
