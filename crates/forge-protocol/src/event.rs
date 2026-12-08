//! Daemon events, delivered as JSON-RPC notifications with method
//! [`EVENT_METHOD`] and an [`Event`] as `params`.

use serde::{Deserialize, Serialize};

use crate::session::{SessionId, SessionInfo};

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
}

impl Event {
    /// Topic this event is published on.
    pub fn topic(&self) -> Topic {
        match self {
            Event::SessionCreated { .. }
            | Event::SessionExited { .. }
            | Event::SessionClosed { .. }
            | Event::SessionTitleChanged { .. }
            | Event::SessionCwdChanged { .. }
            | Event::SessionDetached { .. } => Topic::Sessions,
        }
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
