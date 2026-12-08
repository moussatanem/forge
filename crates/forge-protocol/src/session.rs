//! `session.*` methods: PTY sessions (the Terminal concept).

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::agent::AgentId;

/// Session identifier: a UUIDv7 string.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(transparent)]
pub struct SessionId(pub String);

impl std::fmt::Display for SessionId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl From<&str> for SessionId {
    fn from(s: &str) -> Self {
        SessionId(s.to_owned())
    }
}

/// Terminal size in character cells.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct TermSize {
    /// Columns (> 0).
    pub cols: u16,
    /// Rows (> 0).
    pub rows: u16,
}

impl TermSize {
    /// `true` when both dimensions are non-zero.
    pub fn is_valid(self) -> bool {
        self.cols > 0 && self.rows > 0
    }
}

/// Lifecycle state of a session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum SessionState {
    /// The process is running.
    Running,
    /// The process exited (code) or was killed (signal).
    Exited {
        /// Exit code, if it exited normally.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[cfg_attr(feature = "ts", ts(optional))]
        code: Option<i32>,
        /// Signal name (e.g. `SIGHUP`), if it was killed.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[cfg_attr(feature = "ts", ts(optional))]
        signal: Option<String>,
    },
    /// The process is gone and its exit status is unknown.
    Ended,
}

/// Public description of a session.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct SessionInfo {
    /// Session id.
    pub id: SessionId,
    /// Display title (initially the program name).
    pub title: String,
    /// Working directory, if known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub cwd: Option<String>,
    /// Current terminal size.
    pub size: TermSize,
    /// Lifecycle state.
    pub state: SessionState,
    /// Process id of the session leader, while known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub pid: Option<u32>,
    /// Creation time, milliseconds since the Unix epoch.
    pub created_at_ms: f64,
    /// Agent this session belongs to (its live terminal); absent for the
    /// user's own terminals. Closing the agent's session ends the agent;
    /// removing the agent closes the session.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub owner: Option<AgentId>,
    /// Workspace (canonical worktree path) the session is grouped under;
    /// absent for plain shells. Set from `session.create`, or from the agent
    /// for an agent's own session.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub workspace: Option<String>,
}

/// `session.create` parameters.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct SessionCreateParams {
    /// Working directory; defaults to the user's home directory.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub cwd: Option<String>,
    /// Program and arguments; defaults to `$SHELL`, else `/bin/sh`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub command: Option<Vec<String>>,
    /// Extra environment variables on top of the daemon's environment.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub env: BTreeMap<String, String>,
    /// Initial size.
    pub size: TermSize,
    /// Worktree path to group the session under (echoed, canonicalised, in
    /// `SessionInfo::workspace`). Must be an existing directory; also the
    /// default `cwd`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub workspace: Option<String>,
}

/// `session.attach` parameters.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct SessionAttachParams {
    /// Session to attach to.
    pub id: SessionId,
}

/// `session.attach` result. Output then arrives as PTY-output frames on
/// `channel`, starting with a replay of recent output; PTY-input frames on
/// `channel` are written to the session.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct SessionAttachResult {
    /// Binary channel number, unique within this connection.
    pub channel: u32,
    /// Current terminal size.
    pub size: TermSize,
}

/// `session.detach` parameters.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct SessionDetachParams {
    /// Channel returned by `session.attach`.
    pub channel: u32,
}

/// `session.resize` parameters.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct SessionResizeParams {
    /// Session to resize.
    pub id: SessionId,
    /// New size.
    pub size: TermSize,
}

/// `session.write` parameters (for clients that cannot send binary frames).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct SessionWriteParams {
    /// Target session.
    pub id: SessionId,
    /// Text written verbatim (UTF-8) to the PTY.
    pub data: String,
}

/// `session.close` parameters.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct SessionCloseParams {
    /// Session to close.
    pub id: SessionId,
    /// `false`: hang up and keep the session listed until the process exits.
    /// `true`: hang up and forget the session immediately.
    #[serde(default)]
    pub force: bool,
}
