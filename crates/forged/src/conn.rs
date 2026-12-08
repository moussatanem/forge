//! One client connection: framing, handshake, method dispatch, binary PTY
//! channels and event delivery.

use std::collections::{BTreeSet, HashMap};
use std::sync::Arc;
use std::time::Duration;

use forge_protocol::PROTOCOL_VERSION;
use forge_protocol::agent::AgentInfo;
use forge_protocol::event::{EVENT_METHOD, Event, Topic};
use forge_protocol::frame::{Frame, FrameDecoder, MAX_FRAME_LEN};
use forge_protocol::methods::{self, Method};
use forge_protocol::rpc::{
    ClientMessage, ErrorCode, RequestId, RpcError, RpcNotification, RpcRequest, RpcResponse,
};
use forge_protocol::session::{SessionAttachResult, SessionId};
use forge_protocol::system::HelloResult;
use serde::Serialize;
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::UnixStream;
use tokio::net::unix::OwnedWriteHalf;
use tokio::sync::{Semaphore, broadcast, mpsc};

use crate::server::Daemon;
use crate::session_mgr::Detached;
use crate::ui_state::UiStateError;

/// Outbound frames queued per connection.
const OUTBOUND_QUEUE: usize = 1024;
/// Socket read buffer.
const READ_BUF: usize = 64 * 1024;
/// Time a new connection has to complete `system.hello`.
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);
/// How long `session.attach` waits for room in the outbound queue. A client
/// that reads (even slowly) gets room well within this; one that has stopped
/// reading gets an error instead of stalling its request loop for good.
const ATTACH_QUEUE_TIMEOUT: Duration = Duration::from_secs(10);
/// Most long requests ([`is_long`]) one connection may have in progress at
/// once; more are refused with `LimitExceeded`.
const MAX_LONG_REQUESTS: usize = 16;

/// Capabilities advertised in `system.hello`.
const CAPABILITIES: &[&str] = &[
    "session.binaryFrames",
    "session.replay",
    "ui.state",
    "events.sessions",
    "agents",
    "inbox",
    "events.agents",
    "events.inbox",
    "workspace",
    "events.workspace",
    "recorder",
    "events.recorder",
];

/// Requests that may take long (harness detection, worktree creation,
/// waiting for an agent to exit, git, every `workspace.*` method): each runs
/// on its own task so the
/// connection keeps serving PTY input, other requests and events meanwhile.
/// Their replies are queued when they finish, so they can overtake replies
/// to later requests. Everything else is handled in request order on the
/// connection task.
fn is_long(method: &str) -> bool {
    use methods::*;
    matches!(
        method,
        AgentHarnesses::NAME
            | AgentCreate::NAME
            | AgentRemove::NAME
            | WorkspaceDetect::NAME
            | WorkspaceProjectsList::NAME
            | WorkspaceProjectsAdd::NAME
            | WorkspaceProjectsRemove::NAME
            | WorkspaceWorktreesList::NAME
            | WorkspaceWorktreesCreate::NAME
            | WorkspaceWorktreesRemove::NAME
            | WorkspaceDiff::NAME
            | RecorderRuns::NAME
            | RecorderSteps::NAME
            | RecorderStep::NAME
            | RecorderStepDiff::NAME
            | RecorderRewindPreview::NAME
            | RecorderRewind::NAME
            | RecorderFork::NAME
            | RecorderBlame::NAME
            | RecorderExport::NAME
            | RecorderGc::NAME
    )
}

/// Outcome of a long request, turned into its reply on the connection task.
enum LongReply {
    /// Reply with this result.
    Done(Result<Value, RpcError>),
    /// `agent.create` succeeded: the reply is the agent's description as of
    /// when the reply is queued (see [`write_loop`] on ordering).
    Created(Box<AgentInfo>),
    /// `recorder.fork` succeeded: same, for the fork's agent.
    Forked(Box<forge_protocol::recorder::RecorderForkResult>),
}

/// Runs one long request ([`is_long`]).
async fn long_request(daemon: &Daemon, method: &str, params: Option<Value>) -> LongReply {
    use methods::*;
    let agents = &daemon.agents;
    let ws = &daemon.workspace;
    let rec = &daemon.recorder;
    let result = match method {
        AgentHarnesses::NAME => match AgentHarnesses::parse_params(params) {
            Ok(p) => to_value(agents.harnesses(p.refresh.unwrap_or(false)).await),
            Err(e) => Err(e),
        },
        AgentCreate::NAME => match AgentCreate::parse_params(params) {
            Ok(p) => match agents.create(p).await {
                Ok(info) => return LongReply::Created(Box::new(info)),
                Err(e) => Err(e),
            },
            Err(e) => Err(e),
        },
        AgentRemove::NAME => match AgentRemove::parse_params(params) {
            Ok(p) => agents
                .remove(
                    &p.id,
                    p.remove_worktree.unwrap_or(false),
                    p.force.unwrap_or(false),
                )
                .await
                .map(|()| Value::Null),
            Err(e) => Err(e),
        },
        WorkspaceDetect::NAME => match WorkspaceDetect::parse_params(params) {
            Ok(p) => ws.detect(p).await.and_then(to_value),
            Err(e) => Err(e),
        },
        WorkspaceProjectsList::NAME => match WorkspaceProjectsList::parse_params(params) {
            Ok(_) => to_value(ws.projects().await),
            Err(e) => Err(e),
        },
        WorkspaceProjectsAdd::NAME => match WorkspaceProjectsAdd::parse_params(params) {
            Ok(p) => ws.add_project(p).await.and_then(to_value),
            Err(e) => Err(e),
        },
        WorkspaceProjectsRemove::NAME => match WorkspaceProjectsRemove::parse_params(params) {
            Ok(p) => ws.remove_project(p).await.map(|()| Value::Null),
            Err(e) => Err(e),
        },
        WorkspaceWorktreesList::NAME => match WorkspaceWorktreesList::parse_params(params) {
            Ok(p) => ws.list_worktrees(p).await.and_then(to_value),
            Err(e) => Err(e),
        },
        WorkspaceWorktreesCreate::NAME => match WorkspaceWorktreesCreate::parse_params(params) {
            Ok(p) => ws.create_worktree(p).await.and_then(to_value),
            Err(e) => Err(e),
        },
        WorkspaceWorktreesRemove::NAME => match WorkspaceWorktreesRemove::parse_params(params) {
            Ok(p) => ws.remove_worktree(p).await.map(|()| Value::Null),
            Err(e) => Err(e),
        },
        WorkspaceDiff::NAME => match WorkspaceDiff::parse_params(params) {
            Ok(p) => ws.diff(p).await.and_then(to_value),
            Err(e) => Err(e),
        },
        RecorderRuns::NAME => match RecorderRuns::parse_params(params) {
            Ok(p) => to_value(rec.runs(p).await),
            Err(e) => Err(e),
        },
        RecorderSteps::NAME => match RecorderSteps::parse_params(params) {
            Ok(p) => rec.steps(p).await.and_then(to_value),
            Err(e) => Err(e),
        },
        RecorderStep::NAME => match RecorderStep::parse_params(params) {
            Ok(p) => rec.step(p).await.and_then(to_value),
            Err(e) => Err(e),
        },
        RecorderStepDiff::NAME => match RecorderStepDiff::parse_params(params) {
            Ok(p) => rec.step_diff(p).await.and_then(to_value),
            Err(e) => Err(e),
        },
        RecorderRewindPreview::NAME => match RecorderRewindPreview::parse_params(params) {
            Ok(p) => rec.rewind_preview(agents, p).await.and_then(to_value),
            Err(e) => Err(e),
        },
        RecorderRewind::NAME => match RecorderRewind::parse_params(params) {
            Ok(p) => rec.rewind(agents, p).await.and_then(to_value),
            Err(e) => Err(e),
        },
        RecorderFork::NAME => match RecorderFork::parse_params(params) {
            Ok(p) => match rec.fork(agents, ws, p).await {
                Ok(r) => {
                    return LongReply::Forked(Box::new(r));
                }
                Err(e) => Err(e),
            },
            Err(e) => Err(e),
        },
        RecorderBlame::NAME => match RecorderBlame::parse_params(params) {
            Ok(p) => rec.blame(p).await.and_then(to_value),
            Err(e) => Err(e),
        },
        RecorderExport::NAME => match RecorderExport::parse_params(params) {
            Ok(p) => rec.export(p).await.and_then(to_value),
            Err(e) => Err(e),
        },
        RecorderGc::NAME => match RecorderGc::parse_params(params) {
            Ok(p) => rec.gc(p).await.and_then(to_value),
            Err(e) => Err(e),
        },
        other => Err(internal(format!("{other} is not a long request"))),
    };
    LongReply::Done(result)
}

/// What to do after handling a request.
enum Next {
    Continue,
    /// Close the connection once queued frames are flushed.
    Close,
}

struct Conn {
    id: u64,
    daemon: Arc<Daemon>,
    out: mpsc::Sender<Frame>,
    /// Handed to the session manager so it can report daemon-side detaches.
    notices: mpsc::UnboundedSender<Detached>,
    authed: bool,
    topics: BTreeSet<Topic>,
    channels: HashMap<u32, SessionId>,
    next_channel: u32,
    /// Finished long requests, replied to by the connection task.
    long_done: mpsc::UnboundedSender<(RequestId, LongReply)>,
    /// Bounds the long requests in progress.
    long_slots: Arc<Semaphore>,
}

/// Serve one connection until it closes.
pub(crate) async fn serve(stream: UnixStream, daemon: Arc<Daemon>, id: u64) {
    let (mut rd, wr) = stream.into_split();
    let (out_tx, out_rx) = mpsc::channel::<Frame>(OUTBOUND_QUEUE);
    let writer = tokio::spawn(write_loop(wr, out_rx, id));
    let mut events = daemon.events.subscribe();
    let (notices_tx, mut notices_rx) = mpsc::unbounded_channel::<Detached>();
    let (long_tx, mut long_rx) = mpsc::unbounded_channel::<(RequestId, LongReply)>();
    let mut conn = Conn {
        id,
        daemon,
        out: out_tx,
        notices: notices_tx,
        authed: false,
        topics: BTreeSet::new(),
        channels: HashMap::new(),
        next_channel: 1,
        long_done: long_tx,
        long_slots: Arc::new(Semaphore::new(MAX_LONG_REQUESTS)),
    };
    tracing::debug!(conn = id, "connected");

    let mut decoder = FrameDecoder::new();
    let mut buf = vec![0u8; READ_BUF];
    let handshake_deadline = tokio::time::sleep(HANDSHAKE_TIMEOUT);
    tokio::pin!(handshake_deadline);
    'outer: loop {
        tokio::select! {
            () = &mut handshake_deadline, if !conn.authed => {
                tracing::warn!(conn = id, "no handshake within {HANDSHAKE_TIMEOUT:?}; closing");
                break;
            }
            Some(notice) = notices_rx.recv() => conn.on_detached(notice).await,
            Some((id, reply)) = long_rx.recv() => conn.on_long_reply(id, reply).await,
            read = rd.read(&mut buf) => {
                let n = match read {
                    Ok(0) => break,
                    Ok(n) => n,
                    Err(e) => {
                        tracing::debug!(conn = id, error = %e, "read failed");
                        break;
                    }
                };
                decoder.extend(&buf[..n]);
                loop {
                    match decoder.decode() {
                        Ok(Some(frame)) => {
                            if let Next::Close = conn.on_frame(frame).await {
                                break 'outer;
                            }
                        }
                        Ok(None) => break,
                        Err(e) => {
                            tracing::warn!(conn = id, error = %e, "framing error; closing");
                            break 'outer;
                        }
                    }
                }
            }
            ev = events.recv() => match ev {
                Ok(event) => conn.on_event(event).await,
                Err(broadcast::error::RecvError::Lagged(n)) => {
                    tracing::warn!(conn = id, missed = n, "event subscriber lagged; asking for a resync");
                    conn.resync(conn.topics.iter().copied().collect()).await;
                }
                Err(broadcast::error::RecvError::Closed) => break,
            },
        }
    }

    for (channel, session) in conn.channels.drain() {
        conn.daemon.sessions.detach(&session, id, channel);
    }
    // Dropping the last sender lets the writer flush what is queued and exit.
    drop(conn);
    let _ = writer.await;
    tracing::debug!(conn = id, "disconnected");
}

/// Writes queued frames to the socket in queue order.
///
/// Ordering guarantees on one connection (what clients may rely on):
/// - Responses, event notifications and PTY output share this single FIFO
///   queue, so frames arrive in the order the connection task queued them.
/// - The connection task handles requests one at a time, in order, and
///   delivers events between them (the `select!` in [`serve`]). While such
///   a request is handled, newly published events wait in the connection's
///   event subscription and are sent after its response.
/// - Long requests (`agent.harnesses`, `agent.create`, `agent.remove`,
///   `workspace.*`; see [`is_long`]) run on their own tasks, so other requests, PTY input and
///   events are served meanwhile, and their replies may arrive after the
///   replies to later requests. JSON-RPC clients match replies by id.
/// - The daemon changes state before it publishes the matching event (the
///   agent manager does both under the agent's lock). Every snapshot in a
///   reply is taken on the connection task right before the reply is
///   queued (for `agent.create`, the returned `AgentInfo` is re-read then).
///   Hence a reply's snapshot (`agent.get`, `agent.list`, `session.list`,
///   `inbox.list`, the `AgentInfo` of `agent.create`, ...) is never older
///   than any event already delivered on this connection. It may be newer:
///   events that follow a reply can describe changes the reply already
///   includes (e.g. `agentCreated` after the `agent.create` reply, or
///   `agentUpdate`s whose `seq` is already in an `agent.get` result).
///   Clients dedupe by id / seq. If the agent was removed before its
///   `agent.create` reply was queued, the reply carries its last known
///   description and `agentRemoved` has already been delivered.
/// - A reply that does not fit in a frame becomes a `LimitExceeded` error
///   reply for the same id. An event that does not fit, and events lost
///   because the connection fell behind the daemon's event stream, are
///   replaced by a `resync` event listing the affected topics; the client
///   then reloads them with the list methods.
async fn write_loop(mut wr: OwnedWriteHalf, mut rx: mpsc::Receiver<Frame>, id: u64) {
    let mut buf = Vec::with_capacity(READ_BUF);
    while let Some(frame) = rx.recv().await {
        buf.clear();
        let mut next = Some(frame);
        // Coalesce whatever is already queued into one write.
        while let Some(f) = next {
            // Replies and events are size-checked when queued
            // (`Conn::respond`, `Conn::send_event`) and PTY chunks are
            // bounded, so this only guards against bugs.
            if let Err(e) = f.encode_into(&mut buf) {
                tracing::error!(conn = id, error = %e, "dropping unencodable frame");
            }
            next = if buf.len() < 256 * 1024 {
                rx.try_recv().ok()
            } else {
                None
            };
        }
        if let Err(e) = wr.write_all(&buf).await {
            tracing::debug!(conn = id, error = %e, "write failed");
            return;
        }
    }
    let _ = wr.shutdown().await;
}

fn internal(e: impl std::fmt::Display) -> RpcError {
    RpcError::new(ErrorCode::InternalError, e.to_string())
}

fn to_value<T: Serialize>(v: T) -> Result<Value, RpcError> {
    serde_json::to_value(v).map_err(internal)
}

/// The frame for a reply; a reply that cannot be encoded or does not
/// fit in a frame becomes a `LimitExceeded` error for the same id.
fn reply_frame(conn: u64, msg: &RpcResponse) -> Option<Frame> {
    let problem = match Frame::rpc(msg) {
        Ok(f) if f.payload_len() <= MAX_FRAME_LEN => return Some(f),
        Ok(f) => format!(
            "the reply ({} bytes) exceeds the {MAX_FRAME_LEN} byte frame limit",
            f.payload_len()
        ),
        Err(e) => format!("cannot encode the reply: {e}"),
    };
    tracing::error!(conn = conn, "{problem}");
    let id = match msg {
        RpcResponse::Success(s) => Some(s.id.clone()),
        RpcResponse::Failure(f) => f.id.clone(),
    };
    let err = RpcError::new(ErrorCode::LimitExceeded, problem);
    Frame::rpc(&RpcResponse::failure(id, err))
        .inspect_err(|e| tracing::error!(conn = conn, error = %e, "cannot encode error reply"))
        .ok()
}

/// Constant-time comparison (length is not secret).
fn token_eq(a: &str, b: &str) -> bool {
    a.len() == b.len()
        && a.bytes()
            .zip(b.bytes())
            .fold(0u8, |acc, (x, y)| acc | (x ^ y))
            == 0
}

impl Conn {
    async fn send(&self, frame: Frame) {
        // Fails only if the writer is gone, in which case the read side ends soon.
        let _ = self.out.send(frame).await;
    }

    async fn respond(&self, id: Option<RequestId>, result: Result<Value, RpcError>) {
        let msg = match (id, result) {
            (Some(id), Ok(v)) => RpcResponse::success(id, v),
            (id, Err(e)) => RpcResponse::failure(id, e),
            (None, Ok(_)) => return,
        };
        if let Some(f) = reply_frame(self.id, &msg) {
            self.send(f).await;
        }
    }

    async fn on_event(&self, event: Event) {
        let Some(topic) = event.topic() else {
            // Per-connection notices are never published.
            return;
        };
        if !self.authed || !self.topics.contains(&topic) {
            return;
        }
        self.send_event(&event).await;
    }

    /// Sends an event; one that cannot be encoded or does not fit in a frame
    /// is replaced by a `resync` for its topic.
    async fn send_event(&self, event: &Event) {
        let frame = to_value(event)
            .map(|params| RpcNotification::new(EVENT_METHOD, params))
            .and_then(|n| Frame::rpc(&n).map_err(internal));
        match frame {
            Ok(f) if f.payload_len() <= MAX_FRAME_LEN => self.send(f).await,
            other => {
                let why = match other {
                    Ok(f) => format!("{} bytes", f.payload_len()),
                    Err(e) => e.message,
                };
                tracing::error!(
                    conn = self.id,
                    why,
                    "cannot send event; asking for a resync"
                );
                if let Some(topic) = event.topic() {
                    // Boxed: `resync` calls back into `send_event`.
                    Box::pin(self.resync(vec![topic])).await;
                }
            }
        }
    }

    /// Tells the client to reload `topics` (only those it subscribed to):
    /// it missed events on them.
    async fn resync(&self, mut topics: Vec<Topic>) {
        topics.retain(|t| self.topics.contains(t));
        topics.sort();
        topics.dedup();
        if !self.authed || topics.is_empty() {
            return;
        }
        self.send_event(&Event::Resync { topics }).await;
    }

    /// A long request finished: reply on the connection task, so snapshots
    /// in the reply are taken now (see [`write_loop`]).
    async fn on_long_reply(&self, id: RequestId, reply: LongReply) {
        let result = match reply {
            LongReply::Done(r) => r,
            LongReply::Created(info) => {
                to_value(self.daemon.agents.info(&info.id).unwrap_or(*info))
            }
            LongReply::Forked(mut r) => {
                if let Some(info) = self.daemon.agents.info(&r.agent.id) {
                    r.agent = info;
                }
                to_value(*r)
            }
        };
        self.respond(Some(id), result).await;
    }

    /// Starts a long request on its own task ([`is_long`]).
    async fn spawn_long(&self, id: RequestId, method: String, params: Option<Value>) {
        let Ok(slot) = self.long_slots.clone().try_acquire_owned() else {
            let e = RpcError::new(
                ErrorCode::LimitExceeded,
                format!(
                    "at most {MAX_LONG_REQUESTS} agent.create / agent.remove / agent.harnesses / \
                     workspace.* / recorder.* requests in progress per connection; retry"
                ),
            );
            self.respond(Some(id), Err(e)).await;
            return;
        };
        let daemon = self.daemon.clone();
        let done = self.long_done.clone();
        // Not cancelled when the client goes away: a half-made agent or
        // worktree would be worse than finishing the job.
        tokio::spawn(async move {
            let reply = long_request(&daemon, &method, params).await;
            // Err: the connection is gone; the reply has no reader.
            let _ = done.send((id, reply));
            drop(slot);
        });
    }

    /// The daemon detached one of our channels: forget it and tell the client.
    async fn on_detached(&mut self, d: Detached) {
        if self.channels.get(&d.channel) != Some(&d.id) {
            // Already detached by the client.
            return;
        }
        self.channels.remove(&d.channel);
        tracing::info!(conn = self.id, channel = d.channel, reason = ?d.reason, "channel detached");
        let event = Event::SessionDetached {
            id: d.id,
            channel: d.channel,
            reason: d.reason,
        };
        // Per-connection: delivered whatever the topic subscriptions.
        self.send_event(&event).await;
    }

    async fn on_frame(&mut self, frame: Frame) -> Next {
        match frame {
            Frame::Rpc(text) => match ClientMessage::parse(&text) {
                Ok(ClientMessage::Request(req)) => self.on_request(req).await,
                Ok(ClientMessage::Notification(n)) => {
                    tracing::debug!(conn = self.id, method = %n.method, "ignoring client notification");
                    Next::Continue
                }
                Err((id, err)) => {
                    self.respond(id, Err(err)).await;
                    Next::Continue
                }
            },
            Frame::PtyInput { channel, data } => {
                if !self.authed {
                    tracing::warn!(conn = self.id, "binary frame before handshake; closing");
                    return Next::Close;
                }
                match self.channels.get(&channel) {
                    Some(session) => {
                        if let Err(e) = self.daemon.sessions.write(session, data) {
                            tracing::debug!(conn = self.id, channel, error = %e, "input dropped");
                        }
                    }
                    None => tracing::debug!(
                        conn = self.id,
                        channel,
                        "input for unknown channel dropped"
                    ),
                }
                Next::Continue
            }
            Frame::PtyOutput { .. } => {
                tracing::warn!(conn = self.id, "client sent a pty-output frame; closing");
                Next::Close
            }
        }
    }

    async fn on_request(&mut self, req: RpcRequest) -> Next {
        let id = req.id.clone();
        if req.method == methods::SystemHello::NAME {
            let (result, next) = self.hello(req.params);
            self.respond(Some(id), result).await;
            return next;
        }
        if !self.authed {
            let err = RpcError::new(ErrorCode::HandshakeRequired, "call system.hello first");
            self.respond(Some(id), Err(err)).await;
            return Next::Continue;
        }
        if req.method == methods::SessionAttach::NAME {
            if let Err(e) = self.attach(id.clone(), req.params).await {
                self.respond(Some(id), Err(e)).await;
            }
            return Next::Continue;
        }
        if is_long(&req.method) {
            self.spawn_long(id, req.method, req.params).await;
            return Next::Continue;
        }
        let result = self.dispatch(&req.method, req.params).await;
        self.respond(Some(id), result).await;
        Next::Continue
    }

    fn hello(&mut self, params: Option<Value>) -> (Result<Value, RpcError>, Next) {
        if self.authed {
            let e = RpcError::new(ErrorCode::InvalidRequest, "already handshaken");
            return (Err(e), Next::Continue);
        }
        let p = match methods::SystemHello::parse_params(params) {
            Ok(p) => p,
            Err(e) => return (Err(e), Next::Close),
        };
        if !token_eq(&p.token, &self.daemon.token) {
            tracing::warn!(conn = self.id, client = %p.client.name, "rejected: bad token");
            return (
                Err(RpcError::new(ErrorCode::Unauthorized, "invalid token")),
                Next::Close,
            );
        }
        if p.protocol_version != PROTOCOL_VERSION {
            tracing::warn!(conn = self.id, client = %p.client.name, version = p.protocol_version,
                "rejected: protocol version mismatch");
            let e = RpcError::new(ErrorCode::IncompatibleVersion, "protocol version mismatch")
                .with_data(json!({
                    "daemonProtocolVersion": PROTOCOL_VERSION,
                    "clientProtocolVersion": p.protocol_version,
                }));
            return (Err(e), Next::Close);
        }
        self.authed = true;
        tracing::info!(conn = self.id, client = %p.client.name, version = %p.client.version, "handshake ok");
        let result = HelloResult {
            protocol_version: PROTOCOL_VERSION,
            daemon_version: crate::VERSION.to_owned(),
            capabilities: CAPABILITIES.iter().map(|s| (*s).to_owned()).collect(),
        };
        (to_value(result), Next::Continue)
    }

    /// `session.attach`: the response is queued by the session manager so it
    /// precedes the replay and live output on the new channel.
    ///
    /// A slot in the outbound queue is reserved first, waiting while it is
    /// full (one connection carries every tab, so another channel's flood can
    /// fill it). The wait happens before any session lock is taken; the
    /// queue is fair, so a reading client gets its slot behind the frames
    /// already queued.
    async fn attach(&mut self, id: RequestId, params: Option<Value>) -> Result<(), RpcError> {
        let p = methods::SessionAttach::parse_params(params)?;
        let channel = self.next_channel;
        let next = channel
            .checked_add(1)
            .ok_or_else(|| RpcError::new(ErrorCode::InternalError, "channel numbers exhausted"))?;
        let permit = match tokio::time::timeout(
            ATTACH_QUEUE_TIMEOUT,
            self.out.clone().reserve_owned(),
        )
        .await
        {
            Ok(Ok(permit)) => permit,
            // The writer is gone: the connection is closing.
            Ok(Err(_)) => return Err(internal("connection closed")),
            Err(_) => {
                return Err(RpcError::new(
                    ErrorCode::InternalError,
                    "client output queue stayed full; retry the attach",
                ));
            }
        };
        self.daemon
            .sessions
            .attach(&p.id, self.id, channel, permit, &self.notices, |size| {
                let result = to_value(SessionAttachResult { channel, size })?;
                Frame::rpc(&RpcResponse::success(id, result)).map_err(internal)
            })?;
        self.next_channel = next;
        self.channels.insert(channel, p.id);
        Ok(())
    }

    async fn dispatch(&mut self, method: &str, params: Option<Value>) -> Result<Value, RpcError> {
        use methods::*;
        let sessions = &self.daemon.sessions;
        let agents = &self.daemon.agents;
        match method {
            SystemPing::NAME => {
                SystemPing::parse_params(params)?;
                Ok(Value::Null)
            }
            SessionCreate::NAME => to_value(
                sessions
                    .create(SessionCreate::parse_params(params)?)
                    .await?,
            ),
            SessionList::NAME => {
                SessionList::parse_params(params)?;
                to_value(sessions.list())
            }
            SessionDetach::NAME => {
                let p = SessionDetach::parse_params(params)?;
                let session = self.channels.remove(&p.channel).ok_or_else(|| {
                    RpcError::new(
                        ErrorCode::ChannelNotFound,
                        format!("no channel {}", p.channel),
                    )
                })?;
                sessions.detach(&session, self.id, p.channel);
                Ok(Value::Null)
            }
            SessionResize::NAME => {
                let p = SessionResize::parse_params(params)?;
                sessions.resize(&p.id, p.size).map(|()| Value::Null)
            }
            SessionWrite::NAME => {
                let p = SessionWrite::parse_params(params)?;
                sessions
                    .write(&p.id, p.data.into_bytes())
                    .map(|()| Value::Null)
            }
            SessionClose::NAME => {
                let p = SessionClose::parse_params(params)?;
                sessions.close(&p.id, p.force).map(|()| Value::Null)
            }
            Subscribe::NAME => {
                let p = Subscribe::parse_params(params)?;
                self.topics.extend(p.topics);
                to_value(forge_protocol::event::SubscribeResult {
                    topics: self.topics.iter().copied().collect(),
                })
            }
            Unsubscribe::NAME => {
                let p = Unsubscribe::parse_params(params)?;
                for t in &p.topics {
                    self.topics.remove(t);
                }
                to_value(forge_protocol::event::SubscribeResult {
                    topics: self.topics.iter().copied().collect(),
                })
            }
            UiStateGet::NAME => {
                let p = UiStateGet::parse_params(params)?;
                to_value(self.daemon.ui_state.get(&p.key).await)
            }
            UiStateSet::NAME => {
                let p = UiStateSet::parse_params(params)?;
                match self.daemon.ui_state.set(p.key, p.value).await {
                    Ok(()) => Ok(Value::Null),
                    Err(UiStateError::Limit(msg)) => {
                        Err(RpcError::new(ErrorCode::LimitExceeded, msg))
                    }
                    Err(e @ UiStateError::Io(_)) => Err(internal(e)),
                }
            }
            AgentList::NAME => {
                AgentList::parse_params(params)?;
                to_value(agents.list())
            }
            AgentGet::NAME => {
                let p = AgentGet::parse_params(params)?;
                to_value(agents.get(&p.id, p.since_seq, p.limit)?)
            }
            AgentPrompt::NAME => {
                let p = AgentPrompt::parse_params(params)?;
                agents.prompt(&p.id, p.text).map(|()| Value::Null)
            }
            AgentCancel::NAME => {
                let p = AgentCancel::parse_params(params)?;
                agents.cancel(&p.id).map(|()| Value::Null)
            }
            AgentStop::NAME => {
                let p = AgentStop::parse_params(params)?;
                agents
                    .stop(&p.id, p.force.unwrap_or(false))
                    .await
                    .map(|()| Value::Null)
            }
            InboxList::NAME => {
                InboxList::parse_params(params)?;
                to_value(agents.inbox().list())
            }
            InboxRespond::NAME => {
                let p = InboxRespond::parse_params(params)?;
                agents.respond(&p.item_id, p.decision).map(|()| Value::Null)
            }
            other => Err(RpcError::new(
                ErrorCode::MethodNotFound,
                format!("unknown method {other}"),
            )),
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use forge_protocol::agent::{AgentId, AgentUpdate};
    use tokio::io::AsyncWriteExt;

    use super::*;
    use crate::server::{new_agent_manager, new_workspace};
    use crate::session_mgr::SessionManager;
    use crate::ui_state::UiStateStore;

    #[test]
    fn token_comparison() {
        assert!(token_eq("abc", "abc"));
        assert!(!token_eq("abc", "abd"));
        assert!(!token_eq("abc", "abcd"));
        assert!(!token_eq("", "a"));
    }

    fn rpc_json(f: &Frame) -> Value {
        let Frame::Rpc(text) = f else {
            panic!("not an rpc frame")
        };
        serde_json::from_str(text).unwrap()
    }

    #[test]
    fn oversize_reply_becomes_limit_exceeded() {
        let id: RequestId = serde_json::from_value(json!(7)).unwrap();
        let ok = reply_frame(1, &RpcResponse::success(id.clone(), json!("small"))).unwrap();
        assert_eq!(rpc_json(&ok)["result"], "small");

        let big = Value::String("x".repeat(MAX_FRAME_LEN));
        let f = reply_frame(1, &RpcResponse::success(id, big)).unwrap();
        assert!(f.payload_len() < 1024);
        let v = rpc_json(&f);
        assert_eq!(v["id"], 7);
        assert_eq!(v["error"]["code"], ErrorCode::LimitExceeded.code());
        assert!(
            v["error"]["message"]
                .as_str()
                .unwrap()
                .contains("frame limit")
        );
    }

    /// A daemon whose event stream holds only `capacity` events, so a
    /// connection that does not keep up lags quickly.
    async fn daemon(dir: &std::path::Path, capacity: usize) -> Arc<Daemon> {
        let (events, _) = broadcast::channel(capacity);
        let sessions = SessionManager::new(events.clone());
        let agents = new_agent_manager(&events, &sessions, dir);
        let workspace = new_workspace(&events, &sessions, &agents, dir).await;
        let recorder = crate::recorder_svc::RecorderSvc::open(
            &dir.join("recorder"),
            dir.join("forks"),
            events.clone(),
        )
        .await;
        Arc::new(Daemon {
            token: "secret".into(),
            agents,
            workspace,
            recorder,
            sessions,
            ui_state: UiStateStore::load(dir.join("ui.json")).await,
            events,
        })
    }

    struct Client {
        stream: UnixStream,
        decoder: FrameDecoder,
    }

    impl Client {
        async fn send(&mut self, id: i64, method: &str, params: Value) {
            let msg = json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params});
            let bytes = Frame::Rpc(msg.to_string()).encode().unwrap();
            self.stream.write_all(&bytes).await.unwrap();
        }

        async fn next(&mut self) -> Value {
            let mut buf = vec![0u8; 64 * 1024];
            loop {
                if let Some(f) = self.decoder.decode().unwrap() {
                    return rpc_json(&f);
                }
                let n = self.stream.read(&mut buf).await.unwrap();
                assert!(n > 0, "connection closed");
                self.decoder.extend(&buf[..n]);
            }
        }

        /// Reads until a `resync` event and returns its topics; counts the
        /// other events seen.
        async fn until_resync(&mut self) -> (Value, usize) {
            let mut others = 0;
            loop {
                let v = tokio::time::timeout(Duration::from_secs(20), self.next())
                    .await
                    .expect("no resync");
                if v["params"]["kind"] == "resync" {
                    return (v["params"]["topics"].clone(), others);
                }
                others += 1;
            }
        }
    }

    async fn connect(d: &Arc<Daemon>) -> Client {
        let (a, b) = UnixStream::pair().unwrap();
        tokio::spawn(serve(a, d.clone(), 1));
        let mut c = Client {
            stream: b,
            decoder: FrameDecoder::new(),
        };
        c.send(
            1,
            "system.hello",
            json!({"protocolVersion": PROTOCOL_VERSION, "token": "secret",
                "client": {"name": "t", "version": "0"}}),
        )
        .await;
        assert!(c.next().await.get("result").is_some());
        c.send(2, "subscribe", json!({"topics": ["agents"]})).await;
        assert_eq!(c.next().await["result"]["topics"], json!(["agents"]));
        c
    }

    fn update(text: String) -> Event {
        Event::AgentUpdate {
            id: AgentId("a".into()),
            seq: 1,
            at: 0.0,
            update: AgentUpdate::AgentMessageChunk { text },
            truncated: None,
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn oversize_event_becomes_resync() {
        let dir = tempfile::tempdir().unwrap();
        let d = daemon(dir.path(), 1024).await;
        let mut c = connect(&d).await;
        // Not subscribed: nothing at all.
        d.events
            .send(Event::SessionClosed {
                id: forge_protocol::session::SessionId("s".into()),
            })
            .unwrap();
        d.events.send(update("x".repeat(MAX_FRAME_LEN))).unwrap();
        d.events.send(update("small".into())).unwrap();
        let (topics, others) = c.until_resync().await;
        assert_eq!(topics, json!(["agents"]));
        assert_eq!(others, 0);
        assert_eq!(c.next().await["params"]["update"]["text"], "small");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn lagging_connection_gets_resync() {
        let dir = tempfile::tempdir().unwrap();
        let d = daemon(dir.path(), 64).await;
        let mut c = connect(&d).await;
        // Far more than the socket buffer, the outbound queue and the event
        // stream hold together, while the client does not read.
        let text = "y".repeat(1024);
        for _ in 0..20_000 {
            let _ = d.events.send(update(text.clone()));
        }
        let (topics, others) = c.until_resync().await;
        assert_eq!(topics, json!(["agents"]));
        assert!(others < 20_000);
        // The connection still works afterwards.
        c.send(3, "system.ping", json!({})).await;
        loop {
            let v = c.next().await;
            if v["id"] == 3 {
                assert!(v.get("result").is_some(), "{v}");
                break;
            }
        }
    }
}
