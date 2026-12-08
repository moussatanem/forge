//! Daemon events, delivered as JSON-RPC notifications with method
//! [`EVENT_METHOD`] and an [`Event`] as `params`.

use serde::{Deserialize, Serialize};

use crate::agent::{AgentId, AgentInfo, AgentStatus, AgentUpdate};
use crate::inbox::{InboxItem, InboxItemId, InboxResolution};
use crate::recorder::{RunId, RunInfo, StepInfo};
use crate::session::{SessionId, SessionInfo};
use crate::workspace::{Project, WorktreeEntry};

/// Why the daemon detached a channel on its own.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub enum DetachReason {
    /// The client did not read output fast enough and its queue overflowed.
    /// Re-attaching gets a fresh channel and a replay of recent output.
    SlowConsumer,
    /// The session was removed from the daemon.
    SessionClosed,
}

/// Notification method carrying every [`Event`].
pub const EVENT_METHOD: &str = "event";

/// Event topics a client can subscribe to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub enum Topic {
    /// Session lifecycle and metadata events.
    Sessions,
    /// Agent lifecycle, status and transcript events.
    Agents,
    /// Inbox items added and resolved.
    Inbox,
    /// Projects and worktrees added, changed and removed.
    Workspace,
    /// Flight recorder runs and steps.
    Recorder,
}

/// A daemon event.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum Event {
    /// A session was created.
    SessionCreated {
        /// The new session.
        info: SessionInfo,
    },
    /// A session's process exited.
    SessionExited {
        /// Session id.
        id: SessionId,
        /// Exit code, if it exited normally.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[cfg_attr(feature = "ts", ts(optional))]
        code: Option<i32>,
        /// Signal name, if it was killed.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[cfg_attr(feature = "ts", ts(optional))]
        signal: Option<String>,
    },
    /// A session was removed from the daemon.
    SessionClosed {
        /// Session id.
        id: SessionId,
    },
    /// A session's title changed.
    SessionTitleChanged {
        /// Session id.
        id: SessionId,
        /// New title.
        title: String,
    },
    /// A session's working directory changed.
    SessionCwdChanged {
        /// Session id.
        id: SessionId,
        /// New working directory.
        cwd: String,
    },
    /// The daemon detached one of this connection's channels. Sent only to the
    /// connection that owned the channel, whatever its topic subscriptions.
    /// The channel number is not reused.
    SessionDetached {
        /// Session the channel was attached to.
        id: SessionId,
        /// The channel that no longer receives output or accepts input.
        channel: u32,
        /// Why it was detached.
        reason: DetachReason,
    },
    /// An agent was created.
    AgentCreated {
        /// The new agent.
        info: AgentInfo,
    },
    /// An agent's status or activity changed.
    AgentStatusChanged {
        /// Agent id.
        id: AgentId,
        /// New status.
        status: AgentStatus,
        /// What it is doing now.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[cfg_attr(feature = "ts", ts(optional))]
        activity: Option<String>,
        /// The agent's current `lastError` (as in `AgentInfo`); absent when
        /// it has none. Set when the agent fails, typically together with
        /// status `error`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[cfg_attr(feature = "ts", ts(optional))]
        last_error: Option<String>,
    },
    /// An agent produced a transcript update (same `seq` / `at` as in
    /// `agent.get`).
    AgentUpdate {
        /// Agent id.
        id: AgentId,
        /// Per-agent sequence number.
        seq: u32,
        /// Time, milliseconds since the Unix epoch.
        at: f64,
        /// The update.
        update: AgentUpdate,
        /// Same as `AgentUpdateRecord.truncated`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[cfg_attr(feature = "ts", ts(optional))]
        truncated: Option<bool>,
    },
    /// An agent was removed from the daemon.
    AgentRemoved {
        /// Agent id.
        id: AgentId,
    },
    /// An item was added to the inbox.
    InboxItemAdded {
        /// The new item.
        item: InboxItem,
    },
    /// An inbox item was resolved and left the inbox.
    InboxItemResolved {
        /// Item id.
        item_id: InboxItemId,
        /// How and by whom (`outcome`, `by` inline).
        #[serde(flatten)]
        #[cfg_attr(feature = "ts", ts(flatten))]
        resolution: InboxResolution,
    },
    /// A project was added.
    ProjectAdded {
        /// The new project.
        project: Project,
    },
    /// A project was forgotten.
    ProjectRemoved {
        /// Project path.
        path: String,
    },
    /// A worktree appeared: one being created (state `creating`) or one found
    /// on disk (state `ready`).
    WorktreeAdded {
        /// The worktree.
        worktree: WorktreeEntry,
    },
    /// A worktree changed (e.g. `creating` to `ready` or `failed`, or
    /// `removing`).
    WorktreeUpdated {
        /// The worktree as it is now.
        worktree: WorktreeEntry,
    },
    /// A worktree was removed (or a failed entry dismissed).
    WorktreeRemoved {
        /// Project it belonged to.
        project: String,
        /// Worktree path.
        path: String,
    },
    /// A run started, ended or changed (step count, head, ...).
    RecorderRunChanged {
        /// The run as it is now.
        run: RunInfo,
    },
    /// A step was recorded (list form: text cut as in `recorder.steps`).
    RecorderStepAdded {
        /// Run.
        run_id: RunId,
        /// The new step.
        step: StepInfo,
    },
    /// A recorded step changed (e.g. its snapshot was taken or merged).
    RecorderStepUpdated {
        /// Run.
        run_id: RunId,
        /// The step as it is now (list form).
        step: StepInfo,
    },
    /// This connection missed events (it fell behind the daemon's event
    /// stream, or an event was too large to send). Sent only to the affected
    /// connection, whatever its subscriptions, and only for topics it is
    /// subscribed to. The client must reload the state of each listed topic
    /// with the list methods (`session.list`; `agent.list` and `agent.get`
    /// with its `sinceSeq`; `inbox.list`; `workspace.projects.list` and
    /// `workspace.worktrees.list`; `recorder.runs` and `recorder.steps`)
    /// instead of relying on the events it received so far.
    Resync {
        /// Topics whose events may have been lost, sorted.
        topics: Vec<Topic>,
    },
}

impl Event {
    /// Topic this event is published on; `None` for per-connection notices
    /// that are never published ([`Event::Resync`]).
    pub fn topic(&self) -> Option<Topic> {
        Some(match self {
            Event::SessionCreated { .. }
            | Event::SessionExited { .. }
            | Event::SessionClosed { .. }
            | Event::SessionTitleChanged { .. }
            | Event::SessionCwdChanged { .. }
            | Event::SessionDetached { .. } => Topic::Sessions,
            Event::AgentCreated { .. }
            | Event::AgentStatusChanged { .. }
            | Event::AgentUpdate { .. }
            | Event::AgentRemoved { .. } => Topic::Agents,
            Event::InboxItemAdded { .. } | Event::InboxItemResolved { .. } => Topic::Inbox,
            Event::ProjectAdded { .. }
            | Event::ProjectRemoved { .. }
            | Event::WorktreeAdded { .. }
            | Event::WorktreeUpdated { .. }
            | Event::WorktreeRemoved { .. } => Topic::Workspace,
            Event::RecorderRunChanged { .. }
            | Event::RecorderStepAdded { .. }
            | Event::RecorderStepUpdated { .. } => Topic::Recorder,
            Event::Resync { .. } => return None,
        })
    }
}

/// `subscribe` / `unsubscribe` parameters.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct SubscribeParams {
    /// Topics to add or remove.
    pub topics: Vec<Topic>,
}

/// `subscribe` / `unsubscribe` result: the connection's topics afterwards.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct SubscribeResult {
    /// Currently subscribed topics, sorted.
    pub topics: Vec<Topic>,
}
