//! The per-agent PTY actor: watches the output tap, writes prompts, stops.

use std::sync::Arc;
use std::time::Instant;

use forge_protocol::agent::{AgentStatus, AgentUpdate};
use tokio::sync::{broadcast, mpsc};

use super::monitor::{Monitor, Observed, PtyTiming};
use super::preset::{self, Preset, PromptKind};
use crate::adapter::{AgentCommand, AgentEvent, ExitInfo, PtyControl, PtyExit, PtyTap};
use crate::outbox::{self, Outbox};
use crate::status::{self, Transition};

const PASTE_START: &[u8] = b"\x1b[200~";
const PASTE_END: &[u8] = b"\x1b[201~";
/// Chars of a dropped prompt quoted in its attention item.
const DROPPED_QUOTE_MAX: usize = 200;

/// How the first prompt reaches the harness.
#[derive(Debug, Default)]
pub(crate) struct FirstPrompt {
    /// To type once the terminal is at its input.
    pub(crate) typed: Option<String>,
    /// Already passed on the command line (echoed as a user message).
    pub(crate) sent_as_arg: Option<String>,
}

/// What the current attention item is about.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Attention {
    None,
    /// A prompt rule matched (title, excerpt); cleared when it is gone.
    Dialog(String, String),
    /// A prompt was not typed; stays until a prompt is typed, a dialog
    /// replaces it, or the agent exits.
    Dropped,
}

struct Actor {
    outbox: Outbox,
    control: Arc<dyn PtyControl>,
    timing: PtyTiming,
    monitor: Monitor,
    status: AgentStatus,
    activity: Option<String>,
    last_activity_emit: Instant,
    attention: Attention,
    queued_prompt: Option<String>,
    stop_deadline: Option<Instant>,
    cancel: &'static [u8],
}

/// Runs one PTY agent until its session ends. Always ends with
/// [`AgentEvent::Exited`].
pub(crate) async fn run(
    tap: PtyTap,
    preset: &'static Preset,
    timing: PtyTiming,
    first: FirstPrompt,
    mut cmd_rx: mpsc::Receiver<AgentCommand>,
    events: mpsc::Sender<AgentEvent>,
) {
    let PtyTap {
        mut output,
        control,
        exit,
        ..
    } = tap;
    let now = Instant::now();
    let mut actor = Actor {
        outbox: Outbox::new(events),
        control,
        timing,
        monitor: Monitor::new(preset, timing, now),
        status: AgentStatus::Starting,
        activity: None,
        last_activity_emit: now,
        attention: Attention::None,
        queued_prompt: first.typed,
        stop_deadline: None,
        cancel: preset.id().cancel_sequence(),
    };
    actor.emit(AgentEvent::Status(AgentStatus::Starting, None));
    if let Some(text) = first.sent_as_arg {
        actor.emit(AgentEvent::Update(AgentUpdate::UserMessage { text }));
    }

    let mut tick = tokio::time::interval(timing.tick);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut cmds_open = true;
    let error = loop {
        tokio::select! {
            biased;
            // Commands and ticks first: a flood of output must not starve them.
            cmd = cmd_rx.recv(), if cmds_open => match cmd {
                Some(cmd) => actor.command(cmd).await,
                None => {
                    // Handle dropped: nobody can stop us later, so stop now.
                    cmds_open = false;
                    actor.stop();
                }
            },
            // Never await a send here: a full event channel must not stop
            // commands (the daemon may be blocked sending one).
            () = actor.outbox.flush(), if actor.outbox.has_backlog() => {}
            _ = tick.tick() => {
                let now = Instant::now();
                if actor.stop_deadline.is_some_and(|d| now >= d) {
                    break Some("terminal session did not end after stop".to_owned());
                }
                actor.evaluate(now).await;
            }
            out = output.recv(), if actor.outbox.backlog() < outbox::SOFT_CAP => match out {
                Ok(bytes) => actor.monitor.feed(&bytes, Instant::now()),
                Err(broadcast::error::RecvError::Lagged(n)) => {
                    tracing::debug!("pty agent: output tap lagged by {n} chunks");
                    actor.monitor.note_lost(Instant::now());
                }
                Err(broadcast::error::RecvError::Closed) => break None,
            },
        }
    };
    let status = if error.is_some() {
        None
    } else {
        // Output closes when the process is gone; the status follows once
        // the host has reaped it.
        match tokio::time::timeout(timing.exit_wait, exit).await {
            Ok(Ok(x)) => Some(x),
            Ok(Err(_)) | Err(_) => None,
        }
    };
    actor.finish(error, status).await;
    // Nothing reads commands any more: refuse new ones (and wake blocked
    // senders) before waiting for room for the last events.
    cmd_rx.close();
    actor.outbox.drain().await;
}

impl Actor {
    /// Sends without waiting; queued while the channel is full.
    fn emit(&mut self, ev: AgentEvent) {
        self.outbox.push(ev);
    }

    /// Applies `ts` in order and emits one status event for the result (no
    /// intermediate statuses, so `Starting -> Ready -> WaitingApproval` never
    /// shows a transient `Idle`). Refused steps are skipped.
    async fn step(&mut self, ts: &[Transition]) {
        let mut s = self.status;
        for &t in ts {
            match status::next(s, t) {
                Ok(n) => s = n,
                Err(e) => tracing::debug!("pty agent: {e}"),
            }
        }
        if s != self.status {
            self.status = s;
            self.last_activity_emit = Instant::now();
            self.emit(AgentEvent::Status(s, self.activity.clone()));
        }
    }

    async fn command(&mut self, cmd: AgentCommand) {
        if self.stop_deadline.is_some() {
            return;
        }
        match cmd {
            AgentCommand::Prompt(text) => self.prompt(text).await,
            AgentCommand::Cancel => self.write(self.cancel),
            AgentCommand::Stop { .. } => self.stop(),
            AgentCommand::RespondPermission { req, .. } => {
                // Terminal agents never raise structured requests, and Forge
                // never types answers into the terminal (D-040).
                tracing::debug!("pty agent: ignoring answer to unknown request {req:?}");
            }
        }
    }

    fn write(&self, data: &[u8]) {
        if let Err(e) = self.control.write(data) {
            tracing::warn!("pty agent: write failed: {e}");
        }
    }

    /// Types the prompt, then `\r` after a short delay so TUIs that detect
    /// pastes by input speed still see Enter as a key press. Multi-line text
    /// is wrapped in bracketed-paste markers when the program enabled them.
    ///
    /// Only types when the terminal is at its input: while starting the
    /// prompt waits for [`Observed::Quiet`]; while a dialog or input prompt
    /// is shown it is dropped with an attention item (Forge never types into
    /// a dialog: the text could answer it).
    async fn prompt(&mut self, text: String) {
        match self.status {
            AgentStatus::Starting => {
                if self.queued_prompt.is_some() {
                    tracing::warn!("pty agent: prompt dropped, one is already queued");
                } else {
                    self.queued_prompt = Some(text);
                }
                return;
            }
            AgentStatus::WaitingApproval | AgentStatus::WaitingInput => {
                self.drop_prompt(&text, "the terminal is waiting for an answer");
                return;
            }
            _ => {}
        }
        let multi_line = text.contains('\n');
        if multi_line && self.monitor.bracketed_paste() {
            let mut data = Vec::with_capacity(text.len() + 12);
            data.extend_from_slice(PASTE_START);
            data.extend_from_slice(text.as_bytes());
            data.extend_from_slice(PASTE_END);
            self.write(&data);
        } else {
            self.write(text.as_bytes());
        }
        tokio::time::sleep(self.timing.submit_delay).await;
        self.write(b"\r");
        self.monitor.note_prompt(Instant::now());
        self.emit(AgentEvent::Update(AgentUpdate::UserMessage { text }));
        if self.attention == Attention::Dropped {
            self.attention = Attention::None;
            self.emit(AgentEvent::AttentionCleared);
        }
        let t = if self.status == AgentStatus::Working {
            Transition::Activity
        } else {
            Transition::PromptSent
        };
        self.step(&[t]).await;
    }

    /// Drops a prompt that cannot be typed safely and tells the user with an
    /// attention item. A shown dialog keeps its item, retitled.
    fn drop_prompt(&mut self, text: &str, why: &str) {
        tracing::info!("pty agent: prompt not typed: {why}");
        let quoted = preset::truncate(text, DROPPED_QUOTE_MAX);
        let (title, screen) = match &self.attention {
            Attention::Dialog(title, excerpt) => {
                (format!("Prompt not sent: {title}"), excerpt.clone())
            }
            _ => ("Prompt not sent".to_owned(), self.monitor.excerpt()),
        };
        let excerpt = format!(
            "Forge did not type this prompt because {why}; type it in the terminal \
             when it is ready:\n{quoted}\n\n{screen}"
        );
        if !matches!(self.attention, Attention::Dialog(..)) {
            self.attention = Attention::Dropped;
        }
        self.emit(AgentEvent::AttentionRequested {
            title: preset::truncate(&title, 120),
            excerpt,
        });
    }

    fn stop(&mut self) {
        if self.stop_deadline.is_some() {
            return;
        }
        // Nothing is written: the host closes the session and escalates.
        if let Err(e) = self.control.close() {
            tracing::warn!("pty agent: close failed: {e}");
        }
        self.stop_deadline = Some(Instant::now() + self.timing.stop_wait);
    }

    /// Raises (`Some((title, excerpt))`) or clears (`None`) the dialog
    /// attention item. Clearing leaves a dropped-prompt item in place.
    fn set_attention(&mut self, on: Option<(String, String)>) {
        match on {
            Some((title, excerpt)) => {
                self.attention = Attention::Dialog(title.clone(), excerpt.clone());
                self.emit(AgentEvent::AttentionRequested { title, excerpt });
            }
            None if matches!(self.attention, Attention::Dialog(..)) => {
                self.attention = Attention::None;
                self.emit(AgentEvent::AttentionCleared);
            }
            None => {}
        }
    }

    async fn evaluate(&mut self, now: Instant) {
        if self.stop_deadline.is_some() {
            return;
        }
        if let Some(obs) = self.monitor.poll(now) {
            self.apply(obs).await;
        }
        self.refresh_activity(now).await;
    }

    async fn apply(&mut self, obs: Observed) {
        use AgentStatus as S;
        use Transition as T;
        let starting = self.status == S::Starting;
        let in_approval = self.status == S::WaitingApproval;
        match obs {
            Observed::Busy => {
                self.set_attention(None);
                let t = if in_approval {
                    T::PermissionResolved
                } else {
                    T::Activity
                };
                self.step(&[t]).await;
            }
            Observed::Quiet => {
                self.set_attention(None);
                let t = if starting { T::Ready } else { T::TurnEnded };
                self.step(&[t]).await;
                if self.status == S::Idle
                    && let Some(text) = self.queued_prompt.take()
                {
                    // Quiet means no prompt rule matches the screen; typing
                    // also needs proof the program drew something.
                    if self.monitor.seen_output() {
                        self.prompt(text).await;
                    } else {
                        self.drop_prompt(&text, "the terminal showed no output");
                    }
                }
            }
            Observed::Prompt(d) => {
                let mut ts = Vec::with_capacity(3);
                if starting {
                    ts.push(T::Ready);
                }
                let queued = self.queued_prompt.take();
                match d.kind {
                    PromptKind::Approval => {
                        if let Some(text) = &queued {
                            // One item: the dialog, retitled.
                            self.attention = Attention::Dialog(d.title, d.excerpt);
                            self.drop_prompt(text, "the terminal showed a dialog");
                        } else {
                            self.set_attention(Some((d.title, d.excerpt)));
                        }
                        ts.push(T::PermissionRequested);
                    }
                    PromptKind::Input => {
                        self.set_attention(None);
                        if let Some(text) = &queued {
                            self.drop_prompt(text, "the terminal asked for input");
                        }
                        if in_approval {
                            ts.push(T::PermissionResolved);
                        }
                        ts.push(T::InputRequested);
                    }
                }
                self.step(&ts).await;
            }
        }
    }

    /// Re-sends the status with the last output line as activity text, at
    /// most once per `activity_every`.
    async fn refresh_activity(&mut self, now: Instant) {
        if status::is_terminal(self.status)
            || now.saturating_duration_since(self.last_activity_emit) < self.timing.activity_every
        {
            return;
        }
        let line = self.monitor.activity();
        if line.is_some() && line != self.activity {
            self.activity = line;
            self.last_activity_emit = now;
            self.emit(AgentEvent::Status(self.status, self.activity.clone()));
        }
    }

    async fn finish(&mut self, error: Option<String>, exit: Option<PtyExit>) {
        if self.attention != Attention::None {
            self.attention = Attention::None;
            self.emit(AgentEvent::AttentionCleared);
        }
        let stopped = self.stop_deadline.is_some();
        let code = exit.and_then(|x| x.code);
        let signal = exit.and_then(|x| x.signal);
        let error = if stopped {
            error
        } else {
            match (code, signal) {
                (_, Some(s)) => Some(format!("exited with signal {s}")),
                (Some(c), None) if c != 0 => Some(format!("exited with code {c}")),
                // Clean exit, or unknown status (reported as clean).
                _ => error,
            }
        };
        if stopped {
            self.step(&[Transition::Stopped]).await;
        } else {
            let clean = error.is_none();
            if !clean {
                self.activity = error.clone();
            }
            // Emit the error text with the status even when the status
            // itself does not change.
            let before = self.status;
            self.step(&[Transition::Exited { clean }]).await;
            if !clean && self.status == before {
                self.emit(AgentEvent::Status(self.status, self.activity.clone()));
            }
        }
        self.emit(AgentEvent::Exited(ExitInfo {
            code,
            signal,
            stopped,
            error,
            stderr_tail: String::new(),
        }));
    }
}
