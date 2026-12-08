//! The per-agent ACP actor: handshake, prompt turns, permissions, stop.

use std::collections::BTreeMap;
use std::future::Future;
use std::pin::Pin;
use std::time::Duration;

use agent_client_protocol::schema::ProtocolVersion;
use agent_client_protocol::v1::schema::{
    CancelNotification, ClientCapabilities, ContentBlock, Implementation, InitializeRequest,
    NewSessionRequest, PromptRequest, PromptResponse, RequestPermissionOutcome,
    RequestPermissionRequest, RequestPermissionResponse, SelectedPermissionOutcome,
    SessionId as AcpSessionId, SessionNotification, SessionUpdate, StopReason,
};
use agent_client_protocol::v1::{ConnectionTo, Responder};
use agent_client_protocol::{Agent, ByteStreams, Client};
use forge_protocol::agent::{AgentStatus, AgentUpdate};
use tokio::sync::mpsc;
use tokio_util::compat::{TokioAsyncReadCompatExt, TokioAsyncWriteCompatExt};

use super::map;
use super::process::{self, AgentProcess};
use crate::adapter::{AgentCommand, AgentEvent, ExitInfo, LaunchSpec, PermReqId};
use crate::outbox::{self, Outbox};
use crate::status::{self, Transition};

/// Max time for `initialize` + `session/new`.
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(30);
/// Time the agent gets to exit after stdin closes, before SIGTERM.
const STOP_GRACE: Duration = Duration::from_secs(2);
/// Inbound message queue between the ACP dispatch loop and the actor.
const INBOUND_QUEUE: usize = 256;

type TurnFuture =
    Pin<Box<dyn Future<Output = Result<PromptResponse, agent_client_protocol::Error>> + Send>>;

/// Messages from the connection's handlers to the actor loop.
enum Inbound {
    Update(SessionUpdate),
    Permission(
        RequestPermissionRequest,
        Responder<RequestPermissionResponse>,
    ),
}

/// Why the connection part of the actor ended.
#[derive(Debug)]
enum End {
    /// User stop (or the command channel closed).
    Stop { force: bool },
    /// The agent closed its stdout (exited or crashed).
    Closed,
    /// Handshake or transport failure.
    Failed(String),
}

struct Pending {
    responder: Responder<RequestPermissionResponse>,
    option_ids: Vec<String>,
}

struct Actor {
    outbox: Outbox,
    cmd_rx: mpsc::Receiver<AgentCommand>,
    in_rx: mpsc::Receiver<Inbound>,
    in_closed: bool,
    status: AgentStatus,
    activity: Option<String>,
    pending: BTreeMap<PermReqId, Pending>,
    next_perm: u64,
    turn_active: bool,
    queued_prompt: Option<String>,
    last_error: Option<String>,
}

/// Runs one ACP agent until it exits. Always ends with [`AgentEvent::Exited`].
pub(crate) async fn run(
    spec: LaunchSpec,
    mut proc: AgentProcess,
    cmd_rx: mpsc::Receiver<AgentCommand>,
    events: mpsc::Sender<AgentEvent>,
) {
    let (in_tx, in_rx) = mpsc::channel(INBOUND_QUEUE);
    let mut actor = Actor {
        outbox: Outbox::new(events),
        cmd_rx,
        in_rx,
        in_closed: false,
        status: AgentStatus::Starting,
        activity: None,
        pending: BTreeMap::new(),
        next_perm: 1,
        turn_active: false,
        queued_prompt: spec.initial_prompt.clone(),
        last_error: None,
    };
    actor.emit(AgentEvent::Status(AgentStatus::Starting, None));

    let end = match proc.stdio.take() {
        None => End::Failed("agent stdio missing".to_owned()),
        Some((stdin, stdout)) => {
            let transport = ByteStreams::new(stdin.compat_write(), stdout.compat());
            let tx_update = in_tx.clone();
            let tx_perm = in_tx;
            let result = Client
                .v1()
                .name("forge")
                .on_receive_notification(
                    async move |n: SessionNotification, _cx| {
                        // A closed queue means the actor is shutting down.
                        let _ = tx_update.send(Inbound::Update(n.update)).await;
                        Ok(())
                    },
                    agent_client_protocol::on_receive_notification!(),
                )
                .on_receive_request(
                    async move |req: RequestPermissionRequest, responder, _cx| match tx_perm
                        .send(Inbound::Permission(req, responder))
                        .await
                    {
                        Ok(()) => Ok(()),
                        Err(mpsc::error::SendError(Inbound::Permission(_, responder))) => responder
                            .respond(RequestPermissionResponse::new(
                                RequestPermissionOutcome::Cancelled,
                            )),
                        Err(_) => Ok(()),
                    },
                    agent_client_protocol::on_receive_request!(),
                )
                .connect_with(transport, async |cx: ConnectionTo<Agent>| {
                    Ok(actor.drive(&cx, &spec).await)
                })
                .await;
            // The connection (and with it the child's stdin) is closed here.
            match result {
                Ok(end) => end,
                Err(e) => End::Failed(format!("ACP connection failed: {e}")),
            }
        }
    };
    actor.finish(end, &mut proc).await;
}

impl Actor {
    /// Sends an event without waiting: queued when the channel is full and
    /// flushed by the loops, so commands keep flowing (see [`Outbox`]).
    fn emit(&mut self, ev: AgentEvent) {
        self.outbox.push(ev);
    }

    /// `true` while the actor may read more traffic from the harness: the
    /// inbound queue is open and the event backlog is below the soft cap.
    fn can_read_inbound(&self) -> bool {
        !self.in_closed && self.outbox.backlog() < outbox::SOFT_CAP
    }

    async fn transition(&mut self, t: Transition, activity: Option<String>) {
        match status::next(self.status, t) {
            Ok(s) => {
                if s != self.status || activity != self.activity {
                    self.status = s;
                    self.activity = activity.clone();
                    self.emit(AgentEvent::Status(s, activity));
                }
            }
            Err(e) => tracing::debug!("acp agent: {e}"),
        }
    }

    async fn fail(&mut self, msg: String) {
        tracing::warn!("acp agent failed: {msg}");
        self.last_error = Some(msg.clone());
        self.transition(Transition::Failed, Some(msg)).await;
    }

    /// Awaits a handshake step while still honouring stop and draining
    /// inbound traffic (so a chatty agent cannot block the dispatch loop).
    async fn setup_step<T>(
        &mut self,
        cx: &ConnectionTo<Agent>,
        what: &str,
        fut: impl Future<Output = Result<T, agent_client_protocol::Error>>,
    ) -> Result<T, End> {
        let fut = tokio::time::timeout(HANDSHAKE_TIMEOUT, fut);
        tokio::pin!(fut);
        loop {
            tokio::select! {
                r = &mut fut => {
                    return match r {
                        Ok(Ok(v)) => Ok(v),
                        // An agent that exits before the handshake completes is
                        // an error even with exit code 0: it never became ready.
                        Ok(Err(e)) if cx.is_incoming_closed() => {
                            tracing::debug!("acp {what}: {e}");
                            Err(End::Failed(format!("agent exited during ACP {what}")))
                        }
                        Ok(Err(e)) => Err(End::Failed(format!("ACP {what} failed: {e}"))),
                        Err(_) => Err(End::Failed(format!("ACP {what} timed out"))),
                    };
                }
                () = self.outbox.flush(), if self.outbox.has_backlog() => {}
                inb = self.in_rx.recv(), if self.can_read_inbound() => match inb {
                    Some(i) => self.on_inbound(i).await,
                    None => self.in_closed = true,
                },
                cmd = self.cmd_rx.recv() => match cmd {
                    None => return Err(End::Stop { force: false }),
                    Some(AgentCommand::Stop { force }) => return Err(End::Stop { force }),
                    Some(AgentCommand::Prompt(t)) => {
                        if self.queued_prompt.is_none() {
                            self.queued_prompt = Some(t);
                        } else {
                            tracing::warn!("acp agent: prompt dropped while starting");
                        }
                    }
                    Some(other) => tracing::debug!("acp agent: ignoring {other:?} while starting"),
                },
                () = cx.incoming_closed() => {
                    return Err(End::Failed(format!("agent exited during ACP {what}")));
                }
            }
        }
    }

    async fn drive(&mut self, cx: &ConnectionTo<Agent>, spec: &LaunchSpec) -> End {
        let init = InitializeRequest::new(ProtocolVersion::V1)
            // D-037: no fs, no terminal until those features exist.
            .client_capabilities(ClientCapabilities::new())
            .client_info(Implementation::new("forge", env!("CARGO_PKG_VERSION")));
        if let Err(end) = self
            .setup_step(cx, "initialize", cx.send_request(init).block_task())
            .await
        {
            return end;
        }
        let new = NewSessionRequest::new(spec.cwd.clone());
        let session_id = match self
            .setup_step(cx, "session/new", cx.send_request(new).block_task())
            .await
        {
            Ok(r) => r.session_id,
            Err(end) => return end,
        };
        self.transition(Transition::Ready, None).await;

        let mut turn: Option<TurnFuture> = None;
        if let Some(text) = self.queued_prompt.take() {
            turn = Some(self.start_turn(cx, &session_id, text).await);
        }
        loop {
            tokio::select! {
                biased;
                // Commands first: a chatty harness must not starve them.
                cmd = self.cmd_rx.recv() => match cmd {
                    None => return self.end_stop(cx, &session_id, false).await,
                    Some(AgentCommand::Stop { force }) => {
                        return self.end_stop(cx, &session_id, force).await;
                    }
                    Some(AgentCommand::Prompt(text)) => {
                        if turn.is_some() {
                            tracing::warn!("acp agent: prompt ignored, a turn is running");
                        } else {
                            turn = Some(self.start_turn(cx, &session_id, text).await);
                        }
                    }
                    Some(AgentCommand::Cancel) => {
                        if turn.is_some() {
                            self.cancel(cx, &session_id).await;
                        }
                    }
                    Some(AgentCommand::RespondPermission { req, option_id }) => {
                        self.respond(req, option_id).await;
                    }
                },
                () = self.outbox.flush(), if self.outbox.has_backlog() => {}
                inb = self.in_rx.recv(), if self.can_read_inbound() => match inb {
                    Some(i) => self.on_inbound(i).await,
                    None => self.in_closed = true,
                },
                res = async {
                    match turn.as_mut() {
                        Some(f) => f.await,
                        None => std::future::pending().await,
                    }
                }, if turn.is_some() => {
                    turn = None;
                    // Updates sent before the response are already queued.
                    while let Ok(i) = self.in_rx.try_recv() {
                        self.on_inbound(i).await;
                    }
                    self.turn_active = false;
                    self.withdraw_pending().await;
                    match res {
                        Ok(r) => {
                            let activity = match r.stop_reason {
                                StopReason::EndTurn => None,
                                StopReason::Cancelled => Some("cancelled".to_owned()),
                                other => Some(format!("stopped: {other:?}")),
                            };
                            self.transition(Transition::TurnEnded, activity).await;
                        }
                        Err(e) if cx.is_incoming_closed() => {
                            tracing::debug!("acp agent: turn ended by close: {e}");
                            return End::Closed;
                        }
                        Err(e) => self.fail(format!("prompt failed: {e}")).await,
                    }
                },
                () = cx.incoming_closed() => {
                    while let Ok(i) = self.in_rx.try_recv() {
                        self.on_inbound(i).await;
                    }
                    return End::Closed;
                }
            }
        }
    }

    async fn start_turn(
        &mut self,
        cx: &ConnectionTo<Agent>,
        session_id: &AcpSessionId,
        text: String,
    ) -> TurnFuture {
        self.emit(AgentEvent::Update(AgentUpdate::UserMessage {
            text: text.clone(),
        }));
        self.turn_active = true;
        self.transition(Transition::PromptSent, None).await;
        let req = PromptRequest::new(session_id.clone(), vec![ContentBlock::from(text)]);
        Box::pin(cx.send_request(req).block_task())
    }

    async fn cancel(&mut self, cx: &ConnectionTo<Agent>, session_id: &AcpSessionId) {
        if let Err(e) = cx.send_notification(CancelNotification::new(session_id.clone())) {
            tracing::debug!("acp agent: cancel not sent: {e}");
        }
        // ACP: the client answers every pending permission request with
        // `cancelled` when it cancels the turn.
        self.withdraw_pending().await;
    }

    async fn end_stop(
        &mut self,
        cx: &ConnectionTo<Agent>,
        session_id: &AcpSessionId,
        force: bool,
    ) -> End {
        if self.turn_active && !force {
            self.cancel(cx, session_id).await;
        }
        End::Stop { force }
    }

    async fn on_inbound(&mut self, i: Inbound) {
        match i {
            Inbound::Update(u) => {
                let Some(update) = map::map_update(&u) else {
                    return;
                };
                if self.turn_active {
                    let activity = match &update {
                        AgentUpdate::ToolCall(t) => Some(t.title.clone()),
                        _ => self.activity.clone(),
                    };
                    self.transition(Transition::Activity, activity).await;
                }
                self.emit(AgentEvent::Update(update));
            }
            Inbound::Permission(req, responder) => {
                let id = PermReqId(self.next_perm);
                self.next_perm += 1;
                let payload = map::permission_payload(&req, id);
                if payload.options.is_empty() {
                    tracing::warn!("acp agent: permission request without usable options");
                    let _ = responder.respond(RequestPermissionResponse::new(
                        RequestPermissionOutcome::Cancelled,
                    ));
                    return;
                }
                let title = payload
                    .tool_call
                    .title
                    .clone()
                    .unwrap_or_else(|| "permission requested".to_owned());
                self.pending.insert(
                    id,
                    Pending {
                        responder,
                        option_ids: payload
                            .options
                            .iter()
                            .map(|o| o.option_id.clone())
                            .collect(),
                    },
                );
                self.emit(AgentEvent::PermissionRequested(payload));
                self.transition(Transition::PermissionRequested, Some(title))
                    .await;
            }
        }
    }

    async fn respond(&mut self, req: PermReqId, option_id: String) {
        let Some(p) = self.pending.get(&req) else {
            tracing::debug!("acp agent: no pending permission {req:?}");
            return;
        };
        if !p.option_ids.contains(&option_id) {
            tracing::warn!("acp agent: option {option_id:?} was not offered for {req:?}");
            return;
        }
        let Some(p) = self.pending.remove(&req) else {
            return;
        };
        let outcome = RequestPermissionOutcome::Selected(SelectedPermissionOutcome::new(option_id));
        if let Err(e) = p.responder.respond(RequestPermissionResponse::new(outcome)) {
            tracing::debug!("acp agent: permission answer not sent: {e}");
        }
        if self.pending.is_empty() {
            self.transition(Transition::PermissionResolved, None).await;
        }
    }

    async fn withdraw_pending(&mut self) {
        if self.pending.is_empty() {
            return;
        }
        for (id, p) in std::mem::take(&mut self.pending) {
            let _ = p.responder.respond(RequestPermissionResponse::new(
                RequestPermissionOutcome::Cancelled,
            ));
            self.emit(AgentEvent::PermissionCancelled(id));
        }
        self.transition(Transition::PermissionResolved, None).await;
    }

    async fn finish(&mut self, end: End, proc: &mut AgentProcess) {
        // Pending requests cannot be answered any more.
        for (id, _) in std::mem::take(&mut self.pending) {
            self.emit(AgentEvent::PermissionCancelled(id));
        }
        let (exit, stopped) = match end {
            End::Stop { force } => (proc.stop(force, STOP_GRACE).await, true),
            End::Closed => (proc.reap(STOP_GRACE).await, false),
            End::Failed(msg) => {
                self.fail(msg).await;
                (proc.stop(false, STOP_GRACE).await, false)
            }
        };
        let (code, signal) = process::split_status(exit);
        // Stderr not yet forwarded goes out before `Exited`, which is last.
        if let Some(text) = proc.stderr_leftover().await {
            self.emit(AgentEvent::Update(AgentUpdate::Stderr { text }));
        }
        let stderr_tail = process::ring_text(&proc.stderr_ring);
        let clean = code == Some(0);
        if stopped {
            self.transition(Transition::Stopped, None).await;
        } else if !clean && (exit.is_some() || self.last_error.is_none()) {
            // The exit status and stderr explain a crash better than the
            // "transport closed" error the pending turn saw first.
            let how = match (code, signal) {
                (Some(c), _) => format!("agent exited with code {c}"),
                (None, Some(s)) => format!("agent killed by signal {s}"),
                (None, None) => "agent exited".to_owned(),
            };
            let msg = match stderr_tail.lines().rev().find(|l| !l.trim().is_empty()) {
                Some(last) => format!("{how}: {}", last.trim()),
                None => how,
            };
            self.last_error = Some(msg);
        }
        let activity = if stopped {
            None
        } else {
            self.last_error.clone()
        };
        self.transition(Transition::Exited { clean }, activity)
            .await;
        self.emit(AgentEvent::Exited(ExitInfo {
            code,
            signal,
            stopped,
            error: if stopped {
                None
            } else {
                self.last_error.clone()
            },
            stderr_tail,
        }));
        // Nobody may stay blocked sending us a command while we wait for
        // room for the last events.
        self.cmd_rx.close();
        self.outbox.drain().await;
    }
}
