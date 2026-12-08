//! JSON-RPC 2.0 envelopes and error codes.
//!
//! The typed method table lives in [`crate::methods`]; these envelopes carry
//! `params` / `result` as raw JSON so a single decoder handles every method.

use serde::de::{self, Deserializer};
use serde::{Deserialize, Serialize, Serializer};
use serde_json::Value;

/// The literal `"2.0"` required in every JSON-RPC 2.0 message.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct JsonRpcVersion;

impl Serialize for JsonRpcVersion {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str("2.0")
    }
}

impl<'de> Deserialize<'de> for JsonRpcVersion {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let v = <std::borrow::Cow<'de, str>>::deserialize(d)?;
        if v == "2.0" {
            Ok(JsonRpcVersion)
        } else {
            Err(de::Error::invalid_value(
                de::Unexpected::Str(&v),
                &"\"2.0\"",
            ))
        }
    }
}

/// Request id: a number or a string (JSON-RPC 2.0). Clients should use
/// integers below 2^53 so JavaScript can represent them exactly.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(untagged)]
pub enum RequestId {
    /// Numeric id.
    Number(#[cfg_attr(feature = "ts", ts(type = "number"))] i64),
    /// String id.
    String(String),
}

impl From<i64> for RequestId {
    fn from(n: i64) -> Self {
        RequestId::Number(n)
    }
}

impl From<String> for RequestId {
    fn from(s: String) -> Self {
        RequestId::String(s)
    }
}

/// A request (has an `id`, expects a response).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct RpcRequest {
    /// Always `"2.0"`.
    #[cfg_attr(feature = "ts", ts(type = "\"2.0\""))]
    pub jsonrpc: JsonRpcVersion,
    /// Correlates the response.
    pub id: RequestId,
    /// Method name, e.g. `session.create`.
    pub method: String,
    /// Method parameters (an object). Absent is treated as `{}`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub params: Option<Value>,
}

impl RpcRequest {
    /// Build a request.
    pub fn new(id: impl Into<RequestId>, method: impl Into<String>, params: Value) -> Self {
        Self {
            jsonrpc: JsonRpcVersion,
            id: id.into(),
            method: method.into(),
            params: Some(params),
        }
    }
}

/// A notification (no `id`, no response). Daemon events use method
/// [`EVENT_METHOD`](crate::event::EVENT_METHOD).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct RpcNotification {
    /// Always `"2.0"`.
    #[cfg_attr(feature = "ts", ts(type = "\"2.0\""))]
    pub jsonrpc: JsonRpcVersion,
    /// Method name.
    pub method: String,
    /// Parameters.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub params: Option<Value>,
}

impl RpcNotification {
    /// Build a notification.
    pub fn new(method: impl Into<String>, params: Value) -> Self {
        Self {
            jsonrpc: JsonRpcVersion,
            method: method.into(),
            params: Some(params),
        }
    }
}

/// Successful response.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct RpcSuccess {
    /// Always `"2.0"`.
    #[cfg_attr(feature = "ts", ts(type = "\"2.0\""))]
    pub jsonrpc: JsonRpcVersion,
    /// Id of the request this answers.
    pub id: RequestId,
    /// Method result (`null` for methods without one).
    pub result: Value,
}

/// Error response.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct RpcFailure {
    /// Always `"2.0"`.
    #[cfg_attr(feature = "ts", ts(type = "\"2.0\""))]
    pub jsonrpc: JsonRpcVersion,
    /// Id of the request this answers; `null` if it could not be determined.
    pub id: Option<RequestId>,
    /// The error.
    pub error: RpcError,
}

/// Any response. Decoding tries [`RpcFailure`] first (it requires `error`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(untagged)]
pub enum RpcResponse {
    /// Error response.
    Failure(RpcFailure),
    /// Successful response.
    Success(RpcSuccess),
}

impl RpcResponse {
    /// A success response.
    pub fn success(id: RequestId, result: Value) -> Self {
        RpcResponse::Success(RpcSuccess {
            jsonrpc: JsonRpcVersion,
            id,
            result,
        })
    }

    /// An error response.
    pub fn failure(id: Option<RequestId>, error: RpcError) -> Self {
        RpcResponse::Failure(RpcFailure {
            jsonrpc: JsonRpcVersion,
            id,
            error,
        })
    }

    /// The id this response answers.
    pub fn id(&self) -> Option<&RequestId> {
        match self {
            RpcResponse::Failure(f) => f.id.as_ref(),
            RpcResponse::Success(s) => Some(&s.id),
        }
    }
}

/// Anything a client may send in an RPC frame.
#[derive(Debug, Clone, PartialEq)]
pub enum ClientMessage {
    /// A request.
    Request(RpcRequest),
    /// A notification (currently ignored by the daemon).
    Notification(RpcNotification),
}

/// Anything the daemon may send in an RPC frame.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(untagged)]
pub enum ServerMessage {
    /// Response to a request.
    Response(RpcResponse),
    /// Notification (events).
    Notification(RpcNotification),
}

impl ClientMessage {
    /// Parse one client RPC frame.
    ///
    /// Errors are already shaped as the JSON-RPC error to send back (with the
    /// request id when it could be recovered).
    // The error is built once per bad frame and sent straight back; its size
    // only crosses clippy's threshold when serde_json's `preserve_order`
    // feature is unified in (pulled by `agent-client-protocol`).
    #[allow(clippy::result_large_err)]
    pub fn parse(text: &str) -> Result<Self, (Option<RequestId>, RpcError)> {
        let value: Value = serde_json::from_str(text)
            .map_err(|e| (None, RpcError::new(ErrorCode::ParseError, e.to_string())))?;
        let id = value.get("id").and_then(|v| RequestId::deserialize(v).ok());
        let has_id = value.get("id").is_some();
        let invalid = |e: serde_json::Error| {
            (
                id.clone(),
                RpcError::new(ErrorCode::InvalidRequest, e.to_string()),
            )
        };
        if has_id {
            RpcRequest::deserialize(&value)
                .map(ClientMessage::Request)
                .map_err(invalid)
        } else {
            RpcNotification::deserialize(&value)
                .map(ClientMessage::Notification)
                .map_err(invalid)
        }
    }
}

/// Error object of a failed response.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct RpcError {
    /// One of [`ErrorCode`] (unknown codes must be tolerated by clients).
    pub code: i32,
    /// Human-readable message.
    pub message: String,
    /// Extra structured details.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub data: Option<Value>,
}

impl RpcError {
    /// Error with a code and message.
    pub fn new(code: ErrorCode, message: impl Into<String>) -> Self {
        Self {
            code: code.code(),
            message: message.into(),
            data: None,
        }
    }

    /// Attach structured data.
    #[must_use]
    pub fn with_data(mut self, data: Value) -> Self {
        self.data = Some(data);
        self
    }

    /// The known code, if any.
    pub fn error_code(&self) -> Option<ErrorCode> {
        ErrorCode::from_code(self.code)
    }
}

impl std::fmt::Display for RpcError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "rpc error {}: {}", self.code, self.message)
    }
}

impl std::error::Error for RpcError {}

macro_rules! error_codes {
    ($( $(#[$m:meta])* $name:ident = $code:expr, )*) => {
        /// Fixed error codes: standard JSON-RPC codes plus application codes in
        /// the `-32001..=-32099` server-error range.
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
        pub enum ErrorCode {
            $( $(#[$m])* $name, )*
        }

        impl ErrorCode {
            /// Every code, in declaration order.
            pub const ALL: &'static [ErrorCode] = &[$(ErrorCode::$name),*];

            /// Numeric wire value.
            pub const fn code(self) -> i32 {
                match self { $(ErrorCode::$name => $code,)* }
            }

            /// Identifier (used for generated TypeScript constants).
            pub const fn name(self) -> &'static str {
                match self { $(ErrorCode::$name => stringify!($name),)* }
            }

            /// Look up a numeric code.
            pub fn from_code(code: i32) -> Option<Self> {
                match code { $($code => Some(ErrorCode::$name),)* _ => None }
            }
        }
    };
}

error_codes! {
    /// Invalid JSON.
    ParseError = -32700,
    /// Not a valid JSON-RPC request object.
    InvalidRequest = -32600,
    /// Unknown method.
    MethodNotFound = -32601,
    /// Parameters do not match the method.
    InvalidParams = -32602,
    /// Unexpected daemon error.
    InternalError = -32603,
    /// Missing or wrong token in `system.hello`.
    Unauthorized = -32001,
    /// Client and daemon protocol versions differ.
    IncompatibleVersion = -32002,
    /// A method other than `system.hello` was called before the handshake.
    HandshakeRequired = -32003,
    /// No session with that id.
    SessionNotFound = -32004,
    /// No attached channel with that number on this connection.
    ChannelNotFound = -32005,
    /// Spawning the session's process failed.
    SpawnFailed = -32006,
    /// The session's process has exited.
    SessionNotRunning = -32007,
    /// A size or count limit was exceeded (see the error message).
    LimitExceeded = -32008,
    /// No agent with that id.
    AgentNotFound = -32010,
    /// The harness is not installed, not detected or needs an opt-in (e.g.
    /// `allowNpx`); see the message / data.
    HarnessUnavailable = -32011,
    /// The agent's status does not allow this (e.g. prompting a stopped agent,
    /// answering an item that is no longer pending).
    InvalidAgentState = -32012,
    /// A git operation failed (worktree creation or removal).
    GitError = -32013,
    /// No project with that path.
    ProjectNotFound = -32014,
    /// No worktree with that path in any project.
    WorktreeNotFound = -32015,
    /// The worktree has live agents or sessions, or is still being created;
    /// retry with `force` where the method allows it.
    WorktreeBusy = -32016,
    /// The path is not inside a git repository.
    NotARepository = -32017,
    /// No recorded run with that id.
    RunNotFound = -32020,
    /// No step with that `seq` in the run.
    StepNotFound = -32021,
    /// The step has no usable snapshot (skipped, pruned or not taken yet).
    SnapshotUnavailable = -32022,
    /// The work tree changed since `recorder.rewindPreview`; preview again.
    RewindConflict = -32023,
    /// The recorder failed or is disabled (e.g. git unavailable); see the
    /// message.
    RecorderError = -32024,
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn version_literal_enforced() {
        assert_eq!(serde_json::to_value(JsonRpcVersion).unwrap(), json!("2.0"));
        assert!(serde_json::from_value::<JsonRpcVersion>(json!("1.0")).is_err());
        assert!(serde_json::from_value::<JsonRpcVersion>(json!(2)).is_err());
    }

    #[test]
    fn request_roundtrip_and_optional_params() {
        let r = RpcRequest::new(1, "system.ping", json!({}));
        let v = serde_json::to_value(&r).unwrap();
        assert_eq!(
            v,
            json!({"jsonrpc":"2.0","id":1,"method":"system.ping","params":{}})
        );
        assert_eq!(serde_json::from_value::<RpcRequest>(v).unwrap(), r);
        let bare: RpcRequest =
            serde_json::from_value(json!({"jsonrpc":"2.0","id":"a","method":"m"})).unwrap();
        assert_eq!(bare.params, None);
        assert_eq!(bare.id, RequestId::String("a".into()));
    }

    #[test]
    fn response_variants_decode() {
        let ok: RpcResponse =
            serde_json::from_value(json!({"jsonrpc":"2.0","id":3,"result":null})).unwrap();
        assert_eq!(ok, RpcResponse::success(3.into(), Value::Null));
        let err: RpcResponse = serde_json::from_value(
            json!({"jsonrpc":"2.0","id":null,"error":{"code":-32700,"message":"x"}}),
        )
        .unwrap();
        assert_eq!(
            err,
            RpcResponse::failure(None, RpcError::new(ErrorCode::ParseError, "x"))
        );
        // The null id must be serialised, not skipped.
        assert_eq!(serde_json::to_value(&err).unwrap()["id"], Value::Null);
    }

    #[test]
    fn client_message_parse() {
        let req = ClientMessage::parse(r#"{"jsonrpc":"2.0","id":5,"method":"x"}"#).unwrap();
        assert!(matches!(req, ClientMessage::Request(_)));
        let note = ClientMessage::parse(r#"{"jsonrpc":"2.0","method":"x"}"#).unwrap();
        assert!(matches!(note, ClientMessage::Notification(_)));
        let (id, e) = ClientMessage::parse("{nope").unwrap_err();
        assert_eq!((id, e.error_code()), (None, Some(ErrorCode::ParseError)));
        let (id, e) = ClientMessage::parse(r#"{"jsonrpc":"1.0","id":9,"method":"x"}"#).unwrap_err();
        assert_eq!(
            (id, e.error_code()),
            (Some(9.into()), Some(ErrorCode::InvalidRequest))
        );
    }

    #[test]
    fn error_codes_unique_and_lookup() {
        let mut seen = std::collections::HashSet::new();
        for c in ErrorCode::ALL {
            assert!(seen.insert(c.code()), "duplicate code {}", c.code());
            assert_eq!(ErrorCode::from_code(c.code()), Some(*c));
        }
        assert_eq!(ErrorCode::from_code(1), None);
        assert_eq!(ErrorCode::Unauthorized.code(), -32001);
    }
}
