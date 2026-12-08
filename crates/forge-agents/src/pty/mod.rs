//! Generic PTY adapter (D-040).
//!
//! Runs any interactive CLI harness in an ordinary forge terminal session
//! (through [`PtyHost`], owned by the agent) so the user can watch and type
//! in it. Status is heuristic and best-effort, from the lossy output tap:
//!
//! - visible output within the last 1.5 s: `Working`;
//! - no visible output for 3 s: `Idle`;
//! - a per-preset prompt pattern at the end of the output: `WaitingApproval`
//!   (plus [`AgentEvent::AttentionRequested`]) or `WaitingInput`.
//!
//! Observations are debounced (300 ms). Output stays in the terminal: the
//! adapter emits no message chunks, only status, a short activity line, the
//! attention events and `Exited`. Prompts are typed as text + `\r`, and only
//! when the terminal is at its input (never into a dialog); cancel is the
//! preset's key (Esc for Claude Code and Codex, Ctrl-C otherwise); stop
//! closes the session. Forge never answers a prompt itself.
//!
//! The first prompt goes on the command line where the harness takes one
//! ([`InitialPromptMode::Argument`]); otherwise it is typed once the program
//! has shown output and gone quiet with no prompt rule matching, and dropped
//! with an attention item when the terminal shows a dialog or nothing.

mod actor;
pub mod monitor;
pub mod preset;

use std::sync::Arc;

use tokio::sync::mpsc;

pub use self::monitor::PtyTiming;
pub use self::preset::{InitialPromptMode, PresetId};
use crate::adapter::{
    Adapter, AgentError, AgentEvent, AgentHandle, Capabilities, LaunchSpec, PtyHost, SpawnSpec,
};
use crate::primer::{PRIMER_FILE, PrimerDelivery};

/// Command channel depth per agent.
const CMD_QUEUE: usize = 64;

/// Adapter for interactive CLI harnesses in a PTY.
#[derive(Debug, Clone, Copy)]
pub struct PtyAdapter {
    preset: PresetId,
    timing: PtyTiming,
}

impl PtyAdapter {
    /// Capabilities of every PTY agent: a live terminal and cancel (Ctrl-C);
    /// no structured updates, no structured permissions, no telemetry.
    pub fn base_capabilities() -> Capabilities {
        Capabilities {
            live_terminal: true,
            cancel: true,
            structured_updates: false,
            permissions: false,
            ..Capabilities::default()
        }
    }

    /// An adapter using `preset`'s prompt heuristics.
    pub fn new(preset: PresetId) -> Self {
        Self {
            preset,
            timing: PtyTiming::default(),
        }
    }

    /// The adapter for a registry harness id (unknown ids get the generic
    /// heuristics).
    pub fn for_harness(harness_id: &str) -> Self {
        Self::new(PresetId::for_harness(harness_id))
    }

    /// Overrides the heuristic timing (tests).
    pub fn with_timing(mut self, timing: PtyTiming) -> Self {
        self.timing = timing;
        self
    }

    /// The preset in use.
    pub fn preset(&self) -> PresetId {
        self.preset
    }
}

impl Adapter for PtyAdapter {
    fn capabilities(&self) -> Capabilities {
        Self::base_capabilities()
    }

    /// As a command-line argument when the preset takes one and the primer
    /// fits ([`preset::prompt_fits_argument`]); otherwise as a file. The
    /// `TypeWhenReady` path is never used for primers (D-062).
    fn primer_delivery(&self, primer: &str) -> PrimerDelivery {
        if self.preset.accepts_prompt_argument() && preset::prompt_fits_argument(primer) {
            PrimerDelivery::InitialPrompt
        } else {
            PrimerDelivery::File(PRIMER_FILE)
        }
    }

    fn launch(
        &self,
        spec: LaunchSpec,
        host: Arc<dyn PtyHost>,
        events: mpsc::Sender<AgentEvent>,
    ) -> Result<AgentHandle, AgentError> {
        let rt = tokio::runtime::Handle::try_current().map_err(|_| AgentError::NoRuntime)?;
        if !spec.cwd.is_absolute() {
            return Err(AgentError::InvalidSpec(format!(
                "cwd must be absolute: {}",
                spec.cwd.display()
            )));
        }
        if spec.program.as_os_str().is_empty() {
            return Err(AgentError::InvalidSpec("empty program".to_owned()));
        }
        let mut args = spec.args;
        let mut typed_prompt = spec.initial_prompt;
        let mut sent_as_arg = None;
        if self.preset.initial_prompt_mode() == InitialPromptMode::Argument
            && let Some(text) = typed_prompt.take_if(|t| preset::prompt_fits_argument(t))
        {
            // `--` so a prompt starting with `-` is not read as an option.
            args.push("--".into());
            args.push(text.clone().into());
            sent_as_arg = Some(text);
        }
        let tap = host.spawn(
            SpawnSpec {
                program: spec.program,
                args,
                env: spec.env,
                cwd: spec.cwd,
                size: None,
            },
            spec.agent_id,
        )?;
        let session_id = tap.session_id.clone();
        let (cmd_tx, cmd_rx) = mpsc::channel(CMD_QUEUE);
        rt.spawn(actor::run(
            tap,
            self.preset.preset(),
            self.timing,
            actor::FirstPrompt {
                typed: typed_prompt,
                sent_as_arg,
            },
            cmd_rx,
            events,
        ));
        Ok(AgentHandle {
            cmd: cmd_tx,
            session_id: Some(session_id),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::acp::AcpAdapter;

    #[test]
    fn primer_delivery_follows_the_preset() {
        let primer = "Forked from run r at step 8.\nContinue.";
        assert_eq!(
            PtyAdapter::for_harness("claude-cli").primer_delivery(primer),
            PrimerDelivery::InitialPrompt
        );
        // Too short for an argument (could be a subcommand): file.
        assert_eq!(
            PtyAdapter::for_harness("claude-cli").primer_delivery("update"),
            PrimerDelivery::File(PRIMER_FILE)
        );
        for id in ["codex-cli", "aider", "custom", "unknown"] {
            assert_eq!(
                PtyAdapter::for_harness(id).primer_delivery(primer),
                PrimerDelivery::File(PRIMER_FILE),
                "{id}"
            );
        }
        assert_eq!(
            AcpAdapter::new().primer_delivery(primer),
            PrimerDelivery::InitialPrompt
        );
    }
}
