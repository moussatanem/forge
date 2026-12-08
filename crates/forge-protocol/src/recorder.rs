//! `recorder.*` methods: the flight recorder (runs, steps and their file
//! snapshots), rewind, fork, blame, export and garbage collection.
//!
//! A **run** is one agent's lifetime (a fork starts a new run with
//! `forkedFrom`). A **step** is a coalesced unit of what the agent did (a
//! message, a tool call, a command, ...), numbered by `seq` within its run in
//! completion order. Steps that changed files carry a snapshot of the work
//! tree taken in a shadow git repository; the user's repository is never
//! touched by recording.

use serde::{Deserialize, Serialize};

use crate::agent::{
    AgentId, AgentInfo, HarnessKind, PlanEntry, ToolCallStatus, ToolKind, WorktreeInfo,
};
use crate::inbox::{InboxItemId, InboxOutcome, InboxResolvedBy};
use crate::workspace::{DiffFile, DiffFileStat};

/// Default `limit` of `recorder.steps`.
pub const RECORDER_STEPS_DEFAULT_LIMIT: u32 = 200;
/// Largest `limit` of `recorder.steps` (larger values are clamped).
pub const RECORDER_STEPS_MAX_LIMIT: u32 = 1000;
/// Text fields of a step listed by `recorder.steps` are cut to about this many
/// bytes (`truncated` set); `recorder.step` returns them in full.
pub const STEP_LIST_TEXT_BYTES: u32 = 2 * 1024;
/// Most text a recorded step keeps (`truncated` set beyond it).
pub const STEP_MAX_TEXT_BYTES: u32 = 64 * 1024;
/// Most bytes of the originating prompt carried by a blame origin.
pub const BLAME_PROMPT_MAX_BYTES: u32 = 500;

/// Run identifier: a UUIDv7 string.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(transparent)]
pub struct RunId(pub String);

impl std::fmt::Display for RunId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl From<&str> for RunId {
    fn from(s: &str) -> Self {
        RunId(s.to_owned())
    }
}

/// Whether a run is still being recorded.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub enum RunStatus {
    /// The agent is alive; steps are still being added.
    Active,
    /// The agent exited or was removed; the run is read-only.
    Ended,
}

/// Kind of a step.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub enum StepKind {
    /// Snapshot of the work tree when the run started (always `seq` 1).
    Baseline,
    /// A prompt sent to the agent or a (coalesced) agent message.
    Message,
    /// The agent's plan changed.
    Plan,
    /// A tool call (other than command execution) finished.
    ToolCall,
    /// A command ran (ACP execute tool call or OSC 133 command block).
    Command,
    /// Files changed without a structured tool call (PTY agents).
    FileChange,
    /// A permission request was resolved.
    Permission,
    /// The policy engine allowed or denied something.
    PolicyDecision,
    /// The work tree was rewound to an earlier step.
    Rewind,
}

/// How confidently a snapshot's changes are attributed to a step.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub enum Attribution {
    /// The snapshot covers this step only.
    Exact,
    /// Several steps completed before the snapshot was taken; it is shared by
    /// the steps in `coveredSeqs`.
    Merged,
}

/// A step of a run.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct StepRef {
    /// Run.
    pub run_id: RunId,
    /// Step sequence number within the run.
    pub seq: u32,
}

/// One recorded run (an agent's lifetime).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct RunInfo {
    /// Run id.
    pub id: RunId,
    /// Agent that ran (it may since have been removed).
    pub agent_id: AgentId,
    /// Agent display name when the run started.
    pub agent_name: String,
    /// Harness id the agent ran.
    pub harness_id: String,
    /// How the daemon talked to the harness.
    pub harness_kind: HarnessKind,
    /// Canonical absolute directory that was recorded.
    pub dir: String,
    /// Worktree the agent owned, when it worked in one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub worktree: Option<WorktreeInfo>,
    /// Full sha of the user repository's HEAD when the run started (absent
    /// outside a repository).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub base_commit: Option<String>,
    /// Start time, milliseconds since the Unix epoch.
    pub started_at: f64,
    /// End time (status `ended`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub ended_at: Option<f64>,
    /// Whether it is still recording.
    pub status: RunStatus,
    /// Number of steps recorded.
    pub step_count: u32,
    /// `seq` of the step whose snapshot the work tree currently matches as far
    /// as the recorder knows (the last snapshot step, or the rewind target).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub head_seq: Option<u32>,
    /// Step this run was forked from.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub forked_from: Option<StepRef>,
}

/// State of a step's snapshot.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub enum SnapshotState {
    /// Scheduled (debounced) but not taken yet.
    Pending,
    /// Taken; `commit` and `tree` are set.
    Taken,
    /// The tree did not change since the previous snapshot (no commit made).
    Unchanged,
    /// Not taken (see `reason`, e.g. over a size limit or git unavailable).
    Skipped,
    /// Taken, then pruned by garbage collection.
    Gced,
}

/// A step's file snapshot.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct SnapshotInfo {
    /// State.
    pub state: SnapshotState,
    /// Shadow commit sha (state `taken`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub commit: Option<String>,
    /// Shadow tree sha (state `taken`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub tree: Option<String>,
    /// Files changed against the previous snapshot.
    pub files: u32,
    /// Lines added against the previous snapshot.
    pub insertions: u32,
    /// Lines deleted against the previous snapshot.
    pub deletions: u32,
    /// Paths (relative to the run's `dir`) left out of the snapshot because
    /// of size limits.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub skipped_paths: Option<Vec<String>>,
    /// Why it was skipped (state `skipped`) or why paths were left out.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub reason: Option<String>,
}

/// Who wrote a message step.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub enum MessageRole {
    /// A prompt sent to the agent.
    User,
    /// The agent's reply.
    Agent,
}

/// Where a command step came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub enum CommandSource {
    /// An ACP `execute` tool call.
    Acp,
    /// An OSC 133 command block seen on the agent's terminal.
    Osc133,
}

/// Kind-specific content of a step.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(
    tag = "type",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum StepDetail {
    /// The run's starting state.
    Baseline,
    /// A prompt or an agent message.
    Message {
        /// Who wrote it.
        role: MessageRole,
        /// The text.
        text: String,
    },
    /// The agent's plan.
    Plan {
        /// The plan as it is after this step.
        entries: Vec<PlanEntry>,
    },
    /// A tool call.
    ToolCall {
        /// Harness tool call id.
        tool_call_id: String,
        /// Tool category.
        tool_kind: ToolKind,
        /// Final status.
        status: ToolCallStatus,
        /// The agent's reasoning just before the call (≤ 500 bytes).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[cfg_attr(feature = "ts", ts(optional))]
        reasoning: Option<String>,
    },
    /// A command.
    Command {
        /// Command line.
        command: String,
        /// Working directory, when known.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[cfg_attr(feature = "ts", ts(optional))]
        cwd: Option<String>,
        /// Exit code, when known.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[cfg_attr(feature = "ts", ts(optional))]
        exit_code: Option<i32>,
        /// Where it was observed.
        source: CommandSource,
    },
    /// Files changed outside a structured tool call.
    FileChange {
        /// Terminal screen excerpt around the change.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[cfg_attr(feature = "ts", ts(optional))]
        excerpt: Option<String>,
    },
    /// A resolved permission request.
    Permission {
        /// Inbox item that carried it.
        inbox_item_id: InboxItemId,
        /// What was asked (the item's title).
        request: String,
        /// How it ended.
        outcome: InboxOutcome,
        /// Who ended it.
        by: InboxResolvedBy,
    },
    /// A policy decision.
    PolicyDecision {
        /// Rule that matched.
        rule: String,
        /// What the policy decided (e.g. `allow`, `deny`).
        outcome: String,
    },
    /// A rewind of the work tree.
    Rewind {
        /// Step the work tree was restored to.
        to_seq: u32,
        /// Shadow commit holding the state just before the rewind (undo).
        safety_commit: String,
    },
}

/// One step of a run.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct StepInfo {
    /// Sequence number within the run (completion order, from 1).
    pub seq: u32,
    /// When it started, milliseconds since the Unix epoch.
    pub at: f64,
    /// When it finished, when that differs from `at`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub end_at: Option<f64>,
    /// Kind.
    pub kind: StepKind,
    /// Turn (prompt) number it belongs to; 0 before the first prompt.
    pub turn: u32,
    /// One-line summary.
    pub title: String,
    /// Kind-specific content.
    pub detail: StepDetail,
    /// File snapshot taken for it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub snapshot: Option<SnapshotInfo>,
    /// Paths (relative to the run's `dir`) it touched.
    pub paths: Vec<String>,
    /// How its snapshot is attributed (only with a snapshot).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub attribution: Option<Attribution>,
    /// Steps sharing this snapshot (attribution `merged`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub covered_seqs: Option<Vec<u32>>,
    /// `seq` of the prompt (user message step) that led to it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub prompt_seq: Option<u32>,
    /// Text in `title` or `detail` was cut (list view or size limit).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub truncated: Option<bool>,
}

/// `recorder.runs` parameters (all filters optional).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct RecorderRunsParams {
    /// Only runs of this agent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub agent_id: Option<AgentId>,
    /// Only runs recorded in this worktree / directory (canonical path).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub worktree: Option<String>,
}

/// `recorder.steps` parameters.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct RecorderStepsParams {
    /// Run.
    pub run_id: RunId,
    /// Return only steps with `seq > since`; from the first step when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub since: Option<u32>,
    /// Most steps to return, 1..=[`RECORDER_STEPS_MAX_LIMIT`] (larger values
    /// are clamped); [`RECORDER_STEPS_DEFAULT_LIMIT`] when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub limit: Option<u32>,
    /// Only these kinds; all when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub kinds: Option<Vec<StepKind>>,
}

/// `recorder.steps` result.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct RecorderStepsResult {
    /// One page of steps, by `seq`; text cut to about
    /// [`STEP_LIST_TEXT_BYTES`] (`truncated` set).
    pub steps: Vec<StepInfo>,
    /// More steps follow: call again with `since` = the last `seq` returned.
    pub more: bool,
}

/// `recorder.step` parameters.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct RecorderStepParams {
    /// Run.
    pub run_id: RunId,
    /// Step.
    pub seq: u32,
}

/// What `recorder.stepDiff` compares a step's snapshot with.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub enum StepDiffBase {
    /// The previous snapshot of the run (what the step changed).
    Previous,
    /// The work tree as it is now (what rewinding to the step would undo).
    Current,
}

/// `recorder.stepDiff` parameters.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct RecorderStepDiffParams {
    /// Run.
    pub run_id: RunId,
    /// Step (must have a snapshot, or share one).
    pub seq: u32,
    /// Comparison base; `previous` when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub against: Option<StepDiffBase>,
}

/// `recorder.stepDiff` result (paths relative to the run's `dir`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct RecorderDiffResult {
    /// Changed files.
    pub files: Vec<DiffFile>,
    /// Some files or hunks were left out because of the size budget.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub truncated: Option<bool>,
}

/// `recorder.rewindPreview` parameters.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct RecorderRewindParams {
    /// Run.
    pub run_id: RunId,
    /// Step to restore the work tree to.
    pub seq: u32,
}

/// `recorder.rewindPreview` result: what a rewind would change.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct RewindPreview {
    /// Opaque token naming the current work tree state; pass it to
    /// `recorder.rewind`, which fails with `RewindConflict` if the tree
    /// changed in between.
    pub confirm_token: String,
    /// Files the rewind would change (current state → step state).
    pub files: Vec<DiffFileStat>,
    /// A live agent working in the directory that must be idle or stopped
    /// first (rewind then fails with `InvalidAgentState`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub blocked_by: Option<AgentId>,
}

/// `recorder.rewind` parameters.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct RecorderRewindConfirmParams {
    /// Run.
    pub run_id: RunId,
    /// Step to restore the work tree to.
    pub seq: u32,
    /// `confirmToken` from `recorder.rewindPreview`.
    pub confirm_token: String,
}

/// `recorder.rewind` result.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct RewindResult {
    /// `seq` of the `rewind` step recorded for it.
    pub rewind_seq: u32,
    /// Shadow commit holding the state just before the rewind.
    pub safety_commit: String,
}

/// `recorder.fork` parameters.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct RecorderForkParams {
    /// Run to fork.
    pub run_id: RunId,
    /// Step whose snapshot the fork starts from.
    pub seq: u32,
    /// Harness for the new agent; the run's harness when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub harness_id: Option<String>,
    /// Display name for the new agent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub name: Option<String>,
    /// Instruction appended to the generated context summary.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub prompt: Option<String>,
    /// Same as `agent.create`'s `allowNpx`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub allow_npx: Option<bool>,
}

/// `recorder.fork` result.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct RecorderForkResult {
    /// The new agent.
    pub agent: AgentInfo,
    /// Its run (`forkedFrom` set).
    pub run_id: RunId,
    /// Worktree created for it (source run in a repository).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub worktree: Option<WorktreeInfo>,
    /// Context file written for harnesses that take no first prompt; it is
    /// never typed into the agent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub primer_path: Option<String>,
}

/// `recorder.blame` parameters.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct RecorderBlameParams {
    /// Worktree / recorded directory (absolute).
    pub dir: String,
    /// File, relative to `dir`.
    pub path: String,
}

/// Where a range of lines came from.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(
    tag = "type",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum BlameOrigin {
    /// Written during a recorded step.
    Step {
        /// Run.
        run_id: RunId,
        /// Step.
        seq: u32,
        /// Step kind.
        kind: StepKind,
        /// Step title.
        title: String,
        /// Agent of the run.
        agent_id: AgentId,
        /// Agent name.
        agent_name: String,
        /// Harness id.
        harness_id: String,
        /// Step time, milliseconds since the Unix epoch.
        at: f64,
        /// Prompt that led to the step (≤ 500 bytes).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[cfg_attr(feature = "ts", ts(optional))]
        prompt: Option<String>,
        /// The agent's reasoning for the step.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[cfg_attr(feature = "ts", ts(optional))]
        reasoning: Option<String>,
    },
    /// Already there when recording started.
    Base,
    /// Changed outside any recorded step (e.g. by the user, not snapshotted
    /// yet).
    Unrecorded,
}

/// A range of lines with one origin.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct BlameRange {
    /// First line, 1-based.
    pub start: u32,
    /// Last line, 1-based, inclusive.
    pub end: u32,
    /// Index into `origins`.
    pub origin: u32,
}

/// `recorder.blame` result for the file as it is now.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct BlameResult {
    /// File, relative to `dir`.
    pub path: String,
    /// Distinct origins, referenced by index from `ranges`.
    pub origins: Vec<BlameOrigin>,
    /// Consecutive line ranges covering the file, in order.
    pub ranges: Vec<BlameRange>,
}

/// `recorder.export` parameters.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct RecorderExportParams {
    /// Run.
    pub run_id: RunId,
    /// Absolute directory to write `<run>.forge-run.jsonl` into; the
    /// daemon's export directory when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub dest: Option<String>,
}

/// `recorder.export` result.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct RecorderExportResult {
    /// Absolute path of the written file.
    pub path: String,
    /// Its size in bytes.
    pub bytes: u32,
}

/// `recorder.gc` parameters.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct RecorderGcParams {
    /// Only report what would be pruned.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub dry_run: Option<bool>,
}

/// `recorder.gc` result.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct GcReport {
    /// Runs pruned (or that would be, with `dryRun`).
    pub runs_pruned: u32,
    /// Recorder storage size before, in bytes.
    pub bytes_before: f64,
    /// Recorder storage size after (estimated with `dryRun`), in bytes.
    pub bytes_after: f64,
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn enum_spellings() {
        assert_eq!(
            serde_json::to_value(StepKind::PolicyDecision).unwrap(),
            json!("policyDecision")
        );
        assert_eq!(
            serde_json::to_value(SnapshotState::Gced).unwrap(),
            json!("gced")
        );
        assert_eq!(
            serde_json::to_value(CommandSource::Osc133).unwrap(),
            json!("osc133")
        );
        assert_eq!(
            serde_json::to_value(StepDetail::Baseline).unwrap(),
            json!({"type": "baseline"})
        );
        assert_eq!(
            serde_json::to_value(BlameOrigin::Unrecorded).unwrap(),
            json!({"type": "unrecorded"})
        );
    }

    #[test]
    fn optionals_absent_on_the_wire() {
        let p: RecorderRunsParams = serde_json::from_value(json!({})).unwrap();
        assert_eq!(p, RecorderRunsParams::default());
        assert_eq!(serde_json::to_value(&p).unwrap(), json!({}));
        let p: RecorderStepsParams = serde_json::from_value(json!({"runId": "r"})).unwrap();
        assert_eq!((p.since, p.limit, p.kinds), (None, None, None));
        let p: RecorderGcParams = serde_json::from_value(json!({})).unwrap();
        assert_eq!(p.dry_run, None);
        let d: StepDetail =
            serde_json::from_value(json!({"type": "command", "command": "make", "source": "acp"}))
                .unwrap();
        assert_eq!(
            d,
            StepDetail::Command {
                command: "make".into(),
                cwd: None,
                exit_code: None,
                source: CommandSource::Acp
            }
        );
    }
}
