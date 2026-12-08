//! ACP client adapter (D-012, D-037).
//!
//! All use of the `agent-client-protocol` crate stays inside this module. The
//! adapter spawns the stdio agent itself (own process group, piped stdio,
//! stderr in a ring buffer), speaks ACP v1 as a client that advertises no fs
//! and no terminal capabilities, and maps everything to [`AgentEvent`]s.

mod actor;
mod map;
mod process;

use std::sync::Arc;

use tokio::sync::mpsc;

use crate::adapter::{
    Adapter, AgentError, AgentEvent, AgentHandle, Capabilities, LaunchSpec, PtyHost,
};

/// Command channel depth per agent.
const CMD_QUEUE: usize = 64;

/// Adapter for any harness that speaks ACP over stdio.
#[derive(Debug, Clone)]
pub struct AcpAdapter {
    caps: Capabilities,
}

impl AcpAdapter {
    /// Capabilities every ACP v1 harness has through this adapter.
    pub fn base_capabilities() -> Capabilities {
        Capabilities {
            acp: true,
            permissions: true,
            structured_updates: true,
            cancel: true,
            ..Capabilities::default()
        }
    }

    /// An adapter with [`AcpAdapter::base_capabilities`].
    pub fn new() -> Self {
        Self::with_capabilities(Self::base_capabilities())
    }

    /// An adapter advertising `caps` (the registry knows per-harness extras,
    /// such as usage reports from the Demo agent).
    pub fn with_capabilities(caps: Capabilities) -> Self {
        Self { caps }
    }
}

impl Default for AcpAdapter {
    fn default() -> Self {
        Self::new()
    }
}

impl Adapter for AcpAdapter {
    fn capabilities(&self) -> Capabilities {
        self.caps
    }

    fn launch(
        &self,
        spec: LaunchSpec,
        _host: Arc<dyn PtyHost>,
        events: mpsc::Sender<AgentEvent>,
    ) -> Result<AgentHandle, AgentError> {
        let rt = tokio::runtime::Handle::try_current().map_err(|_| AgentError::NoRuntime)?;
        let _guard = rt.enter();
        let proc = process::spawn(&spec, events.clone())?;
        let (cmd_tx, cmd_rx) = mpsc::channel(CMD_QUEUE);
        rt.spawn(actor::run(spec, proc, cmd_rx, events));
        Ok(AgentHandle {
            cmd: cmd_tx,
            session_id: None,
        })
    }
}
