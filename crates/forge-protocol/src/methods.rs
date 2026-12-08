//! The method table: every JSON-RPC method with its parameter and result types.
//!
//! Each method is a marker type implementing [`Method`]. [`METHODS`] is the
//! allowlist of method names (mirrored into the generated TypeScript).

use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::Value;

use crate::agent::{
    AgentCancelParams, AgentCreateParams, AgentGetParams, AgentGetResult, AgentHarnessesParams,
    AgentInfo, AgentPromptParams, AgentRemoveParams, AgentStopParams, HarnessInfo,
};
use crate::event::{SubscribeParams, SubscribeResult};
use crate::inbox::{InboxItem, InboxRespondParams};
use crate::recorder::{
    BlameResult, GcReport, RecorderBlameParams, RecorderDiffResult, RecorderExportParams,
    RecorderExportResult, RecorderForkParams, RecorderForkResult, RecorderGcParams,
    RecorderRewindConfirmParams, RecorderRewindParams, RecorderRunsParams, RecorderStepDiffParams,
    RecorderStepParams, RecorderStepsParams, RecorderStepsResult, RewindPreview, RewindResult,
    RunInfo, StepInfo,
};
use crate::rpc::{ErrorCode, RequestId, RpcError, RpcRequest};
use crate::session::{
    SessionAttachParams, SessionAttachResult, SessionCloseParams, SessionCreateParams,
    SessionDetachParams, SessionInfo, SessionResizeParams, SessionWriteParams,
};
use crate::system::{HelloParams, HelloResult, NoParams};
use crate::ui::{UiStateGetParams, UiStateSetParams};
use crate::workspace::{
    Project, ProjectAddParams, ProjectRemoveParams, RepoDetection, WorkspaceDetectParams,
    WorkspaceDiffParams, WorktreeCreateParams, WorktreeDiff, WorktreeEntry, WorktreeListParams,
    WorktreeRemoveParams,
};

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

/// Visits the named (exported) types reachable from a type expression.
/// Wrappers such as `Vec<T>` / `Option<T>` / `()` have no file of their own;
/// ts-rs reports their element type as a *generic*, not a dependency, so both
/// are followed until a named type is reached.
#[cfg(feature = "ts")]
struct NamedTypes<'a> {
    cfg: &'a ts_rs::Config,
    /// Collect `(name, path)` of each named type and its dependencies.
    deps: Option<&'a mut Vec<(String, String)>>,
    /// Export each named type (with its dependencies).
    export: bool,
    err: Option<ts_rs::ExportError>,
    /// Types already visited (some ts-rs impls list themselves as a generic).
    seen: std::collections::HashSet<std::any::TypeId>,
}

#[cfg(feature = "ts")]
impl NamedTypes<'_> {
    fn push(&mut self, name: String, path: std::path::PathBuf) {
        if let Some(out) = self.deps.as_deref_mut() {
            let path = path.with_extension("").to_string_lossy().replace('\\', "/");
            if !out.iter().any(|(n, _)| *n == name) {
                out.push((name, path));
            }
        }
    }
}

#[cfg(feature = "ts")]
impl ts_rs::TypeVisitor for NamedTypes<'_> {
    fn visit<U: ts_rs::TS + 'static + ?Sized>(&mut self) {
        if !self.seen.insert(std::any::TypeId::of::<U>()) {
            return;
        }
        match U::output_path() {
            Some(path) => {
                self.push(U::ident(self.cfg), path);
                for d in U::dependencies(self.cfg) {
                    self.push(d.ts_name, d.output_path);
                }
                if self.export && self.err.is_none() {
                    self.err = U::export_all(self.cfg).err();
                }
            }
            None => {
                U::visit_dependencies(self);
                U::visit_generics(self);
            }
        }
    }
}

#[cfg(feature = "ts")]
fn ts_deps<T: ts_rs::TS + 'static + ?Sized>(cfg: &ts_rs::Config, out: &mut Vec<(String, String)>) {
    use ts_rs::TypeVisitor;
    NamedTypes {
        cfg,
        deps: Some(out),
        export: false,
        err: None,
        seen: Default::default(),
    }
    .visit::<T>();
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

/// Export every named type reachable from `T` (itself when named, else the
/// element types of wrappers such as `Vec<T>` / `Option<T>`), with their
/// dependencies.
#[cfg(feature = "ts")]
fn export_if_named<T: ts_rs::TS + 'static + ?Sized>(
    cfg: &ts_rs::Config,
) -> Result<(), ts_rs::ExportError> {
    use ts_rs::TypeVisitor;
    let mut v = NamedTypes {
        cfg,
        deps: None,
        export: true,
        err: None,
        seen: Default::default(),
    };
    v.visit::<T>();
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
    /// Known harnesses and whether each can be launched.
    AgentHarnesses = "agent.harnesses" (AgentHarnessesParams) -> Vec<HarnessInfo>;
    /// Launch a new agent. Fails with `HarnessUnavailable`, `GitError`,
    /// `LimitExceeded` or `SpawnFailed`.
    AgentCreate = "agent.create" (AgentCreateParams) -> AgentInfo;
    /// List agents.
    AgentList = "agent.list" (NoParams) -> Vec<AgentInfo>;
    /// One agent with its retained transcript.
    AgentGet = "agent.get" (AgentGetParams) -> AgentGetResult;
    /// Send a prompt (starts a turn). Fails with `InvalidAgentState` when the
    /// agent cannot take one now.
    AgentPrompt = "agent.prompt" (AgentPromptParams) -> ();
    /// Cancel the current turn; its pending inbox items resolve as cancelled.
    AgentCancel = "agent.cancel" (AgentCancelParams) -> ();
    /// Stop the agent's process; the agent stays listed (status `done`).
    AgentStop = "agent.stop" (AgentStopParams) -> ();
    /// Forget an agent (stopping it first).
    AgentRemove = "agent.remove" (AgentRemoveParams) -> ();
    /// Pending inbox items, oldest `blockedSince` first.
    InboxList = "inbox.list" (NoParams) -> Vec<InboxItem>;
    /// Answer a permission item.
    InboxRespond = "inbox.respond" (InboxRespondParams) -> ();
    /// Whether a directory is inside a git repository (and which project).
    WorkspaceDetect = "workspace.detect" (WorkspaceDetectParams) -> RepoDetection;
    /// Projects, in the order they were added.
    WorkspaceProjectsList = "workspace.projects.list" (NoParams) -> Vec<Project>;
    /// Add the repository containing a directory (idempotent). Fails with
    /// `NotARepository`.
    WorkspaceProjectsAdd = "workspace.projects.add" (ProjectAddParams) -> Project;
    /// Forget a project; nothing is deleted on disk. Fails with
    /// `ProjectNotFound`.
    WorkspaceProjectsRemove = "workspace.projects.remove" (ProjectRemoveParams) -> ();
    /// Worktrees of one or every project. Fails with `ProjectNotFound`.
    WorkspaceWorktreesList = "workspace.worktrees.list" (WorktreeListParams) -> Vec<WorktreeEntry>;
    /// Start creating a worktree on a new branch; returns the `creating`
    /// entry at once. Fails with `ProjectNotFound`, `InvalidParams` (bad
    /// branch or base), `GitError` or `LimitExceeded`.
    WorkspaceWorktreesCreate = "workspace.worktrees.create" (WorktreeCreateParams) -> WorktreeEntry;
    /// Remove a Forge-created worktree (or dismiss a failed one). Fails with
    /// `WorktreeNotFound`, `WorktreeBusy`, `InvalidParams` (main or
    /// unmanaged worktree) or `GitError` (dirty, unless `force`).
    WorkspaceWorktreesRemove = "workspace.worktrees.remove" (WorktreeRemoveParams) -> ();
    /// Read-only diff of a worktree against the merge base with its base.
    /// Fails with `WorktreeNotFound`, `InvalidParams` (bad base) or
    /// `GitError`.
    WorkspaceDiff = "workspace.diff" (WorkspaceDiffParams) -> WorktreeDiff;
    /// Recorded runs, newest first.
    RecorderRuns = "recorder.runs" (RecorderRunsParams) -> Vec<RunInfo>;
    /// One page of a run's steps (text cut for listing). Fails with
    /// `RunNotFound`.
    RecorderSteps = "recorder.steps" (RecorderStepsParams) -> RecorderStepsResult;
    /// One step in full. Fails with `RunNotFound` or `StepNotFound`.
    RecorderStep = "recorder.step" (RecorderStepParams) -> StepInfo;
    /// Diff of a step's snapshot against the previous one or the current
    /// work tree. Fails with `RunNotFound`, `StepNotFound`,
    /// `SnapshotUnavailable` or `RecorderError`.
    RecorderStepDiff = "recorder.stepDiff" (RecorderStepDiffParams) -> RecorderDiffResult;
    /// What rewinding to a step would change, with the token to confirm it.
    /// Fails like `recorder.stepDiff`.
    RecorderRewindPreview = "recorder.rewindPreview" (RecorderRewindParams) -> RewindPreview;
    /// Restore the work tree to a step (a safety snapshot is taken first).
    /// Fails with `RewindConflict` (tree changed since the preview),
    /// `InvalidAgentState` (an agent is working there) or like
    /// `recorder.stepDiff`.
    RecorderRewind = "recorder.rewind" (RecorderRewindConfirmParams) -> RewindResult;
    /// Start a new agent from a step's state (new worktree in a repository).
    /// Fails like `recorder.stepDiff` and `agent.create`.
    RecorderFork = "recorder.fork" (RecorderForkParams) -> RecorderForkResult;
    /// Which recorded step wrote each line of a file. Fails with
    /// `InvalidParams` (path outside `dir`) or `RecorderError`.
    RecorderBlame = "recorder.blame" (RecorderBlameParams) -> BlameResult;
    /// Write a run (steps and per-snapshot patches) as JSONL. Fails with
    /// `RunNotFound`, `InvalidParams` (bad `dest`) or `RecorderError`.
    RecorderExport = "recorder.export" (RecorderExportParams) -> RecorderExportResult;
    /// Prune old runs and snapshots past the storage cap.
    RecorderGc = "recorder.gc" (RecorderGcParams) -> GcReport;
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
        assert_eq!(METHODS.len(), 41);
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
