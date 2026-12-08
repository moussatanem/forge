//! `agent.*` methods: coding agents managed by the daemon (the Harness
//! concept), and the transcript updates they produce.
//!
//! Adapters in `forge-agents` emit [`AgentUpdate`] directly (D-036). Agents are
//! kept in daemon memory only (D-035); the transcript is a bounded ring
//! ([`TRANSCRIPT_MAX_UPDATES`], [`TRANSCRIPT_MAX_BYTES`]).

use serde::{Deserialize, Serialize};

use crate::recorder::RunId;
use crate::session::SessionId;

/// Most agents the daemon keeps at once (running or not); `agent.create`
/// beyond it fails with `LimitExceeded`.
pub const MAX_AGENTS: u32 = 64;
/// Largest prompt text accepted by `agent.create` / `agent.prompt`, in UTF-8
/// bytes.
pub const MAX_PROMPT_BYTES: u32 = 256 * 1024;
/// Most transcript updates kept per agent; older ones are dropped first.
pub const TRANSCRIPT_MAX_UPDATES: u32 = 5000;
/// Approximate byte budget of one agent's transcript ring; older updates are
/// dropped first.
pub const TRANSCRIPT_MAX_BYTES: u32 = 8 * 1024 * 1024;
/// Most text one transcript update or inbox item keeps, in UTF-8 bytes,
/// summed over all its strings (message text, titles, paths, diff texts,
/// excerpts). Longer content is cut when it is recorded: strings are
/// truncated (ending with a visible marker), lists are shortened, and a diff
/// whose texts do not fit is replaced: in a transcript update by a `text`
/// content naming the file and the omitted size, in an inbox item by
/// dropping `diff`. The record (or item) is then flagged `truncated`.
pub const UPDATE_MAX_TEXT_BYTES: u32 = 256 * 1024;
/// Most updates one `agent.get` page returns (also the default `limit`).
pub const AGENT_GET_MAX_LIMIT: u32 = 1000;
/// Approximate serialized size of the updates in one `agent.get` page; a page
/// stops before the update that would exceed it (but always holds at least
/// one), so a page always fits in a frame.
pub const AGENT_GET_PAGE_BYTES: u32 = 512 * 1024;

/// Agent identifier: a UUIDv7 string.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(transparent)]
pub struct AgentId(pub String);

impl std::fmt::Display for AgentId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl From<&str> for AgentId {
    fn from(s: &str) -> Self {
        AgentId(s.to_owned())
    }
}

/// How the daemon talks to a harness.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub enum HarnessKind {
    /// Agent Client Protocol over stdio: structured updates and permissions.
    Acp,
    /// Interactive CLI in a PTY session: heuristic status only.
    Pty,
    /// The built-in Demo agent (scripted, no network, no cost).
    Demo,
}

/// A harness the daemon knows how to launch, with its detection result.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct HarnessInfo {
    /// Stable id, e.g. `demo`, `claude-acp`, `claude-cli`.
    pub id: String,
    /// Display name.
    pub name: String,
    /// Transport.
    pub kind: HarnessKind,
    /// `true` when it can be launched now (possibly only via npx, see
    /// `viaNpx`).
    pub available: bool,
    /// Version reported by the harness, when detected.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub version: Option<String>,
    /// Why it is not available (human-readable).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub missing_reason: Option<String>,
    /// How to install it (human-readable, may contain a command).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub install_hint: Option<String>,
    /// `true` when it is only available through a pinned `npx` package, which
    /// `agent.create` runs only with `allowNpx` (D-038).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub via_npx: Option<bool>,
    /// Id of another harness that can stand in for this one (e.g. the
    /// terminal version of an ACP harness), to suggest when this one is not
    /// available.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub alternative: Option<String>,
}

/// Where a new agent works.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum AgentLocation {
    /// Work directly in an existing directory.
    Dir {
        /// Absolute path.
        path: String,
    },
    /// Work in a new git worktree of `repo` (D-041).
    Worktree {
        /// Absolute path of the repository (any directory inside it).
        repo: String,
        /// Branch to create; the daemon picks `forge/<slug>-<short>` when
        /// absent.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[cfg_attr(feature = "ts", ts(optional))]
        branch: Option<String>,
    },
}

/// The git worktree an agent works in.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct WorktreeInfo {
    /// Absolute path of the worktree.
    pub path: String,
    /// Branch checked out in it.
    pub branch: String,
    /// Absolute path of the main repository.
    pub repo: String,
}

/// Lifecycle status of an agent.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub enum AgentStatus {
    /// Launching / initialising.
    Starting,
    /// Running a turn.
    Working,
    /// Waiting for the user to type something (a question, a prompt).
    WaitingInput,
    /// Blocked on a permission request (see the inbox).
    WaitingApproval,
    /// Ready for the next prompt.
    Idle,
    /// Failed; see `lastError`. May still be removable or restartable.
    Error,
    /// The process exited normally or was stopped.
    Done,
}

/// What an agent's harness supports. Absent support means the UI hides or
/// disables the related controls.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct Capabilities {
    /// Spoken over the Agent Client Protocol.
    pub acp: bool,
    /// Asks for permission before tool calls (inbox approvals).
    pub permissions: bool,
    /// Emits structured transcript updates (tool calls, plan, diffs).
    pub structured_updates: bool,
    /// Has a live PTY terminal (`sessionId` on [`AgentInfo`]).
    pub live_terminal: bool,
    /// Supports cancelling the current turn.
    pub cancel: bool,
    /// Can load a previous session.
    pub load_session: bool,
    /// Can resume after a restart.
    pub resume: bool,
    /// Accepts MCP servers over HTTP.
    pub mcp_http: bool,
    /// Accepts MCP servers over ACP.
    pub mcp_over_acp: bool,
    /// Reports token usage.
    pub usage: bool,
    /// Reports cost.
    pub cost: bool,
    /// Reports its context window size.
    pub context_window: bool,
}

/// Public description of an agent.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct AgentInfo {
    /// Agent id.
    pub id: AgentId,
    /// Display name.
    pub name: String,
    /// [`HarnessInfo::id`] it runs.
    pub harness_id: String,
    /// Current status.
    pub status: AgentStatus,
    /// Short description of what it is doing now (e.g. the current tool call).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub activity: Option<String>,
    /// Working directory.
    pub cwd: String,
    /// Worktree, when it works in one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub worktree: Option<WorktreeInfo>,
    /// PTY session showing its live terminal, when it has one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub session_id: Option<SessionId>,
    /// What the harness supports.
    pub capabilities: Capabilities,
    /// Creation time, milliseconds since the Unix epoch.
    pub created_at: f64,
    /// Last error message, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub last_error: Option<String>,
    /// Workspace (canonical worktree path) it is grouped under: its
    /// worktree, or the git top level of its directory. Absent outside a
    /// repository. Unlike `worktree`, this does not mean the agent owns it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub workspace: Option<String>,
    /// Flight recorder run recording this agent; absent when the recorder
    /// is disabled or the run has not started yet.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub run_id: Option<RunId>,
}

/// Category of a tool call (mirrors ACP `ToolKind`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub enum ToolKind {
    /// Reading files or data.
    Read,
    /// Modifying files or content.
    Edit,
    /// Removing files or data.
    Delete,
    /// Moving or renaming files.
    Move,
    /// Searching.
    Search,
    /// Running a command or code.
    Execute,
    /// Internal reasoning.
    Think,
    /// Retrieving external data.
    Fetch,
    /// Switching session mode.
    SwitchMode,
    /// Anything else.
    Other,
}

/// Execution status of a tool call (mirrors ACP `ToolCallStatus`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub enum ToolCallStatus {
    /// Not started yet (e.g. awaiting approval or still streaming input).
    Pending,
    /// Running.
    InProgress,
    /// Finished successfully.
    Completed,
    /// Failed.
    Failed,
}

/// A file location a tool call touches.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct ToolCallLocation {
    /// Absolute path.
    pub path: String,
    /// 1-based line, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub line: Option<u32>,
}

/// A text change to one file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct FileDiff {
    /// Absolute path.
    pub path: String,
    /// Previous content; absent for a new file.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub old_text: Option<String>,
    /// New content.
    pub new_text: String,
}

/// Content produced by a tool call.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum ToolContent {
    /// Plain text (markdown).
    Text {
        /// The text.
        text: String,
    },
    /// A file change.
    Diff(FileDiff),
}

/// A tool call as first reported.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct ToolCall {
    /// Id chosen by the harness, unique within the agent's session.
    pub tool_call_id: String,
    /// Human-readable title.
    pub title: String,
    /// Category.
    pub tool_kind: ToolKind,
    /// Status.
    pub status: ToolCallStatus,
    /// Files it touches.
    #[serde(default)]
    pub locations: Vec<ToolCallLocation>,
    /// Content produced so far.
    #[serde(default)]
    pub content: Vec<ToolContent>,
    /// Command line, for `execute` tool calls when the harness exposes it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub command: Option<String>,
}

/// A change to an earlier [`ToolCall`]. Present fields replace the previous
/// values (lists are replaced, not appended).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct ToolCallUpdate {
    /// Tool call being updated.
    pub tool_call_id: String,
    /// New title.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub title: Option<String>,
    /// New category.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub tool_kind: Option<ToolKind>,
    /// New status.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub status: Option<ToolCallStatus>,
    /// Replacement locations.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub locations: Option<Vec<ToolCallLocation>>,
    /// Replacement content.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub content: Option<Vec<ToolContent>>,
    /// Command line, for `execute` tool calls when the harness exposes it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub command: Option<String>,
}

/// Priority of a plan entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub enum PlanEntryPriority {
    /// High.
    High,
    /// Medium.
    Medium,
    /// Low.
    Low,
}

/// Status of a plan entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub enum PlanEntryStatus {
    /// Not started.
    Pending,
    /// Being worked on.
    InProgress,
    /// Done.
    Completed,
}

/// One step of an agent's plan.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct PlanEntry {
    /// What the step does.
    pub content: String,
    /// Priority.
    pub priority: PlanEntryPriority,
    /// Status.
    pub status: PlanEntryStatus,
}

/// Cost reported by a harness.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct Cost {
    /// Amount in `currency`.
    pub amount: f64,
    /// ISO 4217 code, e.g. `USD`.
    pub currency: String,
}

/// Token usage / context window / cost, as far as the harness reports it.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct Usage {
    /// Tokens currently used in the context window.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub used: Option<u32>,
    /// Context window size in tokens.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub size: Option<u32>,
    /// Cumulative session cost.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub cost: Option<Cost>,
}

/// One transcript update from an agent.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum AgentUpdate {
    /// A prompt sent by the user (echoed into the transcript).
    UserMessage {
        /// Prompt text.
        text: String,
    },
    /// A chunk of the agent's reply (append to the current message).
    AgentMessageChunk {
        /// Text chunk (markdown).
        text: String,
    },
    /// A chunk of the agent's visible reasoning.
    ThoughtChunk {
        /// Text chunk.
        text: String,
    },
    /// A new tool call.
    ToolCall(ToolCall),
    /// A change to an earlier tool call.
    ToolCallUpdate(ToolCallUpdate),
    /// The agent's full current plan (replaces the previous one).
    Plan {
        /// Plan steps in order.
        entries: Vec<PlanEntry>,
    },
    /// Files the agent changed: a **full snapshot** that replaces any earlier
    /// `filesChanged` (never a delta; an empty list means none). The set is
    /// the working tree's `git status` (modified, staged, deleted, renamed,
    /// untracked; when the agent's directory is in a repository) merged with
    /// the paths of the agent's completed edit / delete / move tool calls.
    /// Sent only when the set changes: after an edit tool call completes,
    /// when a turn ends, and when a terminal agent goes idle.
    FilesChanged {
        /// Absolute paths, sorted.
        paths: Vec<String>,
    },
    /// Usage report.
    Usage(Usage),
    /// Text the harness wrote to stderr.
    Stderr {
        /// Text (lossily decoded UTF-8).
        text: String,
    },
}

/// A transcript update with its position and time.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct AgentUpdateRecord {
    /// Per-agent sequence number, starting at 1 and increasing by 1.
    pub seq: u32,
    /// Time, milliseconds since the Unix epoch.
    pub at: f64,
    /// The update.
    pub update: AgentUpdate,
    /// `true` when the daemon cut the update's content to
    /// [`UPDATE_MAX_TEXT_BYTES`] (see there). Absent otherwise.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub truncated: Option<bool>,
}

/// `agent.harnesses` parameters.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct AgentHarnessesParams {
    /// `true` re-runs detection instead of using the cached result.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub refresh: Option<bool>,
}

/// `agent.create` parameters.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct AgentCreateParams {
    /// [`HarnessInfo::id`] to launch.
    pub harness_id: String,
    /// Display name; the daemon picks one when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub name: Option<String>,
    /// Where it works.
    pub location: AgentLocation,
    /// First prompt, sent once the agent is ready (at most
    /// [`MAX_PROMPT_BYTES`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub prompt: Option<String>,
    /// Allow launching through `npx` for this agent (D-038).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub allow_npx: Option<bool>,
    /// Command line (program, then arguments) for the `custom` harness;
    /// ignored by the others.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub command: Option<Vec<String>>,
}

/// `agent.get` parameters.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct AgentGetParams {
    /// Agent.
    pub id: AgentId,
    /// Return only updates with `seq > sinceSeq`; from the oldest retained
    /// one when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub since_seq: Option<u32>,
    /// Most updates to return, 1..=[`AGENT_GET_MAX_LIMIT`] (larger values
    /// are clamped); [`AGENT_GET_MAX_LIMIT`] when absent. A page also stops
    /// at about [`AGENT_GET_PAGE_BYTES`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub limit: Option<u32>,
}

/// `agent.get` result.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct AgentGetResult {
    /// Current description.
    pub info: AgentInfo,
    /// One page of retained transcript updates, oldest first. The ring is
    /// bounded, so the first `seq` may be greater than `sinceSeq + 1`.
    pub updates: Vec<AgentUpdateRecord>,
    /// `true` when more updates follow this page: call again with
    /// `sinceSeq = nextSeq`.
    pub more: bool,
    /// `sinceSeq` for the next call: the `seq` of the last update returned,
    /// or the request's `sinceSeq` (0 when absent) when none was.
    pub next_seq: u32,
}

/// `agent.prompt` parameters.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct AgentPromptParams {
    /// Agent.
    pub id: AgentId,
    /// Prompt text (at most [`MAX_PROMPT_BYTES`]).
    pub text: String,
}

/// `agent.cancel` parameters.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct AgentCancelParams {
    /// Agent whose current turn is cancelled.
    pub id: AgentId,
}

/// `agent.stop` parameters.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct AgentStopParams {
    /// Agent to stop.
    pub id: AgentId,
    /// `true` kills the process group at once instead of the graceful
    /// cancel / close / SIGTERM sequence.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub force: Option<bool>,
}

/// `agent.remove` parameters.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct AgentRemoveParams {
    /// Agent to forget (stopped first if still running).
    pub id: AgentId,
    /// Also remove its worktree; refused (`GitError` with
    /// [`GitErrorData::dirty`]) when the worktree has modified or untracked
    /// files, unless `force`. The refusal leaves the agent in place. The
    /// worktree's branch is kept. The worktree is removed before the agent
    /// is forgotten: if git fails, the agent and its worktree stay and the
    /// error is returned, so the call can be retried. Note that `git
    /// worktree remove` also deletes the worktree's ignored files (build
    /// output, `.env` files, ...); they are not reported as dirty.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub remove_worktree: Option<bool>,
    /// With `removeWorktree`: remove it even when it has uncommitted changes
    /// (they are lost).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub force: Option<bool>,
}

/// `data` of a `GitError` (-32013) response.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct GitErrorData {
    /// What git wrote to stderr, when git itself failed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub stderr: Option<String>,
    /// Files with uncommitted changes (absolute paths) that blocked a
    /// worktree removal; retry with `force` to discard them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub dirty: Option<Vec<String>>,
}

/// `data` of a `HarnessUnavailable` (-32011) response.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct HarnessUnavailableData {
    /// The requested [`HarnessInfo::id`].
    pub harness_id: String,
    /// Why it cannot be launched (human-readable).
    pub reason: String,
    /// How to install it (human-readable, may contain a command).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub install_hint: Option<String>,
    /// Id of a harness to suggest instead (see [`HarnessInfo::alternative`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub alternative: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn update_tags_and_newtype_variants_flatten() {
        let u = AgentUpdate::ToolCall(ToolCall {
            tool_call_id: "t1".into(),
            title: "Read README.md".into(),
            tool_kind: ToolKind::Read,
            status: ToolCallStatus::InProgress,
            locations: vec![],
            content: vec![ToolContent::Diff(FileDiff {
                path: "/a".into(),
                old_text: None,
                new_text: "x".into(),
            })],
            command: None,
        });
        let v = serde_json::to_value(&u).unwrap();
        assert_eq!(
            v,
            json!({"kind":"toolCall","toolCallId":"t1","title":"Read README.md",
                "toolKind":"read","status":"inProgress","locations":[],
                "content":[{"kind":"diff","path":"/a","newText":"x"}]})
        );
        assert_eq!(serde_json::from_value::<AgentUpdate>(v).unwrap(), u);
        assert_eq!(
            serde_json::to_value(AgentUpdate::Usage(Usage::default())).unwrap(),
            json!({"kind":"usage"})
        );
    }

    #[test]
    fn enum_spellings() {
        assert_eq!(
            serde_json::to_value(ToolKind::SwitchMode).unwrap(),
            json!("switchMode")
        );
        assert_eq!(
            serde_json::to_value(AgentStatus::WaitingApproval).unwrap(),
            json!("waitingApproval")
        );
        assert_eq!(
            serde_json::to_value(PlanEntryStatus::InProgress).unwrap(),
            json!("inProgress")
        );
    }

    #[test]
    fn tool_call_lists_default_to_empty() {
        let t: ToolCall = serde_json::from_value(json!({
            "toolCallId":"t","title":"x","toolKind":"other","status":"pending"
        }))
        .unwrap();
        assert!(t.locations.is_empty() && t.content.is_empty());
    }

    #[test]
    fn limits() {
        assert_eq!(MAX_PROMPT_BYTES, 262_144);
        assert_eq!(TRANSCRIPT_MAX_BYTES, 8_388_608);
        assert_eq!(UPDATE_MAX_TEXT_BYTES, 262_144);
        // A full page plus its largest record fits in one frame.
        assert!(
            ((AGENT_GET_PAGE_BYTES + UPDATE_MAX_TEXT_BYTES) as usize) < crate::frame::MAX_FRAME_LEN
        );
    }
}
