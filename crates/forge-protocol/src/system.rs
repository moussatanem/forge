//! `system.*` methods: handshake and liveness.

use serde::{Deserialize, Serialize};

/// Parameters for methods that take none. Serialises as `{}`; the daemon also
/// accepts an absent or `null` `params`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct NoParams {}

/// Identifies the connecting client (for logs only).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct ClientInfo {
    /// Client name, e.g. `forge-desktop`.
    pub name: String,
    /// Client version.
    pub version: String,
}

/// `system.hello` parameters. Must be the first request on a connection.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct HelloParams {
    /// Must equal the daemon's `PROTOCOL_VERSION`.
    pub protocol_version: u32,
    /// Who is connecting.
    pub client: ClientInfo,
    /// Contents of the daemon's token file.
    pub token: String,
}

/// `system.hello` result.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct HelloResult {
    /// The daemon's protocol version (equal to the client's on success).
    pub protocol_version: u32,
    /// Daemon build version.
    pub daemon_version: String,
    /// Optional features supported by this daemon.
    pub capabilities: Vec<String>,
}

/// Line printed by `forged` on stdout once it is listening, as one JSON object.
/// Lets a launcher (e.g. Electron main in dev) find the socket and token file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct DaemonReady {
    /// Always `"ready"`.
    pub event: String,
    /// Absolute path of the Unix socket.
    pub socket_path: String,
    /// Absolute path of the token file (mode 0600).
    pub token_path: String,
    /// Daemon process id.
    pub pid: u32,
    /// Protocol version spoken.
    pub protocol_version: u32,
    /// Daemon build version.
    pub daemon_version: String,
}
