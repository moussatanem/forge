//! One client connection: framing, handshake, method dispatch, binary PTY
//! channels and event delivery.

use std::collections::{BTreeSet, HashMap};
use std::sync::Arc;
use std::time::Duration;

use forge_protocol::PROTOCOL_VERSION;
use forge_protocol::event::{EVENT_METHOD, Event, Topic};
use forge_protocol::frame::{Frame, FrameDecoder};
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
use tokio::sync::{broadcast, mpsc};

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

/// Capabilities advertised in `system.hello`.
const CAPABILITIES: &[&str] = &[
    "session.binaryFrames",
    "session.replay",
    "ui.state",
    "events.sessions",
];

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
}

/// Serve one connection until it closes.
pub(crate) async fn serve(stream: UnixStream, daemon: Arc<Daemon>, id: u64) {
    let (mut rd, wr) = stream.into_split();
    let (out_tx, out_rx) = mpsc::channel::<Frame>(OUTBOUND_QUEUE);
    let writer = tokio::spawn(write_loop(wr, out_rx, id));
    let mut events = daemon.events.subscribe();
    let (notices_tx, mut notices_rx) = mpsc::unbounded_channel::<Detached>();
    let mut conn = Conn {
        id,
        daemon,
        out: out_tx,
        notices: notices_tx,
        authed: false,
        topics: BTreeSet::new(),
        channels: HashMap::new(),
        next_channel: 1,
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
                    tracing::warn!(conn = id, missed = n, "event subscriber lagged");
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

async fn write_loop(mut wr: OwnedWriteHalf, mut rx: mpsc::Receiver<Frame>, id: u64) {
    let mut buf = Vec::with_capacity(READ_BUF);
    while let Some(frame) = rx.recv().await {
        buf.clear();
        let mut next = Some(frame);
        // Coalesce whatever is already queued into one write.
        while let Some(f) = next {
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
        match Frame::rpc(&msg) {
            Ok(f) => self.send(f).await,
            Err(e) => tracing::error!(conn = self.id, error = %e, "cannot encode response"),
        }
    }

    async fn on_event(&self, event: Event) {
        if !self.authed || !event.topic().is_some_and(|t| self.topics.contains(&t)) {
            return;
        }
        self.send_event(&event).await;
    }

    async fn send_event(&self, event: &Event) {
        let note = to_value(event).map(|params| RpcNotification::new(EVENT_METHOD, params));
        match note.ok().and_then(|n| Frame::rpc(&n).ok()) {
            Some(f) => self.send(f).await,
            None => tracing::error!(conn = self.id, "cannot encode event"),
        }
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
            other => Err(RpcError::new(
                ErrorCode::MethodNotFound,
                format!("unknown method {other}"),
            )),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn token_comparison() {
        assert!(token_eq("abc", "abc"));
        assert!(!token_eq("abc", "abd"));
        assert!(!token_eq("abc", "abcd"));
        assert!(!token_eq("", "a"));
    }
}
