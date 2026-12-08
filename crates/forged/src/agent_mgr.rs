//! Agents managed by the daemon (the Harness concept): creation through a
//! harness registry, one actor task per agent that turns adapter events into
//! status changes, a bounded transcript and daemon events, and the
//! prompt / cancel / stop / remove commands.
//!
//! Agents live in memory only (D-035) and keep running when clients
//! disconnect; [`AgentManager::shutdown`] stops them with the daemon.
//!
//! Worktree locations (D-041) get a fresh git worktree under
//! `<data>/worktrees/<repo-hash>/<agent-short-id>` on a new branch
//! `forge/<slug>-<short>`. Files changed (`filesChanged`, always a full
//! snapshot) are the working tree's `git status` merged with the paths of
//! completed edit-like tool calls; see [`FilesTracker`].

use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::ffi::OsString;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use forge_agents::adapter::{
    AgentCommand, AgentEvent, ExitInfo, PermReqId, PermissionPayload, PtyHost,
};
use forge_agents::primer::PrimerDelivery;
use forge_agents::status::{Transition, next};
use forge_agents::{DetectConfig, HarnessUnavailable, Registry, ResolveOptions, ResolvedHarness};
use forge_protocol::agent::{
    AGENT_GET_MAX_LIMIT, AGENT_GET_PAGE_BYTES, AgentCreateParams, AgentGetResult, AgentId,
    AgentInfo, AgentLocation, AgentStatus, AgentUpdate, AgentUpdateRecord, HarnessInfo,
    HarnessKind, HarnessUnavailableData, MAX_AGENTS, MAX_PROMPT_BYTES, TRANSCRIPT_MAX_BYTES,
    TRANSCRIPT_MAX_UPDATES, ToolCallStatus, ToolContent, ToolKind, WorktreeInfo,
};
use forge_protocol::event::Event;
use forge_protocol::inbox::{InboxDecision, InboxItem, InboxItemId, InboxKind};
use forge_protocol::rpc::{ErrorCode, RpcError};
use tokio::sync::{broadcast, mpsc, watch};

use crate::inbox::Inbox;
use crate::limits::cap_update;
use crate::recorder_svc::{AgentRun, RecorderSvc};
use crate::session_mgr::{SessionManager, lock, now_ms};
use crate::workspace::{check_clean, check_dir, git_err, path_hash, short_id, slug};

/// Overrides where the Demo agent binary is found (debug builds only,
/// D-034).
pub(crate) const FAKE_AGENT_BIN_ENV: &str = "FORGE_FAKE_AGENT_BIN";
/// Extra whitespace-separated arguments for the Demo agent (tests use
/// `--speed 0`; debug builds only).
pub(crate) const FAKE_AGENT_ARGS_ENV: &str = "FORGE_FAKE_AGENT_ARGS";
/// PATH used for harness detection instead of the daemon's own (debug builds
/// only), so tests and the e2e never find, probe or launch a real harness.
pub(crate) const HARNESS_PATH_ENV: &str = "FORGE_HARNESS_PATH";
/// File name of the Demo agent binary.
const FAKE_AGENT_BIN: &str = "forge-fake-agent";

/// Adapter events buffered per agent.
const EVENT_QUEUE: usize = 256;
/// Longest agent display name, in bytes.
const MAX_NAME_BYTES: usize = 256;
/// How long shutdown waits for graceful stops before forcing.
const SHUTDOWN_GRACE: Duration = Duration::from_secs(5);
/// How long shutdown waits after forcing.
const SHUTDOWN_FORCE_GRACE: Duration = Duration::from_secs(2);
/// Most stderr characters copied into `lastError`.
const ERROR_TAIL_CHARS: usize = 2000;
/// Unfinished tool calls tracked per agent for `filesChanged`.
const MAX_TRACKED_TOOL_CALLS: usize = 4096;
/// Most paths in one `filesChanged` snapshot.
const MAX_FILES: usize = 10_000;

fn err(code: ErrorCode, msg: impl Into<String>) -> RpcError {
    RpcError::new(code, msg)
}

fn not_found(id: &AgentId) -> RpcError {
    err(ErrorCode::AgentNotFound, format!("no agent {id}"))
}

fn invalid_state(msg: impl Into<String>) -> RpcError {
    err(ErrorCode::InvalidAgentState, msg)
}

fn not_running() -> RpcError {
    invalid_state("agent is not running")
}

// ---------------------------------------------------------------------------
// Harness registry
// ---------------------------------------------------------------------------

/// A boxed `Send` future (the registry is async; no async-trait).
pub(crate) type BoxFut<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Knows which harnesses exist and how to launch them. Implemented by
/// [`forge_agents::Registry`]; unit tests plug in a stub.
pub(crate) trait HarnessSource: Send + Sync + std::fmt::Debug {
    /// Every visible harness with its availability (`agent.harnesses`).
    fn list(&self, refresh: bool) -> BoxFut<'_, Vec<HarnessInfo>>;
    /// The launch plan and adapter for `id`.
    fn resolve<'a>(
        &'a self,
        id: &'a str,
        opts: &'a ResolveOptions,
    ) -> BoxFut<'a, Result<ResolvedHarness, HarnessUnavailable>>;
}

impl HarnessSource for Registry {
    fn list(&self, refresh: bool) -> BoxFut<'_, Vec<HarnessInfo>> {
        Box::pin(Registry::list(self, refresh))
    }

    fn resolve<'a>(
        &'a self,
        id: &'a str,
        opts: &'a ResolveOptions,
    ) -> BoxFut<'a, Result<ResolvedHarness, HarnessUnavailable>> {
        Box::pin(Registry::resolve(self, id, opts))
    }
}

/// A development-only variable: read in debug builds, ignored in release
/// builds (D-034).
fn dev_env(name: &str) -> Option<OsString> {
    if cfg!(debug_assertions) {
        std::env::var_os(name).filter(|v| !v.is_empty())
    } else {
        None
    }
}

/// PATH searched for harnesses: the daemon's own, or [`HARNESS_PATH_ENV`]
/// in debug builds.
fn detection_path() -> OsString {
    dev_env(HARNESS_PATH_ENV)
        .or_else(|| std::env::var_os("PATH"))
        .unwrap_or_default()
}

/// The daemon's registry: harness detection on [`detection_path`], the
/// Demo agent found by [`locate_fake_agent`], and `npx` launches running in
/// `npx_cwd` (a daemon-owned directory, never a repository).
pub(crate) fn builtin_registry(npx_cwd: PathBuf) -> Registry {
    Registry::new(
        DetectConfig::new(detection_path())
            .with_demo_program(locate_fake_agent())
            .with_npx_cwd(Some(npx_cwd)),
    )
}

/// `HarnessUnavailable` error with [`HarnessUnavailableData`] as data.
fn unavailable(e: &HarnessUnavailable) -> RpcError {
    let data = HarnessUnavailableData {
        harness_id: e.harness_id.clone(),
        reason: e.reason.clone(),
        install_hint: e.install_hint.clone(),
        alternative: e.alternative.clone(),
    };
    err(ErrorCode::HarnessUnavailable, e.to_string())
        .with_data(serde_json::to_value(data).unwrap_or_default())
}

/// Extra Demo agent arguments from [`FAKE_AGENT_ARGS_ENV`].
fn fake_agent_args() -> Vec<OsString> {
    dev_env(FAKE_AGENT_ARGS_ENV)
        .map(|s| {
            s.to_string_lossy()
                .split_whitespace()
                .map(OsString::from)
                .collect()
        })
        .unwrap_or_default()
}

fn is_file(p: &Path) -> bool {
    std::fs::metadata(p).is_ok_and(|m| m.is_file())
}

/// Finds the Demo agent binary: `$FORGE_FAKE_AGENT_BIN` (debug builds),
/// else next to the daemon executable, else (debug builds) the workspace
/// `target/debug`.
pub(crate) fn locate_fake_agent() -> Option<PathBuf> {
    if let Some(p) = dev_env(FAKE_AGENT_BIN_ENV) {
        // An explicit override is used as given (or reported missing).
        let p = PathBuf::from(p);
        return is_file(&p).then_some(p);
    }
    if let Some(dir) = std::env::current_exe()
        .ok()
        .and_then(|e| e.parent().map(Path::to_path_buf))
    {
        let p = dir.join(FAKE_AGENT_BIN);
        if is_file(&p) {
            return Some(p);
        }
    }
    #[cfg(debug_assertions)]
    {
        let p = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/debug")
            .join(FAKE_AGENT_BIN);
        if is_file(&p) {
            return Some(p);
        }
    }
    None
}

// ---------------------------------------------------------------------------
// Agents
// ---------------------------------------------------------------------------

/// Transcript ring with a count and an approximate byte budget.
#[derive(Debug, Default)]
struct Transcript {
    records: VecDeque<(AgentUpdateRecord, usize)>,
    bytes: usize,
    next_seq: u32,
}

impl Transcript {
    /// Appends an update, capped to the size limits
    /// ([`crate::limits`]), and returns its record.
    fn push(&mut self, update: AgentUpdate) -> AgentUpdateRecord {
        self.next_seq = self.next_seq.saturating_add(1);
        let (update, truncated, json) = cap_update(update);
        let rec = AgentUpdateRecord {
            seq: self.next_seq,
            at: now_ms(),
            update,
            truncated: truncated.then_some(true),
        };
        // Serialised size plus envelope overhead; good enough for a budget.
        let size = json + 64;
        self.records.push_back((rec.clone(), size));
        self.bytes += size;
        while self.records.len() > TRANSCRIPT_MAX_UPDATES as usize
            || (self.bytes > TRANSCRIPT_MAX_BYTES as usize && self.records.len() > 1)
        {
            if let Some((_, s)) = self.records.pop_front() {
                self.bytes -= s;
            }
        }
        rec
    }

    /// One `agent.get` page: updates with `seq > since`, oldest first, at
    /// most `limit` of them and about [`AGENT_GET_PAGE_BYTES`] (always at
    /// least one). Returns the page and whether more follow.
    fn page(&self, since: u32, limit: u32) -> (Vec<AgentUpdateRecord>, bool) {
        // Seqs are consecutive, so the ring is sorted by seq.
        let start = self.records.partition_point(|(r, _)| r.seq <= since);
        let limit = limit.clamp(1, AGENT_GET_MAX_LIMIT) as usize;
        let mut out = Vec::new();
        let mut bytes = 0usize;
        for (r, size) in self.records.iter().skip(start) {
            if out.len() >= limit
                || (!out.is_empty() && bytes + size > AGENT_GET_PAGE_BYTES as usize)
            {
                break;
            }
            bytes += size;
            out.push(r.clone());
        }
        let more = start + out.len() < self.records.len();
        (out, more)
    }

    /// Every retained update after `since` (tests).
    #[cfg(test)]
    fn since(&self, since: Option<u32>) -> Vec<AgentUpdateRecord> {
        let since = since.unwrap_or(0);
        self.records
            .iter()
            .filter(|(r, _)| r.seq > since)
            .map(|(r, _)| r.clone())
            .collect()
    }
}

/// One tool call as far as `filesChanged` cares.
#[derive(Debug, Default)]
struct TrackedCall {
    kind: Option<ToolKind>,
    status: Option<ToolCallStatus>,
    locations: Vec<String>,
    diff_paths: Vec<String>,
}

/// Builds the `filesChanged` snapshots of one agent: the last `git status`
/// of its working tree merged with the paths of its completed edit, delete
/// and move tool calls (kept for the agent's lifetime, so files changed and
/// then committed still show).
#[derive(Debug, Default)]
struct FilesTracker {
    /// Tool calls not finished yet.
    calls: HashMap<String, TrackedCall>,
    /// Paths of completed edit-like tool calls.
    edited: BTreeSet<String>,
    /// Last `git status` result.
    git: BTreeSet<String>,
    /// Last snapshot sent.
    sent: BTreeSet<String>,
}

/// Absolute form of a path reported by the harness.
fn abs_path(cwd: &Path, p: &str) -> String {
    let path = Path::new(p);
    if path.is_absolute() {
        p.to_owned()
    } else {
        cwd.join(path).to_string_lossy().into_owned()
    }
}

impl FilesTracker {
    /// Feeds a transcript update. Returns `true` when an edit-like tool
    /// call has just completed.
    fn observe(&mut self, update: &AgentUpdate, cwd: &Path) -> bool {
        let (id, kind, status, locations, content) = match update {
            AgentUpdate::ToolCall(tc) => (
                &tc.tool_call_id,
                Some(tc.tool_kind),
                Some(tc.status),
                Some(&tc.locations),
                Some(&tc.content),
            ),
            AgentUpdate::ToolCallUpdate(u) => (
                &u.tool_call_id,
                u.tool_kind,
                u.status,
                u.locations.as_ref(),
                u.content.as_ref(),
            ),
            _ => return false,
        };
        if !self.calls.contains_key(id) && self.calls.len() >= MAX_TRACKED_TOOL_CALLS {
            // A harness that never finishes its tool calls: forget them.
            tracing::debug!("too many unfinished tool calls; dropping their file tracking");
            self.calls.clear();
        }
        let call = self.calls.entry(id.clone()).or_default();
        if kind.is_some() {
            call.kind = kind;
        }
        if status.is_some() {
            call.status = status;
        }
        if let Some(locs) = locations {
            call.locations = locs.iter().map(|l| abs_path(cwd, &l.path)).collect();
        }
        if let Some(content) = content {
            call.diff_paths = content
                .iter()
                .filter_map(|c| match c {
                    ToolContent::Diff(d) => Some(abs_path(cwd, &d.path)),
                    ToolContent::Text { .. } => None,
                })
                .collect();
        }
        match call.status {
            Some(ToolCallStatus::Completed) => {
                let edit_like = matches!(
                    call.kind,
                    Some(ToolKind::Edit | ToolKind::Delete | ToolKind::Move)
                );
                if let Some(call) = self.calls.remove(id)
                    && edit_like
                {
                    for p in call.locations.into_iter().chain(call.diff_paths) {
                        if self.edited.len() < MAX_FILES {
                            self.edited.insert(p);
                        }
                    }
                    return true;
                }
                false
            }
            Some(ToolCallStatus::Failed) => {
                self.calls.remove(id);
                false
            }
            _ => false,
        }
    }

    /// The current snapshot, if it differs from the last one sent (which it
    /// then becomes).
    fn take_if_changed(&mut self) -> Option<Vec<String>> {
        let snap: BTreeSet<String> = self
            .git
            .union(&self.edited)
            .take(MAX_FILES)
            .cloned()
            .collect();
        if snap == self.sent {
            return None;
        }
        self.sent.clone_from(&snap);
        Some(snap.into_iter().collect())
    }
}

#[derive(Debug)]
struct AgentState {
    info: AgentInfo,
    transcript: Transcript,
    files: FilesTracker,
    /// The adapter reported `Exited` (or vanished).
    exited: bool,
    /// `agent.stop` / `agent.remove` / shutdown asked it to stop.
    stop_requested: bool,
    /// Removed from the manager: publish nothing more.
    removed: bool,
    /// An `agent.remove` with worktree removal is in progress.
    removing: bool,
}

#[derive(Debug)]
struct Agent {
    id: AgentId,
    /// Canonical working directory.
    cwd: PathBuf,
    /// The working directory is inside a git work tree: `filesChanged`
    /// includes `git status`.
    in_repo: bool,
    cmd: mpsc::Sender<AgentCommand>,
    state: Mutex<AgentState>,
    /// `true` once the agent has exited.
    done: watch::Sender<bool>,
}

/// State shared by the manager and the agent actors.
#[derive(Debug)]
struct Hub {
    events: broadcast::Sender<Event>,
    inbox: Arc<Inbox>,
    /// The flight recorder, once wired ([`AgentManager::set_recorder`]).
    recorder: std::sync::OnceLock<Arc<RecorderSvc>>,
}

impl Hub {
    /// Tells the recorder (never blocks).
    fn observe(&self, agent: &AgentId, o: forge_recorder::Observation) {
        if let Some(r) = self.recorder.get() {
            r.observe(agent, o);
        }
    }

    fn publish(&self, st: &AgentState, event: Event) {
        if !st.removed {
            // No subscribers is fine.
            let _ = self.events.send(event);
        }
    }

    /// Sets status/activity and publishes the change, if any.
    fn set_status(&self, st: &mut AgentState, status: AgentStatus, activity: Option<String>) {
        if st.info.status == status && st.info.activity == activity {
            return;
        }
        let changed = st.info.status != status;
        st.info.status = status;
        st.info.activity.clone_from(&activity);
        if changed && !st.removed {
            self.observe(&st.info.id, forge_recorder::Observation::Status(status));
        }
        let ev = Event::AgentStatusChanged {
            id: st.info.id.clone(),
            status,
            activity,
            last_error: st.info.last_error.clone(),
        };
        self.publish(st, ev);
    }

    /// Applies a daemon-side transition; refused ones are logged and ignored.
    fn transition(&self, st: &mut AgentState, t: Transition) {
        match next(st.info.status, t) {
            Ok(s) => {
                let activity = if s == st.info.status {
                    st.info.activity.clone()
                } else {
                    None
                };
                self.set_status(st, s, activity);
            }
            Err(e) => tracing::debug!(agent = %st.info.id, error = %e, "transition ignored"),
        }
    }

    /// Records a `filesChanged` snapshot if the set changed.
    fn emit_files(&self, st: &mut AgentState) {
        if let Some(paths) = st.files.take_if_changed() {
            self.record(st, AgentUpdate::FilesChanged { paths });
        }
    }

    fn record(&self, st: &mut AgentState, update: AgentUpdate) {
        let rec = st.transcript.push(update);
        if !st.removed {
            self.observe(
                &st.info.id,
                forge_recorder::Observation::Update(rec.clone()),
            );
        }
        let ev = Event::AgentUpdate {
            id: st.info.id.clone(),
            seq: rec.seq,
            at: rec.at,
            update: rec.update,
            truncated: rec.truncated,
        };
        self.publish(st, ev);
    }

    /// Starts a turn: checks the state, hands the prompt to the adapter
    /// without waiting ([`try_command`]) and marks the agent working, all
    /// under the agent's lock. The adapter echoes the prompt into the
    /// transcript (`userMessage`).
    fn begin_prompt(
        &self,
        st: &mut AgentState,
        cmd: &mpsc::Sender<AgentCommand>,
        text: String,
    ) -> Result<(), RpcError> {
        if st.exited || st.stop_requested {
            return Err(not_running());
        }
        let to = next(st.info.status, Transition::PromptSent).map_err(|_| {
            invalid_state(format!(
                "cannot prompt an agent that is {}",
                status_name(st.info.status)
            ))
        })?;
        try_command(cmd, AgentCommand::Prompt(text.clone()))?;
        self.observe(
            &st.info.id,
            forge_recorder::Observation::PromptSent { text },
        );
        self.set_status(st, to, None);
        Ok(())
    }
}

/// Hands a command to the adapter without waiting: the daemon never blocks
/// on an adapter's command queue (an adapter may itself be waiting for the
/// daemon to drain its events). A full queue is reported as
/// `InvalidAgentState`; the client may retry.
fn try_command(cmd: &mpsc::Sender<AgentCommand>, c: AgentCommand) -> Result<(), RpcError> {
    match cmd.try_send(c) {
        Ok(()) => Ok(()),
        Err(mpsc::error::TrySendError::Full(_)) => Err(invalid_state(
            "the agent is not taking commands right now; retry",
        )),
        Err(mpsc::error::TrySendError::Closed(_)) => Err(not_running()),
    }
}

/// Hands a command to the adapter from code that must not wait (the agent
/// actor): when the queue is full, a separate task delivers it.
fn send_detached(agent: &Agent, c: AgentCommand) {
    match agent.cmd.try_send(c) {
        Ok(()) => {}
        Err(mpsc::error::TrySendError::Full(c)) => {
            let cmd = agent.cmd.clone();
            let id = agent.id.clone();
            tokio::spawn(async move {
                if cmd.send(c).await.is_err() {
                    tracing::debug!(agent = %id, "command dropped: adapter gone");
                }
            });
        }
        Err(mpsc::error::TrySendError::Closed(_)) => {
            tracing::debug!(agent = %agent.id, "command dropped: adapter gone");
        }
    }
}

fn status_name(s: AgentStatus) -> &'static str {
    match s {
        AgentStatus::Starting => "starting",
        AgentStatus::Working => "working",
        AgentStatus::WaitingInput => "waiting for input",
        AgentStatus::WaitingApproval => "waiting for approval",
        AgentStatus::Idle => "idle",
        AgentStatus::Error => "in error",
        AgentStatus::Done => "done",
    }
}

fn check_prompt(text: &str) -> Result<(), RpcError> {
    if text.len() > MAX_PROMPT_BYTES as usize {
        return Err(err(
            ErrorCode::LimitExceeded,
            format!("prompt is larger than {MAX_PROMPT_BYTES} bytes"),
        ));
    }
    Ok(())
}

/// Turns a permission request into an inbox item.
fn inbox_item(agent: &AgentId, p: &PermissionPayload) -> InboxItem {
    let tc = &p.tool_call;
    let title = tc
        .title
        .clone()
        .or_else(|| tc.command.clone())
        .unwrap_or_else(|| "Permission requested".to_owned());
    let diff = tc.content.iter().find_map(|c| match c {
        ToolContent::Diff(d) => Some(d.clone()),
        ToolContent::Text { .. } => None,
    });
    InboxItem {
        id: InboxItemId(uuid::Uuid::now_v7().to_string()),
        agent_id: agent.clone(),
        kind: InboxKind::Permission,
        blocked_since: now_ms(),
        title,
        tool_call_id: Some(tc.tool_call_id.clone()),
        tool_kind: tc.tool_kind,
        command: tc.command.clone(),
        paths: (!tc.locations.is_empty()).then(|| tc.locations.clone()),
        diff,
        options: p.options.clone(),
        excerpt: None,
        truncated: None,
    }
}

fn exit_error(info: &ExitInfo) -> Option<String> {
    let clean = info.code == Some(0) && info.error.is_none();
    if clean {
        return None;
    }
    let mut msg = match (&info.error, info.code, info.signal) {
        (Some(e), _, _) => e.clone(),
        (None, Some(c), _) => format!("exited with code {c}"),
        (None, None, Some(s)) => format!("killed by signal {s}"),
        (None, None, None) => "exited".to_owned(),
    };
    let tail = info.stderr_tail.trim();
    if !tail.is_empty() {
        let start = tail
            .char_indices()
            .rev()
            .nth(ERROR_TAIL_CHARS)
            .map_or(0, |(i, _)| i);
        msg.push('\n');
        msg.push_str(&tail[start..]);
    }
    Some(msg)
}

/// One agent's actor: consumes adapter events until the agent exits.
async fn run_actor(
    hub: Arc<Hub>,
    agent: Arc<Agent>,
    mut rx: mpsc::Receiver<AgentEvent>,
    scan: mpsc::Sender<()>,
) {
    loop {
        let Some(ev) = rx.recv().await else {
            // The adapter dropped its sender without reporting an exit.
            on_exit(
                &hub,
                &agent,
                ExitInfo {
                    error: Some("agent adapter ended unexpectedly".to_owned()),
                    ..ExitInfo::default()
                },
            );
            break;
        };
        if let AgentEvent::Exited(info) = ev {
            on_exit(&hub, &agent, info);
            break;
        }
        let mut send: Vec<AgentCommand> = Vec::new();
        let mut want_scan = false;
        {
            let mut st = lock(&agent.state);
            if st.exited {
                continue;
            }
            match ev {
                AgentEvent::Status(status, activity) => {
                    // The inbox decides about approvals: while items are
                    // pending the agent stays "waiting for approval", and a
                    // request a rule already answered (the adapter reports
                    // WaitingApproval after PermissionRequested) never
                    // shows as waiting.
                    let pending = hub.inbox.pending_for(&agent.id);
                    let was = st.info.status;
                    let status = match status {
                        AgentStatus::Working if pending > 0 => AgentStatus::WaitingApproval,
                        AgentStatus::WaitingApproval if pending == 0 => st.info.status,
                        s => s,
                    };
                    if status == AgentStatus::Done || st.info.status == AgentStatus::Done {
                        // Done only follows an exit.
                    } else {
                        hub.set_status(&mut st, status, activity);
                    }
                    // A turn ended (or a terminal agent went quiet).
                    want_scan |= st.info.status == AgentStatus::Idle && was != AgentStatus::Idle;
                }
                AgentEvent::Update(update) => {
                    let edited = st.files.observe(&update, &agent.cwd);
                    hub.record(&mut st, update);
                    if edited {
                        // Show the edit right away; git catches up.
                        hub.emit_files(&mut st);
                        want_scan = true;
                    }
                }
                AgentEvent::PermissionRequested(p) => {
                    let item = inbox_item(&agent.id, &p);
                    match hub.inbox.request(item, p.req.0, p.input_digest.as_deref()) {
                        Some(answer) => send.push(AgentCommand::RespondPermission {
                            req: PermReqId(answer.req),
                            option_id: answer.option_id,
                        }),
                        None => hub.transition(&mut st, Transition::PermissionRequested),
                    }
                }
                AgentEvent::AttentionRequested { title, excerpt } => {
                    // Replaces the agent's earlier prompt, if any. The
                    // adapter's WaitingApproval status follows.
                    hub.inbox.clear_attention(&agent.id);
                    hub.inbox.attention(InboxItem {
                        id: InboxItemId(uuid::Uuid::now_v7().to_string()),
                        agent_id: agent.id.clone(),
                        kind: InboxKind::Attention,
                        blocked_since: now_ms(),
                        title,
                        tool_call_id: None,
                        tool_kind: None,
                        command: None,
                        paths: None,
                        diff: None,
                        options: Vec::new(),
                        excerpt: (!excerpt.trim().is_empty()).then_some(excerpt),
                        truncated: None,
                    });
                }
                AgentEvent::AttentionCleared => {
                    hub.inbox.clear_attention(&agent.id);
                }
                AgentEvent::PermissionCancelled(req) => {
                    if hub.inbox.cancel_req(&agent.id, req.0)
                        && hub.inbox.pending_for(&agent.id) == 0
                        && st.info.status == AgentStatus::WaitingApproval
                    {
                        hub.transition(&mut st, Transition::PermissionResolved);
                    }
                }
                AgentEvent::Exited(_) => {}
            }
        }
        if want_scan {
            // Full: a scan is already queued, which will see this state too.
            let _ = scan.try_send(());
        }
        // Never awaited: the adapter may be blocked sending us events.
        for c in send {
            send_detached(&agent, c);
        }
    }
    // One last look at the tree; dropping `scan` then ends the scanner.
    let _ = scan.try_send(());
    tracing::info!(agent = %agent.id, "agent actor finished");
}

/// Refreshes the git part of `filesChanged` whenever the actor asks
/// (requests coalesce). Ends when the actor drops its sender.
async fn run_scanner(hub: Arc<Hub>, agent: Arc<Agent>, mut rx: mpsc::Receiver<()>) {
    while rx.recv().await.is_some() {
        if !agent.in_repo {
            continue;
        }
        match forge_git::status_porcelain(&agent.cwd).await {
            Ok(paths) => {
                let git: BTreeSet<String> = paths
                    .into_iter()
                    .take(MAX_FILES)
                    .map(|p| p.to_string_lossy().into_owned())
                    .collect();
                let mut st = lock(&agent.state);
                st.files.git = git;
                hub.emit_files(&mut st);
            }
            Err(e) => tracing::debug!(agent = %agent.id, error = %e, "git status failed"),
        }
    }
}

fn on_exit(hub: &Hub, agent: &Agent, info: ExitInfo) {
    let mut st = lock(&agent.state);
    if st.exited {
        return;
    }
    st.exited = true;
    hub.inbox.cancel_agent(&agent.id);
    let stopped = st.stop_requested || info.stopped;
    let t = if stopped {
        Transition::Stopped
    } else {
        Transition::Exited {
            clean: info.code == Some(0) && info.error.is_none(),
        }
    };
    if !stopped && let Some(e) = exit_error(&info) {
        st.info.last_error = Some(e);
    }
    let to = next(st.info.status, t).unwrap_or(AgentStatus::Done);
    // Always published (unlike `set_status`, which skips no-op changes):
    // the event carries the new `lastError` even when the status itself
    // did not change.
    st.info.status = to;
    st.info.activity = None;
    let ev = Event::AgentStatusChanged {
        id: agent.id.clone(),
        status: to,
        activity: None,
        last_error: st.info.last_error.clone(),
    };
    hub.publish(&st, ev);
    tracing::info!(agent = %agent.id, status = ?to, code = ?info.code, signal = ?info.signal,
        "agent exited");
    drop(st);
    if let Some(r) = hub.recorder.get() {
        r.observe(&agent.id, forge_recorder::Observation::Status(to));
        r.agent_exited(&agent.id);
    }
    agent.done.send_replace(true);
}

/// Owner of all agents.
pub(crate) struct AgentManager {
    hub: Arc<Hub>,
    agents: Mutex<BTreeMap<AgentId, Arc<Agent>>>,
    harnesses: Arc<dyn HarnessSource>,
    pty_host: Arc<dyn PtyHost>,
    opts: AgentOptions,
    /// Serialises `agent.create` so the limit check and the insert agree.
    create_lock: tokio::sync::Mutex<()>,
}

/// Wiring of the agent manager beyond harnesses and PTYs.
#[derive(Debug, Default)]
pub(crate) struct AgentOptions {
    /// Where agent worktrees are created (`<data>/worktrees`); `None`
    /// refuses worktree locations.
    pub(crate) worktrees_dir: Option<PathBuf>,
    /// Sessions, to close an agent's terminal when the agent is removed.
    pub(crate) sessions: Option<Arc<SessionManager>>,
}

/// Daemon-side extras of [`AgentManager::create_with`].
#[derive(Debug, Default)]
pub(crate) struct CreateExtra {
    /// A prepared fork: the agent's run starts from its baseline.
    pub(crate) fork: Option<forge_recorder::PreparedFork>,
    /// Context for the agent's first turn (replaces `prompt`).
    pub(crate) primer: Option<String>,
    /// Patterns left out of the agent's run snapshots.
    pub(crate) extra_excludes: Vec<String>,
}

/// A created agent.
#[derive(Debug)]
pub(crate) struct Created {
    pub(crate) info: AgentInfo,
    /// The primer file written for it, if its harness needed one.
    pub(crate) primer_path: Option<PathBuf>,
}

/// A worktree made for a new agent, undone if the launch fails.
#[derive(Debug)]
struct NewWorktree {
    info: WorktreeInfo,
    /// Working directory inside it (the requested repo subdirectory).
    cwd: PathBuf,
    /// Branch created for it (deleted again on rollback).
    created_branch: Option<String>,
}

/// Deletes an agent's worktree (its branch stays). git itself refuses a
/// dirty tree without `force`, which covers changes made after the check.
async fn remove_worktree_dir(wt: &WorktreeInfo, force: bool) -> Result<(), RpcError> {
    let path = Path::new(&wt.path);
    match forge_git::worktree_remove(path, force).await {
        Ok(()) => {
            tracing::info!(worktree = %wt.path, "worktree removed");
            Ok(())
        }
        Err(forge_git::GitError::NotARepo(_)) if tokio::fs::metadata(path).await.is_err() => {
            // The directory is gone already; drop git's record of it.
            forge_git::worktree_prune(Path::new(&wt.repo))
                .await
                .map_err(|e| git_err("cannot prune worktrees", &e))
        }
        Err(e) => Err(git_err("cannot remove the worktree", &e)),
    }
}

/// Undoes a worktree made for an agent that failed to start.
async fn rollback_worktree(wt: &NewWorktree) {
    let path = Path::new(&wt.info.path);
    if let Err(e) = forge_git::worktree_remove(path, true).await {
        tracing::warn!(worktree = %path.display(), error = %e, "rollback: cannot remove worktree");
        let _ = forge_git::worktree_prune(Path::new(&wt.info.repo)).await;
    }
    if let Some(b) = &wt.created_branch
        && let Err(e) = forge_git::branch_delete(Path::new(&wt.info.repo), b).await
    {
        tracing::warn!(branch = %b, error = %e, "rollback: cannot delete branch");
    }
}

impl std::fmt::Debug for AgentManager {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AgentManager")
            .field("agents", &lock(&self.agents).len())
            .field("harnesses", &self.harnesses)
            .finish_non_exhaustive()
    }
}

impl AgentManager {
    pub(crate) fn new(
        events: broadcast::Sender<Event>,
        inbox: Arc<Inbox>,
        harnesses: Arc<dyn HarnessSource>,
        pty_host: Arc<dyn PtyHost>,
        opts: AgentOptions,
    ) -> Arc<Self> {
        Arc::new(Self {
            hub: Arc::new(Hub {
                events,
                inbox,
                recorder: std::sync::OnceLock::new(),
            }),
            agents: Mutex::new(BTreeMap::new()),
            harnesses,
            pty_host,
            opts,
            create_lock: tokio::sync::Mutex::new(()),
        })
    }

    pub(crate) fn inbox(&self) -> &Inbox {
        &self.hub.inbox
    }

    /// Wires the flight recorder (once).
    pub(crate) fn set_recorder(&self, r: Arc<RecorderSvc>) {
        let _ = self.hub.recorder.set(r);
    }

    fn get_agent(&self, id: &AgentId) -> Result<Arc<Agent>, RpcError> {
        lock(&self.agents)
            .get(id)
            .cloned()
            .ok_or_else(|| not_found(id))
    }

    /// `agent.harnesses`.
    pub(crate) async fn harnesses(&self, refresh: bool) -> Vec<HarnessInfo> {
        self.harnesses.list(refresh).await
    }

    /// `agent.create`.
    pub(crate) async fn create(&self, p: AgentCreateParams) -> Result<AgentInfo, RpcError> {
        self.create_with(p, CreateExtra::default())
            .await
            .map(|c| c.info)
    }

    /// `agent.create` with daemon-side extras (a fork's prepared run and
    /// primer).
    pub(crate) async fn create_with(
        &self,
        p: AgentCreateParams,
        mut extra: CreateExtra,
    ) -> Result<Created, RpcError> {
        if let Some(text) = &p.prompt {
            check_prompt(text)?;
        }
        if let Some(name) = &p.name
            && (name.len() > MAX_NAME_BYTES || name.trim().is_empty())
        {
            return Err(err(
                ErrorCode::InvalidParams,
                format!("name must be 1..={MAX_NAME_BYTES} bytes"),
            ));
        }
        let _guard = self.create_lock.lock().await;
        if lock(&self.agents).len() >= MAX_AGENTS as usize {
            return Err(err(
                ErrorCode::LimitExceeded,
                format!("at most {MAX_AGENTS} agents; remove one first"),
            ));
        }
        let opts = ResolveOptions {
            allow_npx: p.allow_npx.unwrap_or(false),
            custom_command: p
                .command
                .as_ref()
                .map(|c| c.iter().map(OsString::from).collect()),
        };
        // Resolve first: no worktree for a harness that cannot start.
        let ResolvedHarness { mut plan, adapter } = self
            .harnesses
            .resolve(&p.harness_id, &opts)
            .await
            .map_err(|e| unavailable(&e))?;
        if plan.kind == HarnessKind::Demo {
            plan.args.extend(fake_agent_args());
        }
        // A primer goes in as the first prompt, or in a file for harnesses
        // that cannot take one (never typed into a terminal).
        let mut prompt = p.prompt.clone();
        let mut primer_file = None;
        if let Some(primer) = extra.primer.take() {
            match adapter.primer_delivery(&primer) {
                PrimerDelivery::InitialPrompt => {
                    check_prompt(&primer)?;
                    prompt = Some(primer);
                }
                PrimerDelivery::File(_) => {
                    prompt = None;
                    primer_file = Some(primer);
                }
            }
        }

        let uuid = uuid::Uuid::now_v7().to_string();
        let id = AgentId(uuid.clone());
        let name = p.name.clone().unwrap_or_else(|| {
            let short = &uuid[uuid.len().saturating_sub(4)..];
            format!("{} {short}", p.harness_id)
        });
        let (cwd, worktree) = match &p.location {
            AgentLocation::Dir { path } => (check_dir(path).await?, None),
            AgentLocation::Worktree { repo, branch } => {
                let slug_src = p.name.as_deref().unwrap_or(&p.harness_id);
                let wt = self
                    .create_worktree(repo, branch.as_deref(), &uuid, slug_src)
                    .await?;
                (wt.cwd.clone(), Some(wt))
            }
        };
        let in_repo = worktree.is_some() || forge_git::is_repo(&cwd).await;
        // Grouping (D-054): its own worktree, else the work tree it runs in.
        let workspace = match &worktree {
            Some(wt) => Some(wt.info.path.clone()),
            None if in_repo => forge_git::repo_root(&cwd)
                .await
                .ok()
                .map(|p| p.to_string_lossy().into_owned()),
            None => None,
        };
        let primer_path = match primer_file {
            Some(text) => {
                let dir = cwd.clone();
                let written = tokio::task::spawn_blocking(move || {
                    forge_agents::primer::write_primer_file(&dir, &text)
                })
                .await
                .map_err(|e| err(ErrorCode::InternalError, e.to_string()))
                .and_then(|r| {
                    r.map_err(|e| err(ErrorCode::SpawnFailed, format!("fork primer: {e}")))
                });
                match written {
                    Ok(path) => Some(path),
                    Err(e) => {
                        if let Some(wt) = &worktree {
                            rollback_worktree(wt).await;
                        }
                        return Err(e);
                    }
                }
            }
            None => None,
        };
        // The flight recorder starts the run before the agent can change
        // anything (its baseline snapshot).
        let run = match self.hub.recorder.get() {
            Some(r) => {
                let run = r
                    .start_agent(AgentRun {
                        agent_id: id.clone(),
                        agent_name: name.clone(),
                        harness_id: p.harness_id.clone(),
                        harness_kind: plan.kind,
                        dir: cwd.clone(),
                        worktree: worktree.as_ref().map(|w| w.info.clone()),
                        fork: extra.fork.take(),
                        extra_excludes: std::mem::take(&mut extra.extra_excludes),
                    })
                    .await;
                if run.is_some()
                    && let Some(text) = &prompt
                {
                    r.observe(
                        &id,
                        forge_recorder::Observation::PromptSent { text: text.clone() },
                    );
                }
                run.map(|i| i.id)
            }
            None => None,
        };
        // The agent's own terminal (spawned during `launch`) gets the tag too.
        if let Some(s) = &self.opts.sessions {
            s.set_owner_workspace(&id, workspace.clone());
        }

        let (ev_tx, ev_rx) = mpsc::channel(EVENT_QUEUE);
        // The adapter sends the first prompt itself, when and how it is safe
        // for the harness (a command-line argument, or typed only once the
        // harness is known to wait at its input prompt, never into a
        // dialog).
        let spec = plan.launch_spec(id.clone(), cwd.clone(), prompt);
        let launched = adapter.launch(spec, self.pty_host.clone(), ev_tx);
        if let Some(s) = &self.opts.sessions {
            s.set_owner_workspace(&id, None);
        }
        let handle = match launched {
            Ok(h) => h,
            Err(e) => {
                if let Some(r) = self.hub.recorder.get() {
                    r.agent_exited(&id);
                }
                if let Some(wt) = &worktree {
                    rollback_worktree(wt).await;
                }
                return Err(err(
                    ErrorCode::SpawnFailed,
                    format!("{}: {e}", plan.program.display()),
                ));
            }
        };
        let info = AgentInfo {
            id: id.clone(),
            name,
            harness_id: p.harness_id.clone(),
            status: AgentStatus::Starting,
            activity: None,
            cwd: cwd.to_string_lossy().into_owned(),
            worktree: worktree.map(|w| w.info),
            session_id: handle.session_id.clone(),
            capabilities: adapter.capabilities(),
            created_at: now_ms(),
            last_error: None,
            workspace,
            run_id: run,
        };
        let (done, _) = watch::channel(false);
        let agent = Arc::new(Agent {
            id: id.clone(),
            cwd,
            in_repo,
            cmd: handle.cmd,
            state: Mutex::new(AgentState {
                info: info.clone(),
                transcript: Transcript::default(),
                files: FilesTracker::default(),
                exited: false,
                stop_requested: false,
                removed: false,
                removing: false,
            }),
            done,
        });
        {
            let st = lock(&agent.state);
            lock(&self.agents).insert(id.clone(), agent.clone());
            self.hub
                .publish(&st, Event::AgentCreated { info: info.clone() });
        }
        tracing::info!(agent = %id, harness = %p.harness_id, cwd = %info.cwd,
            worktree = ?info.worktree.as_ref().map(|w| &w.branch), "agent created");
        let (scan_tx, scan_rx) = mpsc::channel(1);
        tokio::spawn(run_scanner(self.hub.clone(), agent.clone(), scan_rx));
        tokio::spawn(run_actor(self.hub.clone(), agent, ev_rx, scan_tx));
        Ok(Created { info, primer_path })
    }

    /// Creates the worktree for a new agent (D-041).
    async fn create_worktree(
        &self,
        repo: &str,
        branch: Option<&str>,
        uuid: &str,
        slug_src: &str,
    ) -> Result<NewWorktree, RpcError> {
        let Some(base) = &self.opts.worktrees_dir else {
            return Err(err(
                ErrorCode::GitError,
                "worktree locations are not available in this daemon",
            ));
        };
        let requested = check_dir(repo).await?;
        let top = forge_git::repo_root(&requested)
            .await
            .map_err(|e| git_err(&format!("{repo} is not usable"), &e))?;
        let main = forge_git::main_worktree(&top)
            .await
            .map_err(|e| git_err("cannot find the main worktree", &e))?;
        let short = short_id(uuid);
        let branch_name = match branch {
            Some(b) => {
                forge_git::check_branch_name(&main, b)
                    .await
                    .map_err(|e| err(ErrorCode::InvalidParams, e.to_string()))?;
                b.to_owned()
            }
            None => format!("forge/{}-{short}", slug(slug_src)),
        };
        let exists = forge_git::branch_exists(&main, &branch_name)
            .await
            .map_err(|e| git_err("cannot check the branch", &e))?;
        if exists {
            if branch.is_none() {
                return Err(err(
                    ErrorCode::GitError,
                    format!("branch {branch_name} already exists"),
                ));
            }
            let list = forge_git::worktree_list(&main)
                .await
                .map_err(|e| git_err("cannot list worktrees", &e))?;
            if let Some(w) = list
                .iter()
                .find(|w| w.branch.as_deref() == Some(&branch_name))
            {
                return Err(err(
                    ErrorCode::GitError,
                    format!(
                        "branch {branch_name} is already checked out at {}",
                        w.path.display()
                    ),
                ));
            }
        }
        let dir = base.join(path_hash(&main));
        tokio::fs::create_dir_all(&dir)
            .await
            .map_err(|e| err(ErrorCode::GitError, format!("{}: {e}", dir.display())))?;
        let path = dir.join(&short);
        if tokio::fs::symlink_metadata(&path).await.is_ok() {
            return Err(err(
                ErrorCode::GitError,
                format!("{} already exists", path.display()),
            ));
        }
        let added = if exists {
            forge_git::worktree_add_existing(&main, &path, &branch_name).await
        } else {
            forge_git::worktree_add(&main, &path, &branch_name).await
        };
        added.map_err(|e| git_err("cannot create the worktree", &e))?;
        let created_branch = (!exists).then(|| branch_name.clone());
        let path = match tokio::fs::canonicalize(&path).await {
            Ok(p) => p,
            Err(e) => {
                let wt = NewWorktree {
                    info: WorktreeInfo {
                        path: path.to_string_lossy().into_owned(),
                        branch: branch_name,
                        repo: main.to_string_lossy().into_owned(),
                    },
                    cwd: path.clone(),
                    created_branch,
                };
                rollback_worktree(&wt).await;
                return Err(err(ErrorCode::GitError, format!("{}: {e}", path.display())));
            }
        };
        // Same subdirectory as asked for, when the worktree has it.
        let cwd = requested
            .strip_prefix(&top)
            .ok()
            .filter(|rel| !rel.as_os_str().is_empty())
            .map(|rel| path.join(rel))
            .filter(|p| p.is_dir())
            .unwrap_or_else(|| path.clone());
        tracing::info!(worktree = %path.display(), branch = %branch_name, repo = %main.display(),
            "worktree created");
        Ok(NewWorktree {
            info: WorktreeInfo {
                path: path.to_string_lossy().into_owned(),
                branch: branch_name,
                repo: main.to_string_lossy().into_owned(),
            },
            cwd,
            created_branch,
        })
    }

    /// `agent.list`, oldest first.
    pub(crate) fn list(&self) -> Vec<AgentInfo> {
        let agents: Vec<Arc<Agent>> = lock(&self.agents).values().cloned().collect();
        agents.iter().map(|a| lock(&a.state).info.clone()).collect()
    }

    /// Current description of one agent, if it exists.
    pub(crate) fn info(&self, id: &AgentId) -> Option<AgentInfo> {
        let agent = lock(&self.agents).get(id).cloned()?;
        let info = lock(&agent.state).info.clone();
        Some(info)
    }

    /// `agent.get`: one page of the transcript (see [`Transcript::page`]).
    pub(crate) fn get(
        &self,
        id: &AgentId,
        since: Option<u32>,
        limit: Option<u32>,
    ) -> Result<AgentGetResult, RpcError> {
        let agent = self.get_agent(id)?;
        let st = lock(&agent.state);
        let since = since.unwrap_or(0);
        let (updates, more) = st
            .transcript
            .page(since, limit.unwrap_or(AGENT_GET_MAX_LIMIT));
        let next_seq = updates.last().map_or(since, |r| r.seq);
        Ok(AgentGetResult {
            info: st.info.clone(),
            updates,
            more,
            next_seq,
        })
    }

    /// `agent.prompt`.
    pub(crate) fn prompt(&self, id: &AgentId, text: String) -> Result<(), RpcError> {
        check_prompt(&text)?;
        let agent = self.get_agent(id)?;
        let mut st = lock(&agent.state);
        self.hub.begin_prompt(&mut st, &agent.cmd, text)
    }

    /// `agent.cancel`: pending inbox items resolve as cancelled.
    pub(crate) fn cancel(&self, id: &AgentId) -> Result<(), RpcError> {
        let agent = self.get_agent(id)?;
        {
            let mut st = lock(&agent.state);
            if st.exited || st.stop_requested {
                return Err(not_running());
            }
            if !matches!(
                st.info.status,
                AgentStatus::Working | AgentStatus::WaitingApproval | AgentStatus::WaitingInput
            ) {
                return Err(invalid_state(format!(
                    "no turn to cancel: the agent is {}",
                    status_name(st.info.status)
                )));
            }
            try_command(&agent.cmd, AgentCommand::Cancel)?;
            if self.hub.inbox.cancel_agent(id) > 0 && st.info.status == AgentStatus::WaitingApproval
            {
                self.hub.transition(&mut st, Transition::PermissionResolved);
            }
        }
        Ok(())
    }

    /// `agent.stop`: no-op for an agent that already exited.
    pub(crate) async fn stop(&self, id: &AgentId, force: bool) -> Result<(), RpcError> {
        let agent = self.get_agent(id)?;
        Self::request_stop(&self.hub, &agent, force).await;
        Ok(())
    }

    /// Marks the agent stopping and hands `Stop` to the adapter (from a
    /// separate task when its queue is full).
    async fn request_stop(hub: &Hub, agent: &Agent, force: bool) {
        {
            let mut st = lock(&agent.state);
            if st.exited {
                return;
            }
            st.stop_requested = true;
            hub.inbox.cancel_agent(&agent.id);
        }
        send_detached(agent, AgentCommand::Stop { force });
    }

    /// Stops the agent and waits for it to exit, forcing it after
    /// [`SHUTDOWN_GRACE`].
    async fn stop_and_wait(hub: &Hub, agent: &Arc<Agent>) -> bool {
        Self::request_stop(hub, agent, false).await;
        let agents = [agent.clone()];
        if Self::wait_all(&agents, SHUTDOWN_GRACE).await {
            return true;
        }
        send_detached(agent, AgentCommand::Stop { force: true });
        Self::wait_all(&agents, SHUTDOWN_FORCE_GRACE).await
    }

    /// `agent.remove`: stops it if needed, forgets it and closes its
    /// terminal session.
    ///
    /// With `remove_worktree` the worktree goes first: a worktree with
    /// uncommitted changes is refused up front (unless `force`), leaving the
    /// agent untouched; otherwise the agent is stopped, the worktree removed
    /// and only then the agent forgotten (`agentRemoved`). When git fails the
    /// agent (now stopped) and its worktree stay and the error is returned,
    /// so the call can be retried.
    pub(crate) async fn remove(
        &self,
        id: &AgentId,
        remove_worktree: bool,
        force: bool,
    ) -> Result<(), RpcError> {
        let agent = self.get_agent(id)?;
        let worktree = {
            let st = lock(&agent.state);
            if st.removing {
                return Err(invalid_state("the agent is already being removed"));
            }
            st.info.worktree.clone()
        };
        if let Some(wt) = worktree.filter(|_| remove_worktree) {
            if !force {
                check_clean(Path::new(&wt.path)).await?;
            }
            {
                let mut st = lock(&agent.state);
                if st.removing {
                    return Err(invalid_state("the agent is already being removed"));
                }
                st.removing = true;
            }
            let result = self.remove_agent_worktree(&agent, &wt, force).await;
            lock(&agent.state).removing = false;
            result?;
        }
        self.forget(&agent).await
    }

    /// Stops the agent, then deletes its worktree (never under a running
    /// process).
    async fn remove_agent_worktree(
        &self,
        agent: &Arc<Agent>,
        wt: &WorktreeInfo,
        force: bool,
    ) -> Result<(), RpcError> {
        if !Self::stop_and_wait(&self.hub, agent).await {
            return Err(invalid_state(
                "the agent did not exit; its worktree was not removed",
            ));
        }
        remove_worktree_dir(wt, force).await
    }

    /// Forgets an agent: `agentRemoved`, its inbox items and rules go, it is
    /// stopped if still running and its terminal session hung up.
    async fn forget(&self, agent: &Arc<Agent>) -> Result<(), RpcError> {
        let id = &agent.id;
        let Some(agent) = lock(&self.agents).remove(id) else {
            return Err(not_found(id));
        };
        let session = {
            let mut st = lock(&agent.state);
            self.hub
                .publish(&st, Event::AgentRemoved { id: id.clone() });
            st.removed = true;
            st.info.session_id.clone()
        };
        self.hub.inbox.forget_agent(id);
        Self::request_stop(&self.hub, &agent, false).await;
        if let (Some(sessions), Some(sid)) = (&self.opts.sessions, &session) {
            // Hang up; the session goes once its process exits. Already
            // gone is fine.
            let _ = sessions.close(sid, false);
        }
        tracing::info!(agent = %id, "agent removed");
        Ok(())
    }

    /// `inbox.respond`: answers the harness and updates the agent status.
    /// Answers are handed over without waiting ([`send_detached`]).
    pub(crate) fn respond(
        &self,
        item: &InboxItemId,
        decision: InboxDecision,
    ) -> Result<(), RpcError> {
        let answers = self.hub.inbox.respond(item, decision)?;
        let mut first_err = None;
        for (i, a) in answers.into_iter().enumerate() {
            let Ok(agent) = self.get_agent(&a.agent_id) else {
                continue;
            };
            if agent.cmd.is_closed() && i == 0 {
                first_err = Some(not_running());
            }
            send_detached(
                &agent,
                AgentCommand::RespondPermission {
                    req: PermReqId(a.req),
                    option_id: a.option_id,
                },
            );
            let mut st = lock(&agent.state);
            if !st.exited
                && st.info.status == AgentStatus::WaitingApproval
                && self.hub.inbox.pending_for(&agent.id) == 0
            {
                self.hub.transition(&mut st, Transition::PermissionResolved);
            }
        }
        first_err.map_or(Ok(()), Err)
    }

    /// Daemon shutdown: stop every agent, force the stragglers.
    pub(crate) async fn shutdown(&self) {
        let agents: Vec<Arc<Agent>> = lock(&self.agents).values().cloned().collect();
        if agents.is_empty() {
            return;
        }
        tracing::info!(count = agents.len(), "stopping agents");
        for a in &agents {
            Self::request_stop(&self.hub, a, false).await;
        }
        if Self::wait_all(&agents, SHUTDOWN_GRACE).await {
            return;
        }
        for a in &agents {
            if !*a.done.borrow() {
                send_detached(a, AgentCommand::Stop { force: true });
            }
        }
        if !Self::wait_all(&agents, SHUTDOWN_FORCE_GRACE).await {
            tracing::warn!("some agents did not exit before shutdown");
        }
    }

    async fn wait_all(agents: &[Arc<Agent>], within: Duration) -> bool {
        let wait = async {
            for a in agents {
                let mut rx = a.done.subscribe();
                // Err: the sender is gone, so is the agent.
                let _ = rx.wait_for(|d| *d).await;
            }
        };
        tokio::time::timeout(within, wait).await.is_ok()
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use forge_agents::LaunchPlan;
    use forge_agents::adapter::{
        Adapter, AgentError, AgentHandle, LaunchSpec, NoPtyHost, PermissionToolCall, SpawnSpec,
    };
    use forge_protocol::agent::{
        Capabilities, MAX_AGENTS, ToolCall, ToolCallLocation, ToolCallUpdate, ToolKind,
    };
    use forge_protocol::inbox::{InboxOption, InboxOptionKind, InboxOutcome, InboxResolvedBy};

    use super::*;
    use crate::inbox::MemoryRules;

    /// A scripted adapter: on each prompt it asks for one permission and ends
    /// the turn when answered; cancel ends the turn; stop exits.
    #[derive(Debug, Default)]
    struct StubAdapter;

    impl Adapter for StubAdapter {
        fn capabilities(&self) -> Capabilities {
            Capabilities {
                acp: true,
                permissions: true,
                cancel: true,
                ..Capabilities::default()
            }
        }

        fn launch(
            &self,
            spec: LaunchSpec,
            _host: Arc<dyn PtyHost>,
            events: mpsc::Sender<AgentEvent>,
        ) -> Result<AgentHandle, AgentError> {
            let (tx, mut rx) = mpsc::channel(16);
            // Like the real adapters, the first prompt is the adapter's job.
            if let Some(text) = spec.initial_prompt {
                tx.try_send(AgentCommand::Prompt(text)).unwrap();
            }
            tokio::spawn(async move {
                let _ = events
                    .send(AgentEvent::Status(AgentStatus::Idle, None))
                    .await;
                let mut req = 0;
                while let Some(c) = rx.recv().await {
                    match c {
                        AgentCommand::Prompt(text) => {
                            req += 1;
                            let _ = events
                                .send(AgentEvent::Status(AgentStatus::Working, None))
                                .await;
                            let _ = events
                                .send(AgentEvent::Update(AgentUpdate::UserMessage {
                                    text: text.clone(),
                                }))
                                .await;
                            let _ = events
                                .send(AgentEvent::Update(AgentUpdate::AgentMessageChunk {
                                    text: format!("echo {text}"),
                                }))
                                .await;
                            let _ = events
                                .send(AgentEvent::PermissionRequested(PermissionPayload {
                                    req: PermReqId(req),
                                    tool_call: PermissionToolCall {
                                        tool_call_id: format!("t{req}"),
                                        title: Some("Run make".into()),
                                        tool_kind: Some(ToolKind::Execute),
                                        command: Some("make".into()),
                                        locations: vec![],
                                        content: vec![],
                                    },
                                    input_digest: None,
                                    options: vec![
                                        InboxOption {
                                            option_id: "yes".into(),
                                            name: "Yes".into(),
                                            kind: InboxOptionKind::AllowOnce,
                                        },
                                        InboxOption {
                                            option_id: "no".into(),
                                            name: "No".into(),
                                            kind: InboxOptionKind::RejectOnce,
                                        },
                                    ],
                                }))
                                .await;
                        }
                        AgentCommand::RespondPermission { option_id, .. } => {
                            let _ = events
                                .send(AgentEvent::Update(AgentUpdate::AgentMessageChunk {
                                    text: format!("answer {option_id}"),
                                }))
                                .await;
                            let _ = events
                                .send(AgentEvent::Status(AgentStatus::Idle, None))
                                .await;
                        }
                        AgentCommand::Cancel => {
                            let _ = events
                                .send(AgentEvent::Status(AgentStatus::Idle, None))
                                .await;
                        }
                        AgentCommand::Stop { .. } => break,
                    }
                }
                let _ = events
                    .send(AgentEvent::Exited(ExitInfo {
                        stopped: true,
                        ..ExitInfo::default()
                    }))
                    .await;
            });
            Ok(AgentHandle {
                cmd: tx,
                session_id: None,
            })
        }
    }

    /// A terminal agent over the real PTY host: runs a shell loop that
    /// echoes each prompt line back as `said:<line>`; idle on each echo.
    #[derive(Debug, Default)]
    struct StubPtyAdapter;

    impl Adapter for StubPtyAdapter {
        fn capabilities(&self) -> Capabilities {
            Capabilities {
                live_terminal: true,
                cancel: true,
                ..Capabilities::default()
            }
        }

        fn launch(
            &self,
            spec: LaunchSpec,
            host: Arc<dyn PtyHost>,
            events: mpsc::Sender<AgentEvent>,
        ) -> Result<AgentHandle, AgentError> {
            let mut tap = host.spawn(
                SpawnSpec {
                    program: "/bin/sh".into(),
                    args: vec![
                        "-c".into(),
                        "echo pty-ready; while read l; do echo said:$l; done".into(),
                    ],
                    env: vec![],
                    cwd: spec.cwd,
                    size: None,
                },
                spec.agent_id,
            )?;
            let (tx, mut rx) = mpsc::channel(16);
            let session_id = tap.session_id.clone();
            tokio::spawn(async move {
                let mut seen = String::new();
                let mut stopping = false;
                loop {
                    tokio::select! {
                        c = rx.recv(), if !stopping => match c {
                            Some(AgentCommand::Prompt(text)) => {
                                let _ = events.send(AgentEvent::Update(AgentUpdate::UserMessage { text: text.clone() })).await;
                                let _ = tap.control.write(format!("{text}\n").as_bytes());
                            }
                            Some(AgentCommand::Stop { .. }) | None => {
                                stopping = true;
                                let _ = tap.control.close();
                            }
                            Some(_) => {}
                        },
                        out = tap.output.recv() => match out {
                            Ok(chunk) => {
                                seen.push_str(&String::from_utf8_lossy(&chunk));
                                if seen.contains("pty-ready") {
                                    seen = seen.replacen("pty-ready", "", 1);
                                    let _ = events.send(AgentEvent::Status(AgentStatus::Idle, None)).await;
                                }
                                while let Some(i) = seen.find("said:") {
                                    let rest = &seen[i + 5..];
                                    let Some(end) = rest.find(['\r', '\n']) else { break };
                                    let text = rest[..end].to_owned();
                                    seen = rest[end..].to_owned();
                                    let _ = events.send(AgentEvent::Update(AgentUpdate::AgentMessageChunk { text })).await;
                                    let _ = events.send(AgentEvent::Status(AgentStatus::Idle, None)).await;
                                }
                            }
                            Err(broadcast::error::RecvError::Lagged(_)) => {}
                            Err(broadcast::error::RecvError::Closed) => break,
                        },
                    }
                }
                let _ = events
                    .send(AgentEvent::Exited(ExitInfo {
                        stopped: stopping,
                        ..ExitInfo::default()
                    }))
                    .await;
            });
            Ok(AgentHandle {
                cmd: tx,
                session_id: Some(session_id),
            })
        }
    }

    /// Each prompt `name` writes `<cwd>/<name>` through a completed edit
    /// tool call (sent as call + update), then a pending one that never
    /// completes, then ends the turn.
    #[derive(Debug, Default)]
    struct EditAdapter;

    impl Adapter for EditAdapter {
        fn capabilities(&self) -> Capabilities {
            Capabilities::default()
        }

        fn launch(
            &self,
            spec: LaunchSpec,
            _host: Arc<dyn PtyHost>,
            events: mpsc::Sender<AgentEvent>,
        ) -> Result<AgentHandle, AgentError> {
            let (tx, mut rx) = mpsc::channel(16);
            let cwd = spec.cwd;
            tokio::spawn(async move {
                let _ = events
                    .send(AgentEvent::Status(AgentStatus::Idle, None))
                    .await;
                while let Some(c) = rx.recv().await {
                    let AgentCommand::Prompt(name) = c else { break };
                    let path = cwd.join(&name);
                    std::fs::write(&path, "x\n").unwrap();
                    let loc = vec![ToolCallLocation {
                        path: path.display().to_string(),
                        line: None,
                    }];
                    for u in [
                        AgentUpdate::ToolCall(ToolCall {
                            tool_call_id: format!("e-{name}"),
                            title: "Write".into(),
                            tool_kind: ToolKind::Edit,
                            status: forge_protocol::agent::ToolCallStatus::InProgress,
                            locations: loc,
                            content: vec![],
                            command: None,
                        }),
                        AgentUpdate::ToolCallUpdate(ToolCallUpdate {
                            tool_call_id: format!("e-{name}"),
                            title: None,
                            tool_kind: None,
                            status: Some(forge_protocol::agent::ToolCallStatus::Completed),
                            locations: None,
                            content: None,
                            command: None,
                        }),
                        AgentUpdate::ToolCall(ToolCall {
                            tool_call_id: format!("p-{name}"),
                            title: "Pending".into(),
                            tool_kind: ToolKind::Edit,
                            status: forge_protocol::agent::ToolCallStatus::Pending,
                            locations: vec![ToolCallLocation {
                                path: "/never/done".into(),
                                line: None,
                            }],
                            content: vec![],
                            command: None,
                        }),
                    ] {
                        let _ = events.send(AgentEvent::Update(u)).await;
                    }
                    let _ = events
                        .send(AgentEvent::Status(AgentStatus::Idle, None))
                        .await;
                }
                let _ = events
                    .send(AgentEvent::Exited(ExitInfo {
                        stopped: true,
                        ..ExitInfo::default()
                    }))
                    .await;
            });
            Ok(AgentHandle {
                cmd: tx,
                session_id: None,
            })
        }
    }

    #[derive(Debug)]
    struct StubRegistry;

    impl HarnessSource for StubRegistry {
        fn list(&self, _refresh: bool) -> BoxFut<'_, Vec<HarnessInfo>> {
            Box::pin(async { Vec::new() })
        }
        fn resolve<'a>(
            &'a self,
            id: &'a str,
            _opts: &'a ResolveOptions,
        ) -> BoxFut<'a, Result<ResolvedHarness, HarnessUnavailable>> {
            Box::pin(async move {
                let (kind, adapter): (HarnessKind, Arc<dyn Adapter>) = match id {
                    "stub" => (HarnessKind::Acp, Arc::new(StubAdapter)),
                    "pty" => (HarnessKind::Pty, Arc::new(StubPtyAdapter)),
                    "edit" => (HarnessKind::Acp, Arc::new(EditAdapter)),
                    _ => {
                        return Err(HarnessUnavailable {
                            harness_id: id.to_owned(),
                            reason: "not installed".to_owned(),
                            install_hint: Some("install it".to_owned()),
                            alternative: Some("stub".to_owned()),
                        });
                    }
                };
                Ok(ResolvedHarness {
                    plan: LaunchPlan {
                        harness_id: id.to_owned(),
                        kind,
                        program: PathBuf::from("/bin/true"),
                        args: vec![],
                        env: vec![],
                        capabilities: adapter.capabilities(),
                        via_npx: false,
                        process_cwd: None,
                    },
                    adapter,
                })
            })
        }
    }

    fn manager() -> (Arc<AgentManager>, broadcast::Receiver<Event>) {
        let (tx, rx) = broadcast::channel(1024);
        let inbox = Arc::new(Inbox::new(Arc::new(MemoryRules::default()), tx.clone()));
        (
            AgentManager::new(
                tx,
                inbox,
                Arc::new(StubRegistry),
                Arc::new(NoPtyHost),
                AgentOptions::default(),
            ),
            rx,
        )
    }

    /// A manager over real sessions and the real PTY host.
    fn pty_manager() -> (
        Arc<AgentManager>,
        Arc<SessionManager>,
        broadcast::Receiver<Event>,
    ) {
        let (tx, rx) = broadcast::channel(4096);
        let sessions = SessionManager::new(tx.clone());
        let inbox = Arc::new(Inbox::new(Arc::new(MemoryRules::default()), tx.clone()));
        let m = AgentManager::new(
            tx,
            inbox,
            Arc::new(StubRegistry),
            Arc::new(crate::agent_pty::SessionPtyHost::new(sessions.clone())),
            AgentOptions {
                worktrees_dir: None,
                sessions: Some(sessions.clone()),
            },
        );
        (m, sessions, rx)
    }

    fn params(dir: &Path) -> AgentCreateParams {
        AgentCreateParams {
            harness_id: "stub".into(),
            name: None,
            location: AgentLocation::Dir {
                path: dir.display().to_string(),
            },
            prompt: None,
            allow_npx: None,
            command: None,
        }
    }

    async fn wait_status(m: &AgentManager, id: &AgentId, want: AgentStatus) {
        for _ in 0..200 {
            if m.get(id, None, None).unwrap().info.status == want {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!(
            "status {:?}, wanted {want:?}",
            m.get(id, None, None).unwrap().info.status
        );
    }

    #[tokio::test]
    async fn prompt_permission_and_rules() {
        let dir = tempfile::tempdir().unwrap();
        let (m, _rx) = manager();
        let info = m.create(params(dir.path())).await.unwrap();
        assert_eq!(info.status, AgentStatus::Starting);
        wait_status(&m, &info.id, AgentStatus::Idle).await;

        m.prompt(&info.id, "one".into()).unwrap();
        // Prompting while a turn runs is refused.
        let e = m.prompt(&info.id, "two".into()).unwrap_err();
        assert_eq!(e.error_code(), Some(ErrorCode::InvalidAgentState));
        wait_status(&m, &info.id, AgentStatus::WaitingApproval).await;
        let items = m.inbox().list();
        assert_eq!(items.len(), 1);
        m.respond(&items[0].id, InboxDecision::AllowAlways).unwrap();
        wait_status(&m, &info.id, AgentStatus::Idle).await;

        // Second identical request: answered by the rule, never pending.
        m.prompt(&info.id, "three".into()).unwrap();
        wait_status(&m, &info.id, AgentStatus::Idle).await;
        assert!(m.inbox().list().is_empty());

        let got = m.get(&info.id, None, None).unwrap();
        let seqs: Vec<u32> = got.updates.iter().map(|r| r.seq).collect();
        assert_eq!(seqs, (1..=seqs.len() as u32).collect::<Vec<_>>());
        assert!(
            matches!(&got.updates[0].update, AgentUpdate::UserMessage { text } if text == "one")
        );
        assert_eq!(m.get(&info.id, Some(2), None).unwrap().updates[0].seq, 3);
    }

    #[tokio::test]
    async fn cancel_resolves_items_and_stop_remove() {
        let dir = tempfile::tempdir().unwrap();
        let (m, mut rx) = manager();
        let mut p = params(dir.path());
        p.prompt = Some("first".into());
        let info = m.create(p).await.unwrap();
        // The adapter sends the initial prompt.
        wait_status(&m, &info.id, AgentStatus::WaitingApproval).await;
        let e = m.cancel(&AgentId("nope".into())).unwrap_err();
        assert_eq!(e.error_code(), Some(ErrorCode::AgentNotFound));
        m.cancel(&info.id).unwrap();
        assert!(m.inbox().list().is_empty());
        wait_status(&m, &info.id, AgentStatus::Idle).await;
        let e = m.cancel(&info.id).unwrap_err();
        assert_eq!(e.error_code(), Some(ErrorCode::InvalidAgentState));

        let mut saw_cancel = false;
        while let Ok(ev) = rx.try_recv() {
            if let Event::InboxItemResolved { resolution, .. } = ev {
                saw_cancel |= resolution.outcome == InboxOutcome::Cancelled
                    && resolution.by == InboxResolvedBy::Cancel;
            }
        }
        assert!(saw_cancel);

        m.stop(&info.id, false).await.unwrap();
        wait_status(&m, &info.id, AgentStatus::Done).await;
        m.stop(&info.id, false).await.unwrap();
        let e = m.prompt(&info.id, "x".into()).unwrap_err();
        assert_eq!(e.error_code(), Some(ErrorCode::InvalidAgentState));
        m.remove(&info.id, false, false).await.unwrap();
        assert!(m.list().is_empty());
        let e = m.remove(&info.id, false, false).await.unwrap_err();
        assert_eq!(e.error_code(), Some(ErrorCode::AgentNotFound));
    }

    #[tokio::test]
    async fn limits_and_locations() {
        let dir = tempfile::tempdir().unwrap();
        let (m, _rx) = manager();
        let mut p = params(dir.path());
        p.prompt = Some("x".repeat(MAX_PROMPT_BYTES as usize + 1));
        let e = m.create(p).await.unwrap_err();
        assert_eq!(e.error_code(), Some(ErrorCode::LimitExceeded));

        let mut p = params(dir.path());
        p.location = AgentLocation::Worktree {
            repo: dir.path().display().to_string(),
            branch: None,
        };
        // No worktrees dir configured.
        let e = m.create(p).await.unwrap_err();
        assert_eq!(e.error_code(), Some(ErrorCode::GitError));

        let mut p = params(dir.path());
        p.location = AgentLocation::Dir {
            path: "relative".into(),
        };
        let e = m.create(p).await.unwrap_err();
        assert_eq!(e.error_code(), Some(ErrorCode::InvalidParams));

        let mut p = params(dir.path());
        p.harness_id = "missing".into();
        let e = m.create(p).await.unwrap_err();
        assert_eq!(e.error_code(), Some(ErrorCode::HarnessUnavailable));

        for _ in 0..MAX_AGENTS {
            m.create(params(dir.path())).await.unwrap();
        }
        let e = m.create(params(dir.path())).await.unwrap_err();
        assert_eq!(e.error_code(), Some(ErrorCode::LimitExceeded));
        let first = m.list()[0].id.clone();
        let e = m
            .prompt(&first, "x".repeat(MAX_PROMPT_BYTES as usize + 1))
            .unwrap_err();
        assert_eq!(e.error_code(), Some(ErrorCode::LimitExceeded));
        m.shutdown().await;
        for a in m.list() {
            assert_eq!(a.status, AgentStatus::Done);
        }
    }

    async fn wait_for(what: &str, mut f: impl FnMut() -> bool) {
        for _ in 0..1000 {
            if f() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        panic!("timed out waiting for {what}");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn pty_agent_runs_in_an_owned_session() {
        let dir = tempfile::tempdir().unwrap();
        let (m, sessions, _rx) = pty_manager();
        let mut p = params(dir.path());
        p.harness_id = "pty".into();
        let info = m.create(p).await.unwrap();
        let sid = info
            .session_id
            .clone()
            .expect("PTY agents expose their session");
        let s = sessions.list().into_iter().find(|s| s.id == sid).unwrap();
        assert_eq!(s.owner.as_ref(), Some(&info.id));
        wait_status(&m, &info.id, AgentStatus::Idle).await;

        m.prompt(&info.id, "hello".into()).unwrap();
        wait_for("echo", || {
            m.get(&info.id, None, None).unwrap().updates.iter().any(
                |r| matches!(&r.update, AgentUpdate::AgentMessageChunk { text } if text == "hello"),
            )
        })
        .await;
        wait_status(&m, &info.id, AgentStatus::Idle).await;

        // A normal terminal keeps no owner.
        let plain = sessions
            .create(forge_protocol::session::SessionCreateParams {
                cwd: None,
                command: Some(vec!["/bin/sh".into(), "-c".into(), "sleep 30".into()]),
                env: Default::default(),
                size: forge_protocol::session::TermSize { cols: 80, rows: 24 },
                workspace: None,
            })
            .await
            .unwrap();
        assert_eq!(plain.owner, None);

        // Removing the agent closes its session (gone once the shell exits).
        m.remove(&info.id, false, false).await.unwrap();
        wait_for("session closed", || {
            !sessions.list().iter().any(|s| s.id == sid)
        })
        .await;
        assert!(sessions.list().iter().any(|s| s.id == plain.id));
        sessions.close(&plain.id, true).unwrap();
    }

    #[tokio::test]
    async fn files_changed_from_edits_and_git() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = std::fs::canonicalize(tmp.path()).unwrap();
        let (m, mut rx) = manager();
        let mut p = params(&dir);
        p.harness_id = "edit".into();
        let info = m.create(p).await.unwrap();
        wait_status(&m, &info.id, AgentStatus::Idle).await;
        let snapshots = |m: &AgentManager| -> Vec<Vec<String>> {
            m.get(&info.id, None, None)
                .unwrap()
                .updates
                .into_iter()
                .filter_map(|r| match r.update {
                    AgentUpdate::FilesChanged { paths } => Some(paths),
                    _ => None,
                })
                .collect()
        };
        m.prompt(&info.id, "a.txt".into()).unwrap();
        wait_for("first snapshot", || snapshots(&m).len() == 1).await;
        let a = dir.join("a.txt").display().to_string();
        assert_eq!(snapshots(&m)[0], std::slice::from_ref(&a));
        wait_status(&m, &info.id, AgentStatus::Idle).await;
        m.prompt(&info.id, "b.txt".into()).unwrap();
        wait_for("second snapshot", || snapshots(&m).len() == 2).await;
        // Full snapshots, never deltas; pending edits are not included.
        let b = dir.join("b.txt").display().to_string();
        assert_eq!(snapshots(&m)[1], [a, b]);
        // The snapshot is announced as an event too.
        let mut saw = false;
        while let Ok(ev) = rx.try_recv() {
            saw |= matches!(
                ev,
                Event::AgentUpdate {
                    update: AgentUpdate::FilesChanged { .. },
                    ..
                }
            );
        }
        assert!(saw);
        m.shutdown().await;
    }

    #[test]
    fn files_tracker_rules() {
        let cwd = Path::new("/w");
        let mut t = FilesTracker::default();
        let call = |id: &str, kind, status, path: &str| {
            AgentUpdate::ToolCall(ToolCall {
                tool_call_id: id.into(),
                title: "t".into(),
                tool_kind: kind,
                status,
                locations: vec![ToolCallLocation {
                    path: path.into(),
                    line: None,
                }],
                content: vec![],
                command: None,
            })
        };
        use forge_protocol::agent::ToolCallStatus as S;
        // Reads and failed edits do not count; relative paths are resolved.
        assert!(!t.observe(&call("r", ToolKind::Read, S::Completed, "/w/r"), cwd));
        assert!(!t.observe(&call("f", ToolKind::Edit, S::Failed, "/w/f"), cwd));
        assert!(t.observe(&call("e", ToolKind::Delete, S::Completed, "rel/x"), cwd));
        assert_eq!(t.take_if_changed(), Some(vec!["/w/rel/x".to_owned()]));
        assert_eq!(t.take_if_changed(), None);
        t.git = ["/w/g".to_owned()].into();
        assert_eq!(
            t.take_if_changed(),
            Some(vec!["/w/g".to_owned(), "/w/rel/x".to_owned()])
        );
        t.git.clear();
        assert_eq!(t.take_if_changed(), Some(vec!["/w/rel/x".to_owned()]));
        // Unfinished calls are bounded.
        for i in 0..(MAX_TRACKED_TOOL_CALLS + 5) {
            t.observe(
                &call(&i.to_string(), ToolKind::Edit, S::Pending, "/w/p"),
                cwd,
            );
        }
        assert!(t.calls.len() <= MAX_TRACKED_TOOL_CALLS);
    }

    #[test]
    fn transcript_ring_bounds() {
        let mut t = Transcript::default();
        for i in 0..(TRANSCRIPT_MAX_UPDATES + 10) {
            t.push(AgentUpdate::AgentMessageChunk {
                text: i.to_string(),
            });
        }
        assert_eq!(t.records.len(), TRANSCRIPT_MAX_UPDATES as usize);
        assert_eq!(t.since(None)[0].seq, 11);
        let big = "x".repeat(3 * 1024 * 1024);
        for _ in 0..4 {
            t.push(AgentUpdate::AgentMessageChunk { text: big.clone() });
        }
        assert!(t.bytes <= TRANSCRIPT_MAX_BYTES as usize);
        assert_eq!(
            t.since(None).last().unwrap().seq,
            TRANSCRIPT_MAX_UPDATES + 14
        );
    }

    #[test]
    fn transcript_pages_fit_frames() {
        use forge_protocol::agent::{FileDiff, ToolCall, UPDATE_MAX_TEXT_BYTES};
        let mut t = Transcript::default();
        // Many turns of mixed sizes, one huge diff and some oversize text.
        let cap = UPDATE_MAX_TEXT_BYTES as usize;
        for turn in 0..40u32 {
            t.push(AgentUpdate::UserMessage {
                text: format!("turn {turn}"),
            });
            for _ in 0..20 {
                t.push(AgentUpdate::AgentMessageChunk {
                    text: "z".repeat(10 * 1024),
                });
            }
            t.push(AgentUpdate::AgentMessageChunk {
                text: "w".repeat(cap + 1000),
            });
        }
        let huge = "d".repeat(4 * cap);
        let rec = t.push(AgentUpdate::ToolCall(ToolCall {
            tool_call_id: "big".into(),
            title: "Write".into(),
            tool_kind: ToolKind::Edit,
            status: ToolCallStatus::Completed,
            locations: vec![],
            content: vec![ToolContent::Diff(FileDiff {
                path: "/w/big".into(),
                old_text: Some(huge.clone()),
                new_text: huge,
            })],
            command: None,
        }));
        assert_eq!(rec.truncated, Some(true));
        assert!(serde_json::to_vec(&rec).unwrap().len() < 4096);

        let retained: Vec<u32> = t.since(None).iter().map(|r| r.seq).collect();
        let mut got = Vec::new();
        let mut since = 0;
        let mut pages = 0;
        loop {
            let (page, more) = t.page(since, AGENT_GET_MAX_LIMIT);
            pages += 1;
            let json = serde_json::to_vec(&page).unwrap().len();
            assert!(
                json + 64 * 1024 < forge_protocol::frame::MAX_FRAME_LEN,
                "page of {json} bytes"
            );
            assert!(!page.is_empty() || !more);
            got.extend(page.iter().map(|r| r.seq));
            since = page.last().map_or(since, |r| r.seq);
            if !more {
                break;
            }
        }
        assert!(pages > 2, "{pages}");
        assert_eq!(got, retained);
        // A limit and a position in the middle.
        let (page, more) = t.page(retained[10], 3);
        assert_eq!(
            page.iter().map(|r| r.seq).collect::<Vec<_>>(),
            retained[11..14]
        );
        assert!(more);
        // Past the end: empty, no more.
        let (page, more) = t.page(u32::MAX, 10);
        assert!(page.is_empty() && !more);
    }

    #[test]
    fn unavailable_carries_install_hint() {
        let e = unavailable(&HarnessUnavailable {
            harness_id: "x".into(),
            reason: "not found".into(),
            install_hint: Some("npm i x".into()),
            alternative: Some("y".into()),
        });
        assert_eq!(e.error_code(), Some(ErrorCode::HarnessUnavailable));
        assert_eq!(
            e.data,
            Some(
                serde_json::json!({"harnessId": "x", "reason": "not found", "installHint": "npm i x", "alternative": "y"})
            )
        );
    }

    #[tokio::test]
    async fn builtin_registry_lists_demo() {
        // An empty detection PATH: no real harness is found or probed.
        let empty = tempfile::tempdir().unwrap();
        let registry = Registry::new(
            DetectConfig::new(empty.path().as_os_str().to_owned())
                .with_demo_program(locate_fake_agent()),
        );
        let list = HarnessSource::list(&registry, false).await;
        assert!(
            list.iter()
                .any(|h| h.id == "demo" && h.kind == HarnessKind::Demo)
        );
    }

    #[test]
    fn exit_errors() {
        assert_eq!(
            exit_error(&ExitInfo {
                code: Some(0),
                ..ExitInfo::default()
            }),
            None
        );
        let e = exit_error(&ExitInfo {
            code: Some(3),
            stderr_tail: "boom\n".into(),
            ..ExitInfo::default()
        })
        .unwrap();
        assert_eq!(e, "exited with code 3\nboom");
    }
}
