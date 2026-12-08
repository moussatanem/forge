//! The method table: every JSON-RPC method with its parameter and result types.
//!
//! Each method is a marker type implementing [`Method`]. [`METHODS`] is the
//! allowlist of method names (mirrored into the generated TypeScript).

use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::Value;

use crate::event::{SubscribeParams, SubscribeResult};
use crate::rpc::{ErrorCode, RequestId, RpcError, RpcRequest};
use crate::session::{
    SessionAttachParams, SessionAttachResult, SessionCloseParams, SessionCreateParams,
    SessionDetachParams, SessionInfo, SessionResizeParams, SessionWriteParams,
};
use crate::system::{HelloParams, HelloResult, NoParams};
use crate::ui::{UiStateGetParams, UiStateSetParams};

/// A JSON-RPC method.
pub trait Method {
    /// Wire name, e.g. `session.create`.
    const NAME: &'static str;
    /// Parameter type (`params` object).
    type Params: Serialize + DeserializeOwned;
    /// Result type (`result`); `()` serialises as `null`.
    type Result: Serialize + DeserializeOwned;

    /// Decode `params`; absent or `null` is treated as `{}`.
    fn parse_params(params: Option<Value>) -> Result<Self::Params, RpcError> {
        let value = match params {
            None | Some(Value::Null) => Value::Object(serde_json::Map::new()),
            Some(v) => v,
        };
        serde_json::from_value(value)
            .map_err(|e| RpcError::new(ErrorCode::InvalidParams, format!("{}: {e}", Self::NAME)))
    }

    /// Build a request for this method.
    fn request(
        id: impl Into<RequestId>,
        params: &Self::Params,
    ) -> Result<RpcRequest, serde_json::Error> {
        Ok(RpcRequest::new(
            id,
            Self::NAME,
            serde_json::to_value(params)?,
        ))
    }

    /// Decode a `result` value.
    fn parse_result(result: Value) -> Result<Self::Result, serde_json::Error> {
        serde_json::from_value(result)
    }
}

/// One row of the method table, for code generation.
#[cfg(feature = "ts")]
#[derive(Debug)]
pub struct MethodEntry {
    /// Wire name.
    pub name: &'static str,
    /// TypeScript type of `params`.
    pub params_ts: String,
    /// TypeScript type of `result`.
    pub result_ts: String,
    /// Named types referenced by params/result (name, path relative to the
    /// generated dir without extension).
    pub deps: Vec<(String, String)>,
}

#[cfg(feature = "ts")]
fn ts_deps<T: ts_rs::TS + 'static + ?Sized>(cfg: &ts_rs::Config, out: &mut Vec<(String, String)>) {
    let mut push = |name: String, path: std::path::PathBuf| {
        let path = path.with_extension("").to_string_lossy().replace('\\', "/");
        if !out.iter().any(|(n, _)| *n == name) {
            out.push((name, path));
        }
    };
    if let Some(path) = T::output_path() {
        push(T::ident(cfg), path);
    }
    for d in T::dependencies(cfg) {
        push(d.ts_name, d.output_path);
    }
}

macro_rules! methods {
    ($( $(#[$m:meta])* $ty:ident = $name:literal ($params:ty) -> $result:ty; )*) => {
        $(
            $(#[$m])*
            #[derive(Debug, Clone, Copy)]
            pub struct $ty;

            impl Method for $ty {
                const NAME: &'static str = $name;
                type Params = $params;
                type Result = $result;
            }
        )*

        /// Allowlist of every method name, in table order.
        pub const METHODS: &[&str] = &[$($name),*];

        /// The method table for TypeScript generation.
        #[cfg(feature = "ts")]
        pub fn method_table(cfg: &ts_rs::Config) -> Vec<MethodEntry> {
            use ts_rs::TS;
            vec![$({
                let mut deps = Vec::new();
                ts_deps::<$params>(cfg, &mut deps);
                ts_deps::<$result>(cfg, &mut deps);
                MethodEntry {
                    name: $name,
                    params_ts: <$params as TS>::name(cfg),
                    result_ts: <$result as TS>::name(cfg),
                    deps,
                }
            }),*]
        }

        /// Export every params/result type (and dependencies) with ts-rs.
        #[cfg(feature = "ts")]
        pub fn export_method_types(cfg: &ts_rs::Config) -> Result<(), ts_rs::ExportError> {
            $(
                export_if_named::<$params>(cfg)?;
                export_if_named::<$result>(cfg)?;
            )*
            Ok(())
        }
    };
}

/// Export `T` and its dependencies when it is a named type; for wrappers
/// (`Vec<T>`, `Option<T>`, `()`) export only the dependencies.
#[cfg(feature = "ts")]
fn export_if_named<T: ts_rs::TS + 'static + ?Sized>(
    cfg: &ts_rs::Config,
) -> Result<(), ts_rs::ExportError> {
    struct Visit<'a> {
        cfg: &'a ts_rs::Config,
        err: Option<ts_rs::ExportError>,
    }
    impl ts_rs::TypeVisitor for Visit<'_> {
        fn visit<U: ts_rs::TS + 'static + ?Sized>(&mut self) {
            if self.err.is_none() && U::output_path().is_some() {
                self.err = U::export_all(self.cfg).err();
            }
        }
    }
    if T::output_path().is_some() {
        return T::export_all(cfg);
    }
    let mut v = Visit { cfg, err: None };
    T::visit_dependencies(&mut v);
    v.err.map_or(Ok(()), Err)
}

methods! {
    /// Handshake; must be the first request. Fails with `Unauthorized` or
    /// `IncompatibleVersion` (and the daemon then closes the connection).
    SystemHello = "system.hello" (HelloParams) -> HelloResult;
    /// Liveness check.
    SystemPing = "system.ping" (NoParams) -> ();
    /// Spawn a new PTY session.
    SessionCreate = "session.create" (SessionCreateParams) -> SessionInfo;
    /// List sessions.
    SessionList = "session.list" (NoParams) -> Vec<SessionInfo>;
    /// Attach this connection to a session's output/input.
    SessionAttach = "session.attach" (SessionAttachParams) -> SessionAttachResult;
    /// Detach a channel.
    SessionDetach = "session.detach" (SessionDetachParams) -> ();
    /// Resize a session's terminal.
    SessionResize = "session.resize" (SessionResizeParams) -> ();
    /// Write text to a session (non-binary clients).
    SessionWrite = "session.write" (SessionWriteParams) -> ();
    /// Close a session (hang up its process).
    SessionClose = "session.close" (SessionCloseParams) -> ();
    /// Subscribe to event topics.
    Subscribe = "subscribe" (SubscribeParams) -> SubscribeResult;
    /// Unsubscribe from event topics.
    Unsubscribe = "unsubscribe" (SubscribeParams) -> SubscribeResult;
    /// Read a persisted UI value (`null` if unset).
    UiStateGet = "ui.state.get" (UiStateGetParams) -> Option<Value>;
    /// Persist a UI value.
    UiStateSet = "ui.state.set" (UiStateSetParams) -> ();
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn method_names_unique() {
        let mut seen = std::collections::HashSet::new();
        for m in METHODS {
            assert!(seen.insert(*m), "duplicate method {m}");
        }
        assert_eq!(METHODS.len(), 13);
    }

    #[test]
    fn no_params_accepts_absent_null_and_empty() {
        for p in [None, Some(Value::Null), Some(json!({}))] {
            assert_eq!(SystemPing::parse_params(p).unwrap(), NoParams {});
        }
    }

    #[test]
    fn invalid_params_reported() {
        let e = SessionAttach::parse_params(Some(json!({"nope": 1}))).unwrap_err();
        assert_eq!(e.error_code(), Some(ErrorCode::InvalidParams));
    }

    #[test]
    fn request_builder() {
        let r = SessionDetach::request(4, &SessionDetachParams { channel: 2 }).unwrap();
        assert_eq!(
            serde_json::to_value(r).unwrap(),
            json!({"jsonrpc":"2.0","id":4,"method":"session.detach","params":{"channel":2}})
        );
        assert_eq!(SystemPing::parse_result(Value::Null).unwrap(), ());
    }
}
