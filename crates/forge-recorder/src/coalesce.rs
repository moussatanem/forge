//! Pure step coalescer (D-058, D-059).
//!
//! A [`Coalescer`] turns what the daemon observes about one agent
//! ([`Observation`]s) into recorded steps ([`StepDraft`]) and snapshot
//! requests ([`SnapshotRequest`]). It does no I/O and reads no clock: every
//! observation comes with its time, so the same input always gives the same
//! output.
//!
//! Structured (ACP / Demo) runs:
//! - a prompt (Forge-sent, echoed as `userMessage`) is a `message` step with
//!   role `user` and starts a new turn;
//! - agent message chunks coalesce into one `message` step, closed by the
//!   next non-chunk update (thought chunks, usage and stderr do not close it)
//!   or by the end of the turn;
//! - a tool call becomes a step when it completes or fails (`execute` tool
//!   calls become `command` steps); the thought just before it (≤
//!   [`Limits::reasoning_max_bytes`]) is kept as its `reasoning`;
//! - a plan update that changes the plan is a `plan` step.
//!
//! Terminal (PTY) runs additionally get one `fileChange` step per activity
//! burst (status `working` until `idle` / `waitingInput` / `error` / `done`),
//! carrying the latest screen excerpt (≤ [`Limits::excerpt_max_lines`]
//! lines). Both kinds record resolved permissions, policy decisions and
//! OSC 133 command blocks.
//!
//! Snapshot requests (debounced by the caller) are emitted after a
//! file-capable tool call completes (once no other file-capable tool call is
//! still open, so parallel calls share one snapshot and are marked
//! `merged`), at turn end, at the end of a PTY burst, after an OSC 133
//! command block and on `filesChanged` while nothing is in flight. A request
//! lists the step seqs it covers; an empty list is a catch-up snapshot whose
//! changes belong to no step.

use std::path::Path;

use forge_protocol::agent::{
    AgentStatus, AgentUpdate, AgentUpdateRecord, HarnessKind, PlanEntry, PlanEntryStatus,
    ToolCallStatus, ToolContent, ToolKind,
};
use forge_protocol::inbox::{InboxDecision, InboxItem, InboxOutcome, InboxResolution};
use forge_protocol::recorder::{
    CommandSource, MessageRole, SnapshotInfo, SnapshotState, StepDetail, StepInfo, StepKind,
};

use crate::limits::Limits;
use crate::text::{cap_step_text, one_line, truncate};

/// Longest step title, in bytes.
pub const TITLE_MAX_BYTES: usize = 120;

/// How a run's agent reports what it does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunMode {
    /// Structured transcript updates (ACP, Demo).
    Structured,
    /// A terminal program: status heuristics, screen excerpts, OSC 133.
    Terminal,
}

impl RunMode {
    /// Mode for a harness kind.
    pub fn for_harness(kind: HarnessKind) -> Self {
        match kind {
            HarnessKind::Pty => RunMode::Terminal,
            HarnessKind::Acp | HarnessKind::Demo => RunMode::Structured,
        }
    }
}

/// Something the daemon observed about a recorded agent.
#[derive(Debug, Clone, PartialEq)]
pub enum Observation {
    /// A transcript update (its own `at` is used).
    Update(AgentUpdateRecord),
    /// The agent's status changed.
    Status(AgentStatus),
    /// Forge sent a prompt (`agent.create` initial prompt, `agent.prompt`).
    /// Deduplicated against the `userMessage` echo of the same text.
    PromptSent {
        /// Prompt text.
        text: String,
    },
    /// An inbox item was resolved.
    Permission {
        /// The item as it was pending.
        item: InboxItem,
        /// How it ended.
        resolution: InboxResolution,
    },
    /// The policy engine decided something.
    PolicyDecision {
        /// Rule that matched.
        rule: String,
        /// Decision (`allow`, `deny`, ...).
        outcome: String,
        /// One-line description of what was decided on.
        title: String,
        /// Paths concerned (absolute or relative to the run's dir).
        paths: Vec<String>,
    },
    /// An OSC 133 command block finished on the agent's terminal.
    CommandBlock {
        /// Command line.
        command: String,
        /// Working directory, when known.
        cwd: Option<String>,
        /// Exit code, when known.
        exit: Option<i32>,
        /// Start time (ms since the epoch).
        start: f64,
        /// End time (ms since the epoch).
        end: f64,
    },
    /// The daemon's view of changed files (full set, absolute paths).
    FilesChanged(Vec<String>),
    /// Latest terminal screen text (ANSI-stripped) of a PTY agent.
    ScreenExcerpt(String),
}

/// Why a snapshot is requested.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SnapshotTrigger {
    /// Start of the run.
    Baseline,
    /// A file-capable tool call finished.
    ToolCall,
    /// A turn ended.
    TurnEnd,
    /// A PTY activity burst ended.
    BurstEnd,
    /// An OSC 133 command block ended.
    Command,
    /// The set of changed files changed while nothing was in flight.
    FilesChanged,
    /// A step pushed by the caller ([`Coalescer::push_step`]).
    Explicit,
}

/// A request to snapshot the work tree.
#[derive(Debug, Clone, PartialEq)]
pub struct SnapshotRequest {
    /// Why.
    pub trigger: SnapshotTrigger,
    /// When it was requested (ms since the epoch).
    pub at: f64,
    /// Steps the snapshot is attributed to (`exact` for one, `merged` for
    /// several; the caller unions the seqs of requests it debounces into
    /// one snapshot). Empty: a catch-up snapshot owned by no step.
    pub seqs: Vec<u32>,
}

/// A completed step, ready to be logged.
#[derive(Debug, Clone, PartialEq)]
pub struct StepDraft {
    /// The step (`seq` assigned; `snapshot` is `pending` when it awaits one).
    pub step: StepInfo,
    /// The step will be covered by a snapshot request (in this or a later
    /// output).
    pub awaits_snapshot: bool,
}

/// What one observation produced.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Coalesced {
    /// Completed steps, in seq order.
    pub steps: Vec<StepDraft>,
    /// Snapshot requests, in order.
    pub snapshots: Vec<SnapshotRequest>,
}

impl Coalesced {
    /// Nothing produced.
    pub fn is_empty(&self) -> bool {
        self.steps.is_empty() && self.snapshots.is_empty()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PromptOrigin {
    Sent,
    Echo,
}

#[derive(Debug)]
struct OpenMessage {
    at: f64,
    last_at: f64,
    text: String,
    cut: bool,
}

#[derive(Debug)]
struct OpenTool {
    id: String,
    title: String,
    kind: ToolKind,
    status: ToolCallStatus,
    paths: Vec<String>,
    command: Option<String>,
    at: f64,
    reasoning: Option<String>,
}

/// Step coalescer for one run. See the module docs.
#[derive(Debug)]
pub struct Coalescer {
    mode: RunMode,
    dir: String,
    max_text: usize,
    reasoning_max: usize,
    excerpt_lines: usize,
    next_seq: u32,
    turn: u32,
    prompt_seq: Option<u32>,
    status: Option<AgentStatus>,
    message: Option<OpenMessage>,
    thought: String,
    thought_cut: bool,
    last_was_thought: bool,
    tools: Vec<OpenTool>,
    plan: Option<Vec<PlanEntry>>,
    burst: Option<f64>,
    excerpt: Option<String>,
    files: Vec<String>,
    pending_cover: Vec<u32>,
    prompt_dedupe: Option<(String, PromptOrigin)>,
}

fn file_capable(kind: ToolKind) -> bool {
    matches!(
        kind,
        ToolKind::Edit | ToolKind::Delete | ToolKind::Move | ToolKind::Execute | ToolKind::Other
    )
}

fn in_turn(s: Option<AgentStatus>) -> bool {
    matches!(
        s,
        Some(AgentStatus::Working) | Some(AgentStatus::WaitingApproval)
    )
}

fn pending_snapshot() -> SnapshotInfo {
    SnapshotInfo {
        state: SnapshotState::Pending,
        commit: None,
        tree: None,
        files: 0,
        insertions: 0,
        deletions: 0,
        skipped_paths: None,
        reason: None,
    }
}

fn last_lines(s: &str, n: usize) -> String {
    let lines: Vec<&str> = s.trim_end().lines().collect();
    let start = lines.len().saturating_sub(n);
    lines[start..].join("\n")
}

impl Coalescer {
    /// A coalescer for a run recording `dir` (canonical absolute path; tool
    /// paths under it are stored relative to it).
    pub fn new(mode: RunMode, dir: impl Into<String>, limits: &Limits) -> Self {
        Coalescer {
            mode,
            dir: dir.into(),
            max_text: limits.max_step_text_bytes,
            reasoning_max: limits.reasoning_max_bytes,
            excerpt_lines: limits.excerpt_max_lines,
            next_seq: 1,
            turn: 0,
            prompt_seq: None,
            status: None,
            message: None,
            thought: String::new(),
            thought_cut: false,
            last_was_thought: false,
            tools: Vec::new(),
            plan: None,
            burst: None,
            excerpt: None,
            files: Vec::new(),
            pending_cover: Vec::new(),
            prompt_dedupe: None,
        }
    }

    /// Mode.
    pub fn mode(&self) -> RunMode {
        self.mode
    }

    /// Seq the next step will get.
    pub fn next_seq(&self) -> u32 {
        self.next_seq
    }

    /// Current turn (0 before the first prompt).
    pub fn turn(&self) -> u32 {
        self.turn
    }

    /// Latest full set of changed files seen (absolute paths).
    pub fn files(&self) -> &[String] {
        &self.files
    }

    /// The baseline step (call first; it gets seq 1) and its snapshot
    /// request.
    pub fn baseline(&mut self, at: f64) -> Coalesced {
        let mut out = Coalesced::default();
        let seq = self.emit(
            &mut out,
            at,
            None,
            StepKind::Baseline,
            "Baseline".into(),
            StepDetail::Baseline,
            Vec::new(),
            true,
        );
        out.snapshots.push(SnapshotRequest {
            trigger: SnapshotTrigger::Baseline,
            at,
            seqs: vec![seq],
        });
        out
    }

    /// Records a step built by the caller (e.g. a `rewind` step), with the
    /// current turn and prompt. With `snapshot`, a request covering it is
    /// returned too.
    pub fn push_step(
        &mut self,
        at: f64,
        kind: StepKind,
        title: String,
        detail: StepDetail,
        paths: Vec<String>,
        snapshot: bool,
    ) -> Coalesced {
        let mut out = Coalesced::default();
        let seq = self.emit(&mut out, at, None, kind, title, detail, paths, snapshot);
        if snapshot {
            out.snapshots.push(SnapshotRequest {
                trigger: SnapshotTrigger::Explicit,
                at,
                seqs: vec![seq],
            });
        }
        out
    }

    /// Feeds one observation observed at `at` (ms since the epoch; updates
    /// use their own time).
    pub fn observe(&mut self, at: f64, o: Observation) -> Coalesced {
        let mut out = Coalesced::default();
        match o {
            Observation::Update(rec) => self.update(&mut out, rec),
            Observation::Status(s) => self.status(&mut out, at, s),
            Observation::PromptSent { text } => {
                self.prompt(&mut out, at, text, PromptOrigin::Sent);
            }
            Observation::Permission { item, resolution } => {
                self.permission(&mut out, at, item, resolution);
            }
            Observation::PolicyDecision {
                rule,
                outcome,
                title,
                paths,
            } => {
                let paths = self.rel_paths(paths);
                self.emit(
                    &mut out,
                    at,
                    None,
                    StepKind::PolicyDecision,
                    one_line(&title, TITLE_MAX_BYTES),
                    StepDetail::PolicyDecision { rule, outcome },
                    paths,
                    false,
                );
            }
            Observation::CommandBlock {
                command,
                cwd,
                exit,
                start,
                end,
            } => {
                let title = one_line(&command, TITLE_MAX_BYTES);
                let seq = self.emit(
                    &mut out,
                    start,
                    Some(end),
                    StepKind::Command,
                    title,
                    StepDetail::Command {
                        command,
                        cwd,
                        exit_code: exit,
                        source: CommandSource::Osc133,
                    },
                    Vec::new(),
                    true,
                );
                self.pending_cover.push(seq);
                self.flush_cover(&mut out, end, SnapshotTrigger::Command, false);
            }
            Observation::FilesChanged(paths) => self.files_changed(&mut out, at, paths),
            Observation::ScreenExcerpt(s) => {
                self.excerpt = Some(last_lines(&s, self.excerpt_lines));
            }
        }
        out
    }

    /// Closes whatever is open (end of the run): message, tool calls, PTY
    /// burst, and requests a final snapshot.
    pub fn finish(&mut self, at: f64) -> Coalesced {
        let mut out = Coalesced::default();
        self.end_turn(&mut out, at);
        self.status = Some(AgentStatus::Done);
        out
    }

    fn update(&mut self, out: &mut Coalesced, rec: AgentUpdateRecord) {
        let at = rec.at;
        let was_thought = std::mem::replace(&mut self.last_was_thought, false);
        match rec.update {
            AgentUpdate::UserMessage { text } => {
                self.prompt(out, at, text, PromptOrigin::Echo);
            }
            AgentUpdate::AgentMessageChunk { text } => {
                let max = self.max_text;
                let m = self.message.get_or_insert_with(|| OpenMessage {
                    at,
                    last_at: at,
                    text: String::new(),
                    cut: false,
                });
                m.last_at = at;
                if !m.cut {
                    m.text.push_str(&text);
                    m.cut = truncate(&mut m.text, max);
                }
            }
            AgentUpdate::ThoughtChunk { text } => {
                if !was_thought {
                    self.thought.clear();
                    self.thought_cut = false;
                }
                self.last_was_thought = true;
                if !self.thought_cut {
                    self.thought.push_str(&text);
                    self.thought_cut = truncate(&mut self.thought, self.reasoning_max);
                }
            }
            AgentUpdate::ToolCall(tc) => {
                self.close_message(out);
                let reasoning = self.take_thought();
                let mut paths: Vec<String> = tc.locations.iter().map(|l| l.path.clone()).collect();
                paths.extend(diff_paths(&tc.content));
                let tool = OpenTool {
                    id: tc.tool_call_id,
                    title: tc.title,
                    kind: tc.tool_kind,
                    status: tc.status,
                    paths: self.rel_paths(paths),
                    command: tc.command,
                    at,
                    reasoning,
                };
                self.tools.retain(|t| t.id != tool.id);
                let done = matches!(
                    tool.status,
                    ToolCallStatus::Completed | ToolCallStatus::Failed
                );
                self.tools.push(tool);
                if done {
                    self.complete_tool(out, at, self.tools.len() - 1);
                }
            }
            AgentUpdate::ToolCallUpdate(u) => {
                self.close_message(out);
                let Some(idx) = self.tools.iter().position(|t| t.id == u.tool_call_id) else {
                    return;
                };
                let mut new_paths = None;
                if u.locations.is_some() || u.content.is_some() {
                    let mut p: Vec<String> = u
                        .locations
                        .iter()
                        .flatten()
                        .map(|l| l.path.clone())
                        .collect();
                    if let Some(c) = &u.content {
                        p.extend(diff_paths(c));
                    }
                    new_paths = Some(self.rel_paths(p));
                }
                let t = &mut self.tools[idx];
                if let Some(title) = u.title {
                    t.title = title;
                }
                if let Some(k) = u.tool_kind {
                    t.kind = k;
                }
                if let Some(c) = u.command {
                    t.command = Some(c);
                }
                if let Some(p) = new_paths {
                    t.paths.extend(p);
                    t.paths.sort();
                    t.paths.dedup();
                }
                if let Some(s) = u.status {
                    t.status = s;
                    if matches!(s, ToolCallStatus::Completed | ToolCallStatus::Failed) {
                        self.complete_tool(out, at, idx);
                    }
                }
            }
            AgentUpdate::Plan { entries } => {
                self.close_message(out);
                if self.plan.as_ref() != Some(&entries) {
                    let done = entries
                        .iter()
                        .filter(|e| e.status == PlanEntryStatus::Completed)
                        .count();
                    let title = format!("Plan: {done}/{} done", entries.len());
                    self.plan = Some(entries.clone());
                    self.emit(
                        out,
                        at,
                        None,
                        StepKind::Plan,
                        title,
                        StepDetail::Plan { entries },
                        Vec::new(),
                        false,
                    );
                }
            }
            AgentUpdate::FilesChanged { paths } => {
                self.close_message(out);
                self.files_changed(out, at, paths);
            }
            AgentUpdate::Usage(_) | AgentUpdate::Stderr { .. } => {
                self.last_was_thought = was_thought;
            }
        }
    }

    fn status(&mut self, out: &mut Coalesced, at: f64, s: AgentStatus) {
        let prev = self.status;
        if prev == Some(s) {
            return;
        }
        self.status = Some(s);
        match s {
            AgentStatus::Working | AgentStatus::WaitingApproval => {
                if self.mode == RunMode::Terminal && self.burst.is_none() {
                    self.burst = Some(at);
                }
            }
            AgentStatus::Idle
            | AgentStatus::WaitingInput
            | AgentStatus::Error
            | AgentStatus::Done => {
                if in_turn(prev) || self.burst.is_some() {
                    self.end_turn(out, at);
                }
            }
            AgentStatus::Starting => {}
        }
    }

    fn end_turn(&mut self, out: &mut Coalesced, at: f64) {
        self.close_message(out);
        while !self.tools.is_empty() {
            let last = self.tools.len() - 1;
            self.complete_tool(out, at, last);
        }
        self.thought.clear();
        self.thought_cut = false;
        self.last_was_thought = false;
        if let Some(start) = self.burst.take() {
            let excerpt = self.excerpt.take();
            let secs = ((at - start).max(0.0) / 1000.0).round();
            let seq = self.emit(
                out,
                start,
                Some(at),
                StepKind::FileChange,
                format!("Terminal activity ({secs:.0} s)"),
                StepDetail::FileChange { excerpt },
                Vec::new(),
                true,
            );
            self.pending_cover.push(seq);
            self.flush_cover(out, at, SnapshotTrigger::BurstEnd, true);
        } else {
            self.flush_cover(out, at, SnapshotTrigger::TurnEnd, true);
        }
    }

    fn prompt(&mut self, out: &mut Coalesced, at: f64, text: String, origin: PromptOrigin) {
        if let Some((t, o)) = &self.prompt_dedupe
            && *t == text
            && *o != origin
        {
            self.prompt_dedupe = None;
            return;
        }
        self.close_message(out);
        self.thought.clear();
        self.thought_cut = false;
        self.turn = self.turn.saturating_add(1);
        let title = one_line(&text, TITLE_MAX_BYTES);
        let seq = self.emit(
            out,
            at,
            None,
            StepKind::Message,
            title,
            StepDetail::Message {
                role: MessageRole::User,
                text: text.clone(),
            },
            Vec::new(),
            false,
        );
        if let Some(d) = out.steps.last_mut() {
            d.step.prompt_seq = None;
        }
        self.prompt_seq = Some(seq);
        self.prompt_dedupe = Some((text, origin));
    }

    fn permission(
        &mut self,
        out: &mut Coalesced,
        at: f64,
        item: InboxItem,
        resolution: InboxResolution,
    ) {
        let verb = match resolution.outcome {
            InboxOutcome::Decision {
                decision: InboxDecision::AllowOnce | InboxDecision::AllowAlways,
            } => "Allowed",
            InboxOutcome::Decision {
                decision: InboxDecision::Reject,
            } => "Rejected",
            InboxOutcome::Cancelled => "Cancelled",
        };
        let title = one_line(&format!("{verb}: {}", item.title), TITLE_MAX_BYTES);
        let paths = self.rel_paths(item.paths.unwrap_or_default());
        self.emit(
            out,
            at,
            None,
            StepKind::Permission,
            title,
            StepDetail::Permission {
                inbox_item_id: item.id,
                request: item.title,
                outcome: resolution.outcome,
                by: resolution.by,
            },
            paths,
            false,
        );
    }

    fn files_changed(&mut self, out: &mut Coalesced, at: f64, paths: Vec<String>) {
        if paths == self.files {
            return;
        }
        self.files = paths;
        let busy = self.burst.is_some() || self.tools.iter().any(|t| file_capable(t.kind));
        if !busy {
            self.flush_cover(out, at, SnapshotTrigger::FilesChanged, true);
        }
    }

    fn take_thought(&mut self) -> Option<String> {
        self.last_was_thought = false;
        self.thought_cut = false;
        let t = std::mem::take(&mut self.thought);
        let t = t.trim().to_owned();
        (!t.is_empty()).then_some(t)
    }

    fn close_message(&mut self, out: &mut Coalesced) {
        let Some(m) = self.message.take() else {
            return;
        };
        if m.text.trim().is_empty() {
            return;
        }
        let title = one_line(&m.text, TITLE_MAX_BYTES);
        let end = (m.last_at > m.at).then_some(m.last_at);
        self.emit(
            out,
            m.at,
            end,
            StepKind::Message,
            title,
            StepDetail::Message {
                role: MessageRole::Agent,
                text: m.text,
            },
            Vec::new(),
            false,
        );
        if m.cut
            && let Some(d) = out.steps.last_mut()
        {
            d.step.truncated = Some(true);
        }
    }

    fn complete_tool(&mut self, out: &mut Coalesced, at: f64, idx: usize) {
        let t = self.tools.remove(idx);
        let capable = file_capable(t.kind);
        let end = (at > t.at).then_some(at);
        let (kind, title, detail) = if t.kind == ToolKind::Execute {
            let command = t.command.clone().unwrap_or_else(|| t.title.clone());
            (
                StepKind::Command,
                one_line(&command, TITLE_MAX_BYTES),
                StepDetail::Command {
                    command,
                    cwd: None,
                    exit_code: None,
                    source: CommandSource::Acp,
                },
            )
        } else {
            (
                StepKind::ToolCall,
                one_line(&t.title, TITLE_MAX_BYTES),
                StepDetail::ToolCall {
                    tool_call_id: t.id,
                    tool_kind: t.kind,
                    status: t.status,
                    reasoning: t.reasoning,
                },
            )
        };
        let seq = self.emit(out, t.at, end, kind, title, detail, t.paths, capable);
        if capable {
            self.pending_cover.push(seq);
            if !self.tools.iter().any(|t| file_capable(t.kind)) {
                self.flush_cover(out, at, SnapshotTrigger::ToolCall, false);
            }
        }
    }

    /// Emits a request for the pending covered steps. With `always`, emits
    /// one even when nothing is pending (catch-up snapshot).
    fn flush_cover(
        &mut self,
        out: &mut Coalesced,
        at: f64,
        trigger: SnapshotTrigger,
        always: bool,
    ) {
        if self.pending_cover.is_empty() && !always {
            return;
        }
        out.snapshots.push(SnapshotRequest {
            trigger,
            at,
            seqs: std::mem::take(&mut self.pending_cover),
        });
    }

    fn rel_paths(&self, paths: Vec<String>) -> Vec<String> {
        let dir = Path::new(&self.dir);
        let mut out: Vec<String> = paths
            .into_iter()
            .map(|p| match Path::new(&p).strip_prefix(dir) {
                Ok(r) if r.as_os_str().is_empty() => ".".to_owned(),
                Ok(r) => r.to_string_lossy().into_owned(),
                Err(_) => p,
            })
            .collect();
        out.sort();
        out.dedup();
        out
    }

    #[allow(clippy::too_many_arguments)]
    fn emit(
        &mut self,
        out: &mut Coalesced,
        at: f64,
        end_at: Option<f64>,
        kind: StepKind,
        title: String,
        detail: StepDetail,
        paths: Vec<String>,
        awaits_snapshot: bool,
    ) -> u32 {
        let seq = self.next_seq;
        self.next_seq = self.next_seq.saturating_add(1);
        self.prompt_dedupe = None;
        let mut step = StepInfo {
            seq,
            at,
            end_at,
            kind,
            turn: self.turn,
            title,
            detail,
            snapshot: awaits_snapshot.then(pending_snapshot),
            paths,
            attribution: None,
            covered_seqs: None,
            prompt_seq: self.prompt_seq,
            truncated: None,
        };
        cap_step_text(&mut step, self.max_text);
        out.steps.push(StepDraft {
            step,
            awaits_snapshot,
        });
        seq
    }
}

fn diff_paths(content: &[ToolContent]) -> impl Iterator<Item = String> + '_ {
    content.iter().filter_map(|c| match c {
        ToolContent::Diff(d) => Some(d.path.clone()),
        ToolContent::Text { .. } => None,
    })
}

#[cfg(test)]
#[path = "coalesce_tests.rs"]
mod tests;
