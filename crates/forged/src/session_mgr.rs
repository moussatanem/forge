//! PTY sessions: spawn, fan-out of output to attached channels, input, resize,
//! lifecycle and events.
//!
//! Each session runs three OS threads (blocking PTY read, blocking PTY write,
//! child wait) bridged to tokio, plus one async pump task that appends output
//! to a replay ring and hands it to every attached channel.
//!
//! Every attached channel has its own bounded queue drained by a forwarder task
//! into the connection's outbound queue. Output is lossless: when a channel's
//! queue is full the pump waits for it (backpressure on the PTY, as in any
//! terminal), but only up to [`SUBSCRIBER_STALL_GRACE`], shared by all full
//! channels. A channel still full after that is detached and its connection
//! told with a [`Detached`] notice (sent to the client as `sessionDetached`),
//! so a stuck client delays the others at most once, by the grace period, and
//! never blocks them for good.
//!
//! Removing a channel from a session (client detach, slow-consumer detach,
//! session close) drops its [`Subscriber`], which stops the forwarder at once:
//! output still queued for that channel is discarded instead of being pushed
//! into the shared connection queue ahead of the client's other traffic.

use std::collections::{HashMap, VecDeque};
use std::ffi::OsString;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use forge_protocol::event::{DetachReason, Event};
use forge_protocol::frame::{Frame, MAX_PTY_CHUNK};
use forge_protocol::rpc::{ErrorCode, RpcError};
use forge_protocol::session::{
    SessionCreateParams, SessionId, SessionInfo, SessionState, TermSize,
};
use forge_pty::{ExitInfo, PtyControl, PtyKiller, PtySize, SpawnSpec};
use tokio::sync::{broadcast, mpsc, oneshot};

/// Recent output kept per session and replayed on attach.
const REPLAY_BYTES: usize = 256 * 1024;
/// PTY read buffer size.
const READ_CHUNK: usize = 16 * 1024;
/// Output chunks buffered per attached channel (chunks are at most
/// [`READ_CHUNK`] bytes, so at most 16 MiB per channel).
const SUBSCRIBER_QUEUE: usize = 1024;
/// How long the pump waits for full channels to make room before detaching
/// them as slow consumers.
const SUBSCRIBER_STALL_GRACE: Duration = Duration::from_secs(3);
/// Input writes buffered per session while the child is not reading.
const INPUT_QUEUE: usize = 256;

// A fresh channel queue must hold the whole replay.
const _: () = assert!(REPLAY_BYTES.div_ceil(MAX_PTY_CHUNK) < SUBSCRIBER_QUEUE);

/// Lock ignoring poisoning (state stays usable after a panicked holder).
pub(crate) fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The daemon detached a connection's channel on its own.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Detached {
    pub(crate) id: SessionId,
    pub(crate) channel: u32,
    pub(crate) reason: DetachReason,
}

/// An attached output channel of one connection.
#[derive(Debug)]
struct Subscriber {
    conn: u64,
    channel: u32,
    /// This channel's own queue (drained by its forwarder task).
    tx: mpsc::Sender<Vec<u8>>,
    /// Dropped with the subscriber; tells the forwarder to stop right away
    /// and discard what is still queued.
    _stop: oneshot::Sender<()>,
    /// Tells the owning connection when the daemon detaches the channel.
    notices: mpsc::UnboundedSender<Detached>,
}

impl Subscriber {
    fn notify(&self, id: &SessionId, reason: DetachReason) {
        // The connection may already be gone; then nobody needs telling.
        let _ = self.notices.send(Detached {
            id: id.clone(),
            channel: self.channel,
            reason,
        });
    }
}

#[derive(Debug)]
struct Shared {
    size: TermSize,
    state: SessionState,
    pid: Option<u32>,
    replay: VecDeque<u8>,
    subscribers: Vec<Subscriber>,
    /// `session.close` (non-force) requested: remove once the process exits.
    closing: bool,
    /// Removed from the manager.
    closed: bool,
}

struct Session {
    id: SessionId,
    title: String,
    cwd: Option<String>,
    created_at_ms: f64,
    shared: Mutex<Shared>,
    control: Mutex<PtyControl>,
    killer: Mutex<PtyKiller>,
    input: mpsc::Sender<Vec<u8>>,
}

impl std::fmt::Debug for Session {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Session")
            .field("id", &self.id)
            .finish_non_exhaustive()
    }
}

impl Session {
    fn info(&self) -> SessionInfo {
        let s = lock(&self.shared);
        SessionInfo {
            id: self.id.clone(),
            owner: None,
            title: self.title.clone(),
            cwd: self.cwd.clone(),
            size: s.size,
            state: s.state.clone(),
            pid: s.pid,
            created_at_ms: self.created_at_ms,
        }
    }
}

fn not_found(id: &SessionId) -> RpcError {
    RpcError::new(ErrorCode::SessionNotFound, format!("no session {id}"))
}

fn now_ms() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64() * 1000.0)
        .unwrap_or(0.0)
}

/// Owner of all sessions.
#[derive(Debug)]
pub(crate) struct SessionManager {
    sessions: Mutex<HashMap<SessionId, Arc<Session>>>,
    events: broadcast::Sender<Event>,
    default_cwd: Option<PathBuf>,
}

impl SessionManager {
    pub(crate) fn new(events: broadcast::Sender<Event>) -> Arc<Self> {
        let default_cwd = directories::BaseDirs::new().map(|b| b.home_dir().to_path_buf());
        Arc::new(Self {
            sessions: Mutex::new(HashMap::new()),
            events,
            default_cwd,
        })
    }

    fn emit(&self, event: Event) {
        // No receivers is fine.
        let _ = self.events.send(event);
    }

    fn get(&self, id: &SessionId) -> Result<Arc<Session>, RpcError> {
        lock(&self.sessions)
            .get(id)
            .cloned()
            .ok_or_else(|| not_found(id))
    }

    /// Spawn a new session.
    pub(crate) async fn create(
        self: &Arc<Self>,
        p: SessionCreateParams,
    ) -> Result<SessionInfo, RpcError> {
        if !p.size.is_valid() {
            return Err(RpcError::new(
                ErrorCode::InvalidParams,
                "size must be non-zero",
            ));
        }
        let mut spec = match p.command.as_deref() {
            None => SpawnSpec::user_shell(),
            Some([]) => return Err(RpcError::new(ErrorCode::InvalidParams, "command is empty")),
            Some([prog, args @ ..]) => {
                let mut s = SpawnSpec::new(prog);
                s.args = args.iter().map(OsString::from).collect();
                s
            }
        };
        let cwd = match &p.cwd {
            Some(dir) => {
                let dir = PathBuf::from(dir);
                if !dir.is_absolute() || !dir.is_dir() {
                    return Err(RpcError::new(
                        ErrorCode::InvalidParams,
                        format!("cwd {} is not an absolute directory", dir.display()),
                    ));
                }
                Some(dir)
            }
            None => self.default_cwd.clone().filter(|d| d.is_dir()),
        };
        spec.cwd.clone_from(&cwd);
        spec.size = PtySize {
            cols: p.size.cols,
            rows: p.size.rows,
        };
        // Sensible terminal defaults for an xterm.js front end; callers may override.
        for (k, v) in [("TERM", "xterm-256color"), ("COLORTERM", "truecolor")] {
            if !p.env.contains_key(k) {
                spec.env.push((k.into(), v.into()));
            }
        }
        spec.env.extend(
            p.env
                .iter()
                .map(|(k, v)| (OsString::from(k), OsString::from(v))),
        );

        let title = Path::new(&spec.program)
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| spec.program.to_string_lossy().into_owned());

        let program = spec.program.clone();
        let pty = tokio::task::spawn_blocking(move || forge_pty::spawn(&spec))
            .await
            .map_err(|e| RpcError::new(ErrorCode::InternalError, e.to_string()))?
            .map_err(|e| {
                RpcError::new(
                    ErrorCode::SpawnFailed,
                    format!("{}: {e}", program.to_string_lossy()),
                )
            })?;
        let forge_pty::SpawnedPty {
            control,
            reader,
            writer,
            mut child,
        } = pty;
        let killer = child.killer();
        let pid = child.pid();

        let (input_tx, input_rx) = mpsc::channel::<Vec<u8>>(INPUT_QUEUE);
        let session = Arc::new(Session {
            id: SessionId(uuid::Uuid::now_v7().to_string()),
            title,
            cwd: cwd.map(|d| d.to_string_lossy().into_owned()),
            created_at_ms: now_ms(),
            shared: Mutex::new(Shared {
                size: p.size,
                state: SessionState::Running,
                pid,
                replay: VecDeque::new(),
                subscribers: Vec::new(),
                closing: false,
                closed: false,
            }),
            control: Mutex::new(control),
            killer: Mutex::new(killer),
            input: input_tx,
        });

        let (out_tx, out_rx) = mpsc::channel::<Vec<u8>>(64);
        let (exit_tx, exit_rx) = oneshot::channel::<Result<ExitInfo, forge_pty::PtyError>>();
        let id = session.id.clone();
        let spawned = spawn_reader(&id, reader, out_tx)
            .and_then(|()| spawn_writer(&id, writer, input_rx))
            .and_then(|()| {
                std::thread::Builder::new()
                    .name(format!("pty-wait-{id}"))
                    .spawn(move || {
                        let _ = exit_tx.send(child.wait());
                    })
                    .map(drop)
            });
        if let Err(e) = spawned {
            let _ = lock(&session.killer).kill();
            return Err(RpcError::new(
                ErrorCode::InternalError,
                format!("thread spawn: {e}"),
            ));
        }

        lock(&self.sessions).insert(session.id.clone(), session.clone());
        tokio::spawn(pump(session.clone(), out_rx));
        tokio::spawn(self.clone().watch_exit(session.clone(), exit_rx));

        let info = session.info();
        tracing::info!(id = %info.id, pid = ?info.pid, title = %info.title, "session created");
        self.emit(Event::SessionCreated { info: info.clone() });
        Ok(info)
    }

    async fn watch_exit(
        self: Arc<Self>,
        session: Arc<Session>,
        exit_rx: oneshot::Receiver<Result<ExitInfo, forge_pty::PtyError>>,
    ) {
        let (state, code, signal) = match exit_rx.await {
            Ok(Ok(info)) => {
                let code = if info.signal.is_some() {
                    None
                } else {
                    i32::try_from(info.code).ok()
                };
                let state = SessionState::Exited {
                    code,
                    signal: info.signal.clone(),
                };
                (state, code, info.signal)
            }
            Ok(Err(e)) => {
                tracing::warn!(id = %session.id, error = %e, "wait failed");
                (SessionState::Ended, None, None)
            }
            Err(_) => (SessionState::Ended, None, None),
        };
        let remove = {
            let mut s = lock(&session.shared);
            s.state = state;
            s.pid = None;
            s.closing && !s.closed
        };
        tracing::info!(id = %session.id, ?code, ?signal, "session exited");
        self.emit(Event::SessionExited {
            id: session.id.clone(),
            code,
            signal,
        });
        if remove {
            self.remove(&session);
        }
    }

    fn remove(&self, session: &Arc<Session>) {
        {
            let mut s = lock(&session.shared);
            if s.closed {
                return;
            }
            s.closed = true;
            for sub in s.subscribers.drain(..) {
                sub.notify(&session.id, DetachReason::SessionClosed);
            }
        }
        lock(&self.sessions).remove(&session.id);
        tracing::info!(id = %session.id, "session closed");
        self.emit(Event::SessionClosed {
            id: session.id.clone(),
        });
    }

    /// All sessions, oldest first.
    pub(crate) fn list(&self) -> Vec<SessionInfo> {
        let sessions: Vec<Arc<Session>> = lock(&self.sessions).values().cloned().collect();
        let mut infos: Vec<SessionInfo> = sessions.iter().map(|s| s.info()).collect();
        infos.sort_by(|a, b| {
            a.created_at_ms
                .total_cmp(&b.created_at_ms)
                .then(a.id.cmp(&b.id))
        });
        infos
    }

    /// Attach `(conn, channel)` to a session, all or nothing.
    ///
    /// `permit` is a slot already reserved on the connection's outbound queue
    /// (the caller waits for it *before* calling, so no session lock is held
    /// while waiting). `respond` builds the attach response, which is
    /// sent through `permit` ahead of the replay and live output, all under
    /// the session lock so nothing is lost or reordered. On `Err` nothing was
    /// queued (the permit is released) and nothing was registered: the caller
    /// sends exactly one (error) response.
    pub(crate) fn attach(
        &self,
        id: &SessionId,
        conn: u64,
        channel: u32,
        permit: mpsc::OwnedPermit<Frame>,
        notices: &mpsc::UnboundedSender<Detached>,
        respond: impl FnOnce(TermSize) -> Result<Frame, RpcError>,
    ) -> Result<(), RpcError> {
        let session = self.get(id)?;
        let mut s = lock(&session.shared);
        if s.closed {
            return Err(not_found(id));
        }
        let response = respond(s.size)?;
        // The fresh queue always has room for the replay (checked at compile
        // time), so this cannot fail; still, bail out before sending anything.
        let (tx, rx) = mpsc::channel::<Vec<u8>>(SUBSCRIBER_QUEUE);
        for chunk in s.replay.make_contiguous().chunks(MAX_PTY_CHUNK) {
            tx.try_send(chunk.to_vec()).map_err(|_| {
                RpcError::new(
                    ErrorCode::InternalError,
                    "replay does not fit the channel queue",
                )
            })?;
        }
        // Infallible from here on.
        let out = permit.send(response);
        let (stop_tx, stop_rx) = oneshot::channel();
        tokio::spawn(forward(channel, rx, out, stop_rx));
        s.subscribers.push(Subscriber {
            conn,
            channel,
            tx,
            _stop: stop_tx,
            notices: notices.clone(),
        });
        Ok(())
    }

    /// Detach a channel (no-op if the session or channel is gone).
    pub(crate) fn detach(&self, id: &SessionId, conn: u64, channel: u32) {
        if let Ok(session) = self.get(id) {
            lock(&session.shared)
                .subscribers
                .retain(|sub| !(sub.conn == conn && sub.channel == channel));
        }
    }

    /// Write bytes to a session's PTY.
    pub(crate) fn write(&self, id: &SessionId, data: Vec<u8>) -> Result<(), RpcError> {
        let session = self.get(id)?;
        if !matches!(lock(&session.shared).state, SessionState::Running) {
            return Err(RpcError::new(
                ErrorCode::SessionNotRunning,
                format!("session {id} has exited"),
            ));
        }
        session.input.try_send(data).map_err(|e| match e {
            mpsc::error::TrySendError::Full(_) => RpcError::new(
                ErrorCode::LimitExceeded,
                format!("session {id} input queue is full (the process is not reading)"),
            ),
            mpsc::error::TrySendError::Closed(_) => RpcError::new(
                ErrorCode::SessionNotRunning,
                format!("session {id} input closed"),
            ),
        })
    }

    /// Resize a session's PTY.
    pub(crate) fn resize(&self, id: &SessionId, size: TermSize) -> Result<(), RpcError> {
        if !size.is_valid() {
            return Err(RpcError::new(
                ErrorCode::InvalidParams,
                "size must be non-zero",
            ));
        }
        let session = self.get(id)?;
        let running = {
            let mut s = lock(&session.shared);
            s.size = size;
            matches!(s.state, SessionState::Running)
        };
        if running {
            lock(&session.control)
                .resize(PtySize {
                    cols: size.cols,
                    rows: size.rows,
                })
                .map_err(|e| RpcError::new(ErrorCode::InternalError, e.to_string()))?;
        }
        Ok(())
    }

    /// Close a session. See `SessionCloseParams::force`.
    pub(crate) fn close(&self, id: &SessionId, force: bool) -> Result<(), RpcError> {
        let session = self.get(id)?;
        let running = {
            let mut s = lock(&session.shared);
            s.closing = true;
            matches!(s.state, SessionState::Running)
        };
        if running {
            if let Err(e) = lock(&session.killer).kill() {
                tracing::warn!(id = %id, error = %e, "hangup failed");
            }
            if force {
                self.remove(&session);
            }
        } else {
            self.remove(&session);
        }
        Ok(())
    }

    /// Hang up every session (daemon shutdown).
    pub(crate) fn shutdown(&self) {
        let sessions: Vec<Arc<Session>> = lock(&self.sessions).values().cloned().collect();
        for s in sessions {
            let _ = lock(&s.killer).kill();
        }
    }
}

fn spawn_reader(
    id: &SessionId,
    mut reader: Box<dyn Read + Send>,
    out_tx: mpsc::Sender<Vec<u8>>,
) -> std::io::Result<()> {
    std::thread::Builder::new()
        .name(format!("pty-read-{id}"))
        .spawn(move || {
            let mut buf = vec![0u8; READ_CHUNK];
            loop {
                match reader.read(&mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        if out_tx.blocking_send(buf[..n].to_vec()).is_err() {
                            break;
                        }
                    }
                }
            }
        })
        .map(drop)
}

fn spawn_writer(
    id: &SessionId,
    mut writer: Box<dyn Write + Send>,
    mut input_rx: mpsc::Receiver<Vec<u8>>,
) -> std::io::Result<()> {
    std::thread::Builder::new()
        .name(format!("pty-write-{id}"))
        .spawn(move || {
            while let Some(bytes) = input_rx.blocking_recv() {
                if writer
                    .write_all(&bytes)
                    .and_then(|()| writer.flush())
                    .is_err()
                {
                    break;
                }
            }
        })
        .map(drop)
}

/// Move one channel's queued output into its connection's outbound queue.
/// Ends as soon as the channel is detached (`stop` fires because its
/// [`Subscriber`] was dropped; whatever is still queued is discarded), or when
/// the connection is gone.
async fn forward(
    channel: u32,
    mut rx: mpsc::Receiver<Vec<u8>>,
    out: mpsc::Sender<Frame>,
    mut stop: oneshot::Receiver<()>,
) {
    loop {
        // `biased`: a detach wins over output that is ready at the same time.
        let data = tokio::select! {
            biased;
            _ = &mut stop => return,
            data = rx.recv() => match data {
                Some(data) => data,
                None => return,
            },
        };
        tokio::select! {
            biased;
            _ = &mut stop => return,
            sent = out.send(Frame::PtyOutput { channel, data }) => {
                if sent.is_err() {
                    return;
                }
            }
        }
    }
}

/// Append PTY output to the replay ring and queue it on every attached
/// channel; see the module docs for how full channels are handled.
async fn pump(session: Arc<Session>, mut out_rx: mpsc::Receiver<Vec<u8>>) {
    while let Some(chunk) = out_rx.recv().await {
        let blocked = queue_chunk(&session, &chunk);
        if blocked.is_empty() {
            continue;
        }
        // One deadline for all: total stall <= grace, however many are full.
        // Order does not matter: only this task fills the queues, so room
        // made before the deadline is still there when we get to it.
        let deadline = tokio::time::Instant::now() + SUBSCRIBER_STALL_GRACE;
        let mut slow = Vec::new();
        for (conn, channel, tx) in blocked {
            match tokio::time::timeout_at(deadline, tx.send(chunk.clone())).await {
                Ok(Ok(())) => {}
                // Forwarder gone: the connection is closing and detaches itself.
                Ok(Err(_)) => {}
                Err(_) => slow.push((conn, channel)),
            }
        }
        if !slow.is_empty() {
            detach_slow(&session, &slow);
        }
    }
    tracing::debug!(id = %session.id, "pty output closed");
}

/// Record `chunk` in the replay and try to queue it on every channel. Returns
/// the channels whose queue is full (they have not received it yet).
fn queue_chunk(session: &Session, chunk: &[u8]) -> Vec<(u64, u32, mpsc::Sender<Vec<u8>>)> {
    let mut s = lock(&session.shared);
    s.replay.extend(chunk);
    let excess = s.replay.len().saturating_sub(REPLAY_BYTES);
    s.replay.drain(..excess);
    let mut blocked = Vec::new();
    s.subscribers
        .retain(|sub| match sub.tx.try_send(chunk.to_vec()) {
            Ok(()) => true,
            Err(mpsc::error::TrySendError::Full(_)) => {
                blocked.push((sub.conn, sub.channel, sub.tx.clone()));
                true
            }
            // The forwarder is gone, so the connection is closing.
            Err(mpsc::error::TrySendError::Closed(_)) => false,
        });
    blocked
}

/// Detach channels that stayed full for the whole grace period and tell their
/// connections.
fn detach_slow(session: &Session, slow: &[(u64, u32)]) {
    let mut s = lock(&session.shared);
    s.subscribers.retain(|sub| {
        if !slow.contains(&(sub.conn, sub.channel)) {
            return true;
        }
        tracing::warn!(id = %session.id, conn = sub.conn, channel = sub.channel,
            "detaching slow channel (output queue stayed full)");
        sub.notify(&session.id, DetachReason::SlowConsumer);
        false
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    const WAIT: Duration = Duration::from_secs(60);

    fn params(cmd: &str) -> SessionCreateParams {
        SessionCreateParams {
            cwd: None,
            command: Some(vec!["/bin/sh".into(), "-c".into(), cmd.into()]),
            env: Default::default(),
            size: TermSize { cols: 80, rows: 24 },
        }
    }

    fn manager() -> Arc<SessionManager> {
        let (events, _) = broadcast::channel(64);
        SessionManager::new(events)
    }

    fn subscribers(mgr: &SessionManager, id: &SessionId) -> Vec<u32> {
        let session = mgr.get(id).unwrap();
        let s = lock(&session.shared);
        s.subscribers.iter().map(|sub| sub.channel).collect()
    }

    async fn wait_for_replay(mgr: &SessionManager, id: &SessionId, needle: &[u8]) {
        let session = mgr.get(id).unwrap();
        tokio::time::timeout(WAIT, async {
            loop {
                {
                    let mut s = lock(&session.shared);
                    if s.replay
                        .make_contiguous()
                        .windows(needle.len())
                        .any(|w| w == needle)
                    {
                        return;
                    }
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .unwrap();
    }

    fn response(_: TermSize) -> Result<Frame, RpcError> {
        Ok(Frame::Rpc("attach-response".into()))
    }

    /// Reserve a slot on `out` the way `Conn::attach` does.
    fn permit(out: &mpsc::Sender<Frame>) -> mpsc::OwnedPermit<Frame> {
        out.clone().try_reserve_owned().unwrap()
    }

    /// Drain `rx` until every sender is gone; returns the frames received.
    async fn drain_until_closed(rx: &mut mpsc::Receiver<Frame>) -> Vec<Frame> {
        let mut frames = Vec::new();
        tokio::time::timeout(WAIT, async {
            while let Some(f) = rx.recv().await {
                frames.push(f);
            }
        })
        .await
        .expect("forwarder did not stop");
        frames
    }

    #[tokio::test]
    async fn attach_is_all_or_nothing() {
        let mgr = manager();
        let info = mgr
            .create(params("printf replay-me; sleep 30"))
            .await
            .unwrap();
        wait_for_replay(&mgr, &info.id, b"replay-me").await;

        let (out, mut out_rx) = mpsc::channel::<Frame>(1);
        let (notices, _notices_rx) = mpsc::unbounded_channel();

        // Unknown session: nothing queued or registered, the slot is released.
        let err = mgr
            .attach(
                &SessionId("nope".into()),
                1,
                7,
                permit(&out),
                &notices,
                response,
            )
            .unwrap_err();
        assert_eq!(err.error_code(), Some(ErrorCode::SessionNotFound));
        assert_eq!(out.capacity(), 1, "the reserved slot must be released");
        assert!(out_rx.try_recv().is_err());

        // A failing response builder registers nothing either.
        let err = mgr
            .attach(&info.id, 1, 7, permit(&out), &notices, |_| {
                Err(RpcError::new(ErrorCode::InternalError, "boom"))
            })
            .unwrap_err();
        assert_eq!(err.message, "boom");
        assert_eq!(out.capacity(), 1, "the reserved slot must be released");
        assert!(out_rx.try_recv().is_err());
        assert!(subscribers(&mgr, &info.id).is_empty());

        // Success: the response goes through the reserved slot first, then
        // the replay on the channel.
        mgr.attach(&info.id, 1, 7, permit(&out), &notices, response)
            .unwrap();
        assert_eq!(subscribers(&mgr, &info.id), [7]);
        let first = tokio::time::timeout(WAIT, out_rx.recv()).await.unwrap();
        assert_eq!(first, Some(Frame::Rpc("attach-response".into())));
        match tokio::time::timeout(WAIT, out_rx.recv()).await.unwrap() {
            Some(Frame::PtyOutput { channel: 7, data }) => {
                assert!(String::from_utf8_lossy(&data).contains("replay-me"));
            }
            other => panic!("expected replay, got {other:?}"),
        }
        mgr.close(&info.id, true).unwrap();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn slow_channel_is_detached_without_stalling_others() {
        let mgr = manager();
        let info = mgr
            .create(params(
                "yes | head -c 16000000; echo; echo FORGE-DONE; sleep 30",
            ))
            .await
            .unwrap();

        // Slow: its outbound queue is never read.
        let (slow_out, mut slow_out_rx) = mpsc::channel::<Frame>(2);
        let (slow_notices, mut slow_notices_rx) = mpsc::unbounded_channel();
        mgr.attach(&info.id, 1, 1, permit(&slow_out), &slow_notices, response)
            .unwrap();
        // Only the forwarder keeps the queue open from now on.
        drop(slow_out);

        // Fast: drained continuously.
        let (fast_out, mut fast_out_rx) = mpsc::channel::<Frame>(1024);
        let (fast_notices, mut fast_notices_rx) = mpsc::unbounded_channel();
        mgr.attach(&info.id, 2, 1, permit(&fast_out), &fast_notices, response)
            .unwrap();
        let fast = tokio::spawn(async move {
            let mut tail: Vec<u8> = Vec::new();
            while let Some(frame) = fast_out_rx.recv().await {
                if let Frame::PtyOutput { data, .. } = frame {
                    tail.extend_from_slice(&data);
                    if tail.windows(10).any(|w| w == b"FORGE-DONE") {
                        return true;
                    }
                    let keep = tail.len().saturating_sub(16);
                    tail.drain(..keep);
                }
            }
            false
        });

        let notice = tokio::time::timeout(WAIT, slow_notices_rx.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            notice,
            Detached {
                id: info.id.clone(),
                channel: 1,
                reason: DetachReason::SlowConsumer,
            }
        );
        // The detach stopped the slow forwarder at once: the up to 1024
        // chunks still in its channel queue were dropped, not pushed on.
        let leftover = drain_until_closed(&mut slow_out_rx).await;
        assert!(
            leftover.len() <= 2,
            "a detached channel kept streaming: {} frames",
            leftover.len()
        );
        let fast_done = tokio::time::timeout(WAIT, fast).await;
        assert!(
            matches!(fast_done, Ok(Ok(true))),
            "the fast channel must see all output: {fast_done:?}, notice {:?}",
            fast_notices_rx.try_recv()
        );
        // Only the fast channel (conn 2) is still attached.
        {
            let session = mgr.get(&info.id).unwrap();
            let s = lock(&session.shared);
            let left: Vec<(u64, u32)> = s.subscribers.iter().map(|x| (x.conn, x.channel)).collect();
            assert_eq!(left, [(2, 1)]);
        }
        assert!(fast_notices_rx.try_recv().is_err());

        // Closing the session detaches the rest with `sessionClosed`.
        mgr.close(&info.id, true).unwrap();
        let notice = tokio::time::timeout(WAIT, fast_notices_rx.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(notice.reason, DetachReason::SessionClosed);
        assert_eq!(notice.channel, 1);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn detach_stops_forwarding_at_once() {
        let mgr = manager();
        let info = mgr.create(params("exec yes")).await.unwrap();
        // Small outbound queue that nobody reads yet, so output piles up in
        // the channel's own queue.
        let (out, mut out_rx) = mpsc::channel::<Frame>(4);
        let (notices, mut notices_rx) = mpsc::unbounded_channel();
        mgr.attach(&info.id, 1, 3, permit(&out), &notices, response)
            .unwrap();
        drop(out);
        // Wait until the channel queue holds a good backlog.
        let session = mgr.get(&info.id).unwrap();
        tokio::time::timeout(WAIT, async {
            loop {
                let queued = {
                    let s = lock(&session.shared);
                    s.subscribers
                        .first()
                        .map_or(0, |sub| SUBSCRIBER_QUEUE - sub.tx.capacity())
                };
                if queued >= 64 {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();

        mgr.detach(&info.id, 1, 3);
        assert!(subscribers(&mgr, &info.id).is_empty());
        // Only what was already in the outbound queue (response + 3 chunks)
        // arrives; the backlog is dropped and the forwarder ends.
        let frames = drain_until_closed(&mut out_rx).await;
        assert!(
            frames.len() <= 4,
            "got {} frames after detach",
            frames.len()
        );
        assert_eq!(frames.first(), Some(&Frame::Rpc("attach-response".into())));
        // A client detach is not reported back as a notice.
        assert!(notices_rx.try_recv().is_err());
        mgr.close(&info.id, true).unwrap();
    }

    #[tokio::test]
    async fn input_queue_is_bounded() {
        let mgr = manager();
        // The child never reads stdin, so the writer thread blocks once the
        // PTY input buffer is full and the queue fills up.
        let info = mgr.create(params("sleep 30")).await.unwrap();
        let chunk = vec![b'x'; 64 * 1024];
        let mut limited = None;
        for _ in 0..(INPUT_QUEUE * 4) {
            if let Err(e) = mgr.write(&info.id, chunk.clone()) {
                limited = Some(e);
                break;
            }
        }
        let e = limited.expect("input queue never filled");
        assert_eq!(e.error_code(), Some(ErrorCode::LimitExceeded));
        mgr.close(&info.id, true).unwrap();
    }
}
