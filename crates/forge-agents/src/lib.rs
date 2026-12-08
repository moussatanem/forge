//! `forge-agents`: the harness-neutral agent interface and its adapters.
//!
//! - [`adapter`]: the [`Adapter`] trait, commands, events and launch specs.
//! - [`status`]: the agent status state machine.
//! - [`acp`]: the ACP client adapter (all `agent-client-protocol` use lives there).
//! - [`pty`]: the generic PTY adapter for interactive CLI harnesses.
//! - [`registry`]: the harness table, launch planning and [`Registry`].
//! - [`detect`]: installed-harness detection with a cache.
//! - [`primer`]: how context reaches a new agent before its first turn.

pub mod acp;
pub mod adapter;
pub mod detect;
mod outbox;
pub mod primer;
mod procgroup;
pub mod pty;
pub mod registry;
pub mod status;

pub use acp::AcpAdapter;
pub use adapter::{
    Adapter, AgentCommand, AgentError, AgentEvent, AgentHandle, ExitInfo, LaunchSpec, NoPtyHost,
    PermReqId, PermissionPayload, PermissionToolCall, PtyControl, PtyExit, PtyHost, PtyTap,
    SpawnSpec,
};
pub use detect::{DetectConfig, Detector, Snapshot};
pub use primer::{PRIMER_FILE, PrimerDelivery, write_primer_file};
pub use pty::{PresetId, PtyAdapter, PtyTiming};
pub use registry::{HarnessUnavailable, LaunchPlan, Registry, ResolveOptions, ResolvedHarness};
pub use status::{InvalidTransition, Transition};

/// Name of this crate, used in diagnostics.
pub const CRATE_NAME: &str = env!("CARGO_PKG_NAME");
