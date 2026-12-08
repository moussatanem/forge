//! End-to-end tests: spawn the real `forged` binary on a temp runtime dir and
//! talk to it over the socket with the protocol crate's codec.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use forge_protocol::PROTOCOL_VERSION;
use forge_protocol::event::{EVENT_METHOD, Event};
use forge_protocol::frame::{Frame, FrameDecoder};
use forge_protocol::rpc::{ErrorCode, RpcError, ServerMessage};
use forge_protocol::system::DaemonReady;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;
use tokio::process::{Child, Command};

const TIMEOUT: Duration = Duration::from_secs(10);

struct Daemon {
    child: Child,
    ready: DaemonReady,
    _dir: Option<tempfile::TempDir>,
}

impl Daemon {
    async fn start() -> Self {
        let dir = tempfile::Builder::new()
            .prefix("forged-test")
            .tempdir()
            .unwrap();
        let mut d = Self::start_in(dir.path()).await.unwrap();
        d._dir = Some(dir);
        d
    }

    async fn start_in(dir: &Path) -> Result<Self, String> {
        Self::launch(Command::new(env!("CARGO_BIN_EXE_forged")), dir).await
    }

    /// Run `cmd` (which must end up exec-ing forged) with the test environment.
    async fn launch(mut cmd: Command, dir: &Path) -> Result<Self, String> {
        common::isolate_path(&mut cmd, dir);
        let mut child = common::tie_to_test(&mut cmd)
            .env("FORGE_RUNTIME_DIR", dir)
            .env_remove("FORGE_DATA_DIR")
            .env("SHELL", "/bin/sh")
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let stdout = child.stdout.take().unwrap();
        let mut lines = BufReader::new(stdout).lines();
        match tokio::time::timeout(TIMEOUT, lines.next_line())
            .await
            .unwrap()
            .unwrap()
        {
            Some(line) => Ok(Self {
                ready: serde_json::from_str(&line).unwrap(),
                child,
                _dir: None,
            }),
            None => {
                let status = child.wait().await.unwrap();
                let mut err = String::new();
                child
                    .stderr
                    .take()
                    .unwrap()
                    .read_to_string(&mut err)
                    .await
                    .unwrap();
                Err(format!("{status}: {err}"))
            }
        }
    }

    fn token(&self) -> String {
        std::fs::read_to_string(&self.ready.token_path).unwrap()
    }

    async fn connect(&self) -> Client {
        Client::connect(Path::new(&self.ready.socket_path)).await
    }

    async fn client(&self) -> Client {
        let mut c = self.connect().await;
        c.hello(&self.token(), PROTOCOL_VERSION).await.unwrap();
        c
    }

    async fn stop(mut self) {
        let pid = self.child.id().unwrap();
        let _ = std::process::Command::new("kill")
            .arg("-TERM")
            .arg(pid.to_string())
            .status();
        let status = tokio::time::timeout(TIMEOUT, self.child.wait())
            .await
            .unwrap()
            .unwrap();
        assert!(status.success(), "forged exited with {status}");
    }
}

impl Drop for Daemon {
    fn drop(&mut self) {
        common::reap(&mut self.child);
    }
}

struct Client {
    stream: UnixStream,
    decoder: FrameDecoder,
    next_id: i64,
    events: Vec<Event>,
    output: std::collections::HashMap<u32, Vec<u8>>,
    closed: bool,
    /// Pause after every socket read (simulates a slow but live reader).
    read_delay: Option<Duration>,
    /// Count PTY output bytes instead of keeping them.
    discard_output: bool,
    output_bytes: usize,
}

impl Client {
    async fn connect(path: &Path) -> Self {
        Self {
            stream: UnixStream::connect(path).await.unwrap(),
            decoder: FrameDecoder::new(),
            next_id: 1,
            events: Vec::new(),
            output: Default::default(),
            closed: false,
            read_delay: None,
            discard_output: false,
            output_bytes: 0,
        }
    }

    async fn send(&mut self, frame: Frame) {
        self.stream
            .write_all(&frame.encode().unwrap())
            .await
            .unwrap();
    }

    /// Read one frame and file it; returns RPC responses.
    async fn pump(&mut self) -> Option<ServerMessage> {
        loop {
            if let Some(frame) = self.decoder.decode().unwrap() {
                match frame {
                    Frame::PtyOutput { channel, data } => {
                        self.output_bytes += data.len();
                        if !self.discard_output {
                            self.output.entry(channel).or_default().extend(data);
                        }
                        return None;
                    }
                    Frame::Rpc(text) => {
                        let msg: ServerMessage = serde_json::from_str(&text).unwrap();
                        if let ServerMessage::Notification(n) = &msg {
                            assert_eq!(n.method, EVENT_METHOD);
                            self.events
                                .push(serde_json::from_value(n.params.clone().unwrap()).unwrap());
                            return None;
                        }
                        return Some(msg);
                    }
                    Frame::PtyInput { .. } => panic!("daemon sent a pty-input frame"),
                }
            }
            let mut buf = vec![0u8; 64 * 1024];
            let n = tokio::time::timeout(TIMEOUT, self.stream.read(&mut buf))
                .await
                .expect("timed out waiting for the daemon")
                .unwrap();
            if n == 0 {
                self.closed = true;
                return None;
            }
            self.decoder.extend(&buf[..n]);
            if let Some(delay) = self.read_delay {
                tokio::time::sleep(delay).await;
            }
        }
    }

    async fn call(&mut self, method: &str, params: Value) -> Result<Value, RpcError> {
        let id = self.next_id;
        self.next_id += 1;
        let req = json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params});
        self.send(Frame::Rpc(req.to_string())).await;
        loop {
            match self.pump().await {
                Some(ServerMessage::Response(r)) => {
                    let r = serde_json::to_value(r).unwrap();
                    assert_eq!(r["id"], json!(id));
                    if let Some(e) = r.get("error") {
                        return Err(serde_json::from_value(e.clone()).unwrap());
                    }
                    return Ok(r["result"].clone());
                }
                Some(other) => panic!("unexpected {other:?}"),
                None if self.closed => panic!("connection closed while waiting for {method}"),
                None => {}
            }
        }
    }

    async fn hello(&mut self, token: &str, version: u32) -> Result<Value, RpcError> {
        self.call(
            "system.hello",
            json!({"protocolVersion": version, "client": {"name": "forged-test", "version": "0"}, "token": token}),
        )
        .await
    }

    async fn wait_output(&mut self, channel: u32, needle: &str) {
        let deadline = tokio::time::Instant::now() + TIMEOUT;
        loop {
            let out = self
                .output
                .get(&channel)
                .map(|o| String::from_utf8_lossy(o).into_owned());
            if out.as_deref().is_some_and(|o| o.contains(needle)) {
                return;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "no {needle:?} in output: {out:?}"
            );
            assert!(self.pump().await.is_none(), "unexpected response");
            assert!(!self.closed, "connection closed");
        }
    }

    async fn wait_event(&mut self, pred: impl Fn(&Event) -> bool) -> Event {
        loop {
            if let Some(pos) = self.events.iter().position(&pred) {
                return self.events.remove(pos);
            }
            assert!(self.pump().await.is_none(), "unexpected response");
            assert!(!self.closed, "connection closed");
        }
    }

    async fn expect_closed(&mut self) {
        while !self.closed {
            assert!(self.pump().await.is_none());
        }
    }
}

fn code(e: &RpcError) -> Option<ErrorCode> {
    e.error_code()
}

#[tokio::test]
async fn session_lifecycle_end_to_end() {
    let d = Daemon::start().await;
    let rt = PathBuf::from(&d.ready.socket_path);
    let meta = std::fs::metadata(&rt).unwrap();
    use std::os::unix::fs::PermissionsExt;
    assert_eq!(meta.permissions().mode() & 0o777, 0o600, "socket mode");
    let token_mode = std::fs::metadata(&d.ready.token_path)
        .unwrap()
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(token_mode, 0o600, "token mode");
    let dir_mode = std::fs::metadata(rt.parent().unwrap())
        .unwrap()
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(dir_mode, 0o700, "runtime dir mode");

    let mut c = d.connect().await;
    let hello = c.hello(&d.token(), PROTOCOL_VERSION).await.unwrap();
    assert_eq!(hello["protocolVersion"], json!(PROTOCOL_VERSION));
    assert_eq!(c.call("system.ping", json!({})).await.unwrap(), Value::Null);
    let subs = c
        .call("subscribe", json!({"topics": ["sessions"]}))
        .await
        .unwrap();
    assert_eq!(subs, json!({"topics": ["sessions"]}));

    let cwd = tempfile::tempdir().unwrap();
    let info = c
        .call(
            "session.create",
            json!({"command": ["/bin/sh"], "cwd": cwd.path(), "env": {"FORGE_T": "x"}, "size": {"cols": 80, "rows": 24}}),
        )
        .await
        .unwrap();
    let id = info["id"].as_str().unwrap().to_owned();
    assert_eq!(info["state"], json!({"kind": "running"}));
    assert_eq!(info["title"], "sh");
    assert!(info["pid"].as_u64().is_some());
    let created = c
        .wait_event(|e| matches!(e, Event::SessionCreated { .. }))
        .await;
    assert!(matches!(created, Event::SessionCreated { info } if info.id.0 == id));

    let attach = c.call("session.attach", json!({"id": id})).await.unwrap();
    let channel = u32::try_from(attach["channel"].as_u64().unwrap()).unwrap();
    assert_eq!(attach["size"], json!({"cols": 80, "rows": 24}));

    // A second client attached to the same session sees the same output.
    let mut c2 = d.client().await;
    let ch2 = c2.call("session.attach", json!({"id": id})).await.unwrap()["channel"]
        .as_u64()
        .unwrap();
    let ch2 = u32::try_from(ch2).unwrap();

    c.send(Frame::PtyInput {
        channel,
        data: b"echo hi\n".to_vec(),
    })
    .await;
    // "\nhi\r" is the command's output line, not the echoed input "echo hi".
    c.wait_output(channel, "\nhi\r").await;
    c2.wait_output(ch2, "\nhi\r").await;

    // Env and cwd reached the child; session.write works for text clients.
    c.call(
        "session.write",
        json!({"id": id, "data": "echo \"[$FORGE_T:$TERM]\"; pwd\n"}),
    )
    .await
    .unwrap();
    c.wait_output(channel, "[x:xterm-256color]").await;
    let cwd_real = cwd.path().canonicalize().unwrap();
    c.wait_output(channel, &cwd_real.display().to_string())
        .await;

    c.call(
        "session.resize",
        json!({"id": id, "size": {"cols": 100, "rows": 40}}),
    )
    .await
    .unwrap();
    c.send(Frame::PtyInput {
        channel,
        data: b"stty size\n".to_vec(),
    })
    .await;
    c.wait_output(channel, "40 100").await;
    let list = c.call("session.list", json!({})).await.unwrap();
    assert_eq!(list[0]["size"], json!({"cols": 100, "rows": 40}));

    c2.call("session.detach", json!({"channel": ch2}))
        .await
        .unwrap();
    let e = c2
        .call("session.detach", json!({"channel": ch2}))
        .await
        .unwrap_err();
    assert_eq!(code(&e), Some(ErrorCode::ChannelNotFound));

    c.send(Frame::PtyInput {
        channel,
        data: b"exit 3\n".to_vec(),
    })
    .await;
    let exited = c
        .wait_event(|e| matches!(e, Event::SessionExited { .. }))
        .await;
    assert!(
        matches!(&exited, Event::SessionExited { id: i, code: Some(3), signal: None } if i.0 == id),
        "{exited:?}"
    );
    let list = c.call("session.list", json!({})).await.unwrap();
    assert_eq!(list[0]["state"], json!({"kind": "exited", "code": 3}));
    let e = c
        .call("session.write", json!({"id": id, "data": "x"}))
        .await
        .unwrap_err();
    assert_eq!(code(&e), Some(ErrorCode::SessionNotRunning));

    c.call("session.close", json!({"id": id, "force": false}))
        .await
        .unwrap();
    c.wait_event(|e| matches!(e, Event::SessionClosed { id: i } if i.0 == id))
        .await;
    assert_eq!(c.call("session.list", json!({})).await.unwrap(), json!([]));
    let e = c
        .call("session.attach", json!({"id": id}))
        .await
        .unwrap_err();
    assert_eq!(code(&e), Some(ErrorCode::SessionNotFound));

    d.stop().await;
}

#[tokio::test]
async fn close_running_session_hangs_up() {
    let d = Daemon::start().await;
    let mut c = d.client().await;
    c.call("subscribe", json!({"topics": ["sessions"]}))
        .await
        .unwrap();
    let info = c
        .call(
            "session.create",
            json!({"command": ["/bin/sh"], "env": {}, "size": {"cols": 80, "rows": 24}}),
        )
        .await
        .unwrap();
    let id = info["id"].as_str().unwrap().to_owned();
    c.call("session.close", json!({"id": id, "force": false}))
        .await
        .unwrap();
    let exited = c
        .wait_event(|e| matches!(e, Event::SessionExited { .. }))
        .await;
    assert!(
        matches!(
            exited,
            Event::SessionExited {
                signal: Some(_),
                ..
            }
        ),
        "{exited:?}"
    );
    c.wait_event(|e| matches!(e, Event::SessionClosed { .. }))
        .await;
    assert_eq!(c.call("session.list", json!({})).await.unwrap(), json!([]));
    d.stop().await;
}

#[tokio::test]
async fn attach_replays_recent_output() {
    let d = Daemon::start().await;
    let mut c = d.client().await;
    let info = c
        .call(
            "session.create",
            json!({"command": ["/bin/sh", "-c", "echo replay-me; sleep 30"], "env": {}, "size": {"cols": 80, "rows": 24}}),
        )
        .await
        .unwrap();
    let id = info["id"].as_str().unwrap().to_owned();
    // Attach late from a fresh connection and still see the earlier output.
    tokio::time::sleep(Duration::from_millis(300)).await;
    let mut late = d.client().await;
    let ch = late
        .call("session.attach", json!({"id": id}))
        .await
        .unwrap()["channel"]
        .as_u64()
        .unwrap();
    late.wait_output(u32::try_from(ch).unwrap(), "replay-me")
        .await;
    c.call("session.close", json!({"id": id, "force": true}))
        .await
        .unwrap();
    d.stop().await;
}

#[tokio::test]
async fn bad_token_is_rejected_and_connection_closed() {
    let d = Daemon::start().await;
    let mut c = d.connect().await;
    let e = c
        .hello("not-the-token", PROTOCOL_VERSION)
        .await
        .unwrap_err();
    assert_eq!(code(&e), Some(ErrorCode::Unauthorized));
    c.expect_closed().await;
    d.stop().await;
}

#[tokio::test]
async fn wrong_version_is_rejected() {
    let d = Daemon::start().await;
    let mut c = d.connect().await;
    let e = c.hello(&d.token(), PROTOCOL_VERSION + 1).await.unwrap_err();
    assert_eq!(code(&e), Some(ErrorCode::IncompatibleVersion));
    assert_eq!(
        e.data.unwrap()["daemonProtocolVersion"],
        json!(PROTOCOL_VERSION)
    );
    c.expect_closed().await;
    d.stop().await;
}

#[tokio::test]
async fn methods_require_handshake_and_errors_are_typed() {
    let d = Daemon::start().await;
    let mut c = d.connect().await;
    let e = c.call("session.list", json!({})).await.unwrap_err();
    assert_eq!(code(&e), Some(ErrorCode::HandshakeRequired));
    c.hello(&d.token(), PROTOCOL_VERSION).await.unwrap();
    let e = c.call("nope.nope", json!({})).await.unwrap_err();
    assert_eq!(code(&e), Some(ErrorCode::MethodNotFound));
    let e = c
        .call("session.resize", json!({"id": 5}))
        .await
        .unwrap_err();
    assert_eq!(code(&e), Some(ErrorCode::InvalidParams));
    let e = c
        .call("session.create", json!({"command": ["/nonexistent/forge-test"], "env": {}, "size": {"cols": 80, "rows": 24}}))
        .await
        .unwrap_err();
    assert_eq!(code(&e), Some(ErrorCode::SpawnFailed));
    // Malformed JSON gets a parse error with a null id; the connection survives.
    c.send(Frame::Rpc("{not json".into())).await;
    match c.pump().await {
        Some(ServerMessage::Response(r)) => {
            let v = serde_json::to_value(r).unwrap();
            assert_eq!(v["id"], Value::Null);
            assert_eq!(v["error"]["code"], json!(ErrorCode::ParseError.code()));
        }
        other => panic!("{other:?}"),
    }
    assert_eq!(
        c.call("system.ping", Value::Null).await.unwrap(),
        Value::Null
    );
    d.stop().await;
}

#[tokio::test]
async fn ui_state_persists_across_restarts_and_single_instance() {
    let dir = tempfile::Builder::new()
        .prefix("forged-test")
        .tempdir()
        .unwrap();
    let d = Daemon::start_in(dir.path()).await.unwrap();
    let mut c = d.client().await;
    assert_eq!(
        c.call("ui.state.get", json!({"key": "layout"}))
            .await
            .unwrap(),
        Value::Null
    );
    c.call(
        "ui.state.set",
        json!({"key": "layout", "value": {"v": 1, "tabs": [1, 2]}}),
    )
    .await
    .unwrap();

    // A second daemon on the same runtime dir refuses to start.
    let err = Daemon::start_in(dir.path())
        .await
        .err()
        .expect("second daemon must fail");
    assert!(err.contains("already running"), "{err}");

    d.stop().await;
    let d = Daemon::start_in(dir.path()).await.unwrap();
    let mut c = d.client().await;
    assert_eq!(
        c.call("ui.state.get", json!({"key": "layout"}))
            .await
            .unwrap(),
        json!({"v": 1, "tabs": [1, 2]})
    );
    d.stop().await;
    assert!(dir.path().join("data/logs/forged.log").exists());
    assert!(
        !dir.path().join("forged.sock").exists(),
        "socket removed on shutdown"
    );
}

#[tokio::test]
async fn unauthenticated_connection_times_out() {
    let d = Daemon::start().await;
    let mut idle = d.connect().await;
    let started = tokio::time::Instant::now();
    // Never say hello: the daemon closes the connection after 10 s.
    let mut buf = [0u8; 64];
    let n = tokio::time::timeout(Duration::from_secs(30), idle.stream.read(&mut buf))
        .await
        .expect("connection not closed")
        .unwrap();
    assert_eq!(n, 0, "expected EOF");
    assert!(started.elapsed() >= Duration::from_secs(9));
    // Authenticated connections are not affected.
    let mut c = d.client().await;
    assert_eq!(c.call("system.ping", json!({})).await.unwrap(), Value::Null);
    d.stop().await;
}

#[tokio::test]
async fn stuck_client_is_detached_and_told() {
    let d = Daemon::start().await;
    let mut stuck = d.client().await;
    let info = stuck
        .call(
            "session.create",
            json!({"command": ["/bin/sh", "-c", "exec yes"], "size": {"cols": 80, "rows": 24}}),
        )
        .await
        .unwrap();
    let id = info["id"].as_str().unwrap().to_owned();
    let ch = stuck
        .call("session.attach", json!({"id": id}))
        .await
        .unwrap()["channel"]
        .as_u64()
        .unwrap();
    let ch = u32::try_from(ch).unwrap();
    // Stop reading: the socket, the outbound queue and the channel queue fill
    // within a moment, then the daemon waits its grace period (3 s).
    tokio::time::sleep(Duration::from_secs(10)).await;
    let ev = stuck
        .wait_event(|e| matches!(e, Event::SessionDetached { .. }))
        .await;
    assert_eq!(
        serde_json::to_value(&ev).unwrap(),
        json!({"kind": "sessionDetached", "id": id, "channel": ch, "reason": "slowConsumer"})
    );
    // The connection forgot the channel.
    let e = stuck
        .call("session.detach", json!({"channel": ch}))
        .await
        .unwrap_err();
    assert_eq!(code(&e), Some(ErrorCode::ChannelNotFound));
    // Re-attaching works and gets a new channel.
    let ch2 = stuck
        .call("session.attach", json!({"id": id}))
        .await
        .unwrap()["channel"]
        .as_u64()
        .unwrap();
    assert_ne!(ch2, u64::from(ch));
    stuck
        .call("session.close", json!({"id": id, "force": true}))
        .await
        .unwrap();
    d.stop().await;
}

/// One connection carries every tab: a flood on one channel keeps the shared
/// outbound queue full while the client reads slowly. Attaching to another
/// session must still succeed (it waits for room instead of failing).
#[tokio::test]
async fn attach_succeeds_while_another_channel_floods_a_slow_reader() {
    let d = Daemon::start().await;
    let mut c = d.client().await;
    let flood = c
        .call(
            "session.create",
            json!({"command": ["/bin/sh", "-c", "exec yes"], "size": {"cols": 80, "rows": 24}}),
        )
        .await
        .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let idle = c
        .call(
            "session.create",
            json!({"command": ["/bin/sh", "-c", "sleep 60"], "size": {"cols": 80, "rows": 24}}),
        )
        .await
        .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_owned();
    // Slow reader: 64 KiB per 20 ms, about 3 MB/s, far below what `yes` makes.
    c.discard_output = true;
    c.read_delay = Some(Duration::from_millis(20));
    c.call("session.attach", json!({"id": flood}))
        .await
        .unwrap();
    // Let the flood fill the outbound queue.
    tokio::time::sleep(Duration::from_millis(500)).await;
    for i in 0..5 {
        let r = c.call("session.attach", json!({"id": idle})).await;
        let ch = match r {
            Ok(v) => v["channel"].as_u64().unwrap(),
            Err(e) => panic!("attach {i} failed during the flood: {e:?}"),
        };
        c.call("session.detach", json!({"channel": ch}))
            .await
            .unwrap();
    }
    assert!(c.output_bytes > 0, "the flood must have been read");
    // The flood channel was slow, not stuck: it was never detached.
    assert!(
        !c.events
            .iter()
            .any(|e| matches!(e, Event::SessionDetached { .. })),
        "unexpected detach: {:?}",
        c.events
    );
    c.read_delay = None;
    for id in [&flood, &idle] {
        c.call("session.close", json!({"id": id, "force": true}))
            .await
            .unwrap();
    }
    d.stop().await;
}

#[tokio::test]
async fn ui_state_limits_are_typed_errors() {
    let d = Daemon::start().await;
    let mut c = d.client().await;
    for i in 0..256 {
        c.call("ui.state.set", json!({"key": format!("k{i}"), "value": i}))
            .await
            .unwrap();
    }
    let e = c
        .call("ui.state.set", json!({"key": "k256", "value": 1}))
        .await
        .unwrap_err();
    assert_eq!(code(&e), Some(ErrorCode::LimitExceeded));
    let e = c
        .call("ui.state.set", json!({"key": "x".repeat(300), "value": 1}))
        .await
        .unwrap_err();
    assert_eq!(code(&e), Some(ErrorCode::LimitExceeded));
    d.stop().await;
}

/// Descriptors leaked by the parent (e.g. Electron's) must not survive into
/// forged. `sh` opens fd 9 without close-on-exec and execs forged.
#[tokio::test]
async fn inherited_descriptors_are_closed() {
    let dir = tempfile::Builder::new()
        .prefix("forged-test")
        .tempdir()
        .unwrap();
    let marker = dir.path().join("inherited-marker");
    std::fs::write(&marker, b"x").unwrap();
    let mut cmd = Command::new("/bin/sh");
    cmd.arg("-c")
        .arg("exec \"$0\" 9<\"$1\"")
        .arg(env!("CARGO_BIN_EXE_forged"))
        .arg(&marker);
    let d = Daemon::launch(cmd, dir.path()).await.unwrap();
    let open = open_files(d.ready.pid);
    assert!(!open.is_empty(), "could not list forged's descriptors");
    let marker_name = marker.file_name().unwrap().to_string_lossy().into_owned();
    assert!(
        !open.iter().any(|p| p.contains(&marker_name)),
        "inherited descriptor still open: {open:?}"
    );
    d.stop().await;
}

/// Paths of the files `pid` has open.
#[cfg(target_os = "linux")]
fn open_files(pid: u32) -> Vec<String> {
    std::fs::read_dir(format!("/proc/{pid}/fd"))
        .unwrap()
        .filter_map(|e| std::fs::read_link(e.unwrap().path()).ok())
        .map(|p| p.display().to_string())
        .collect()
}

/// Paths of the files `pid` has open.
#[cfg(target_os = "macos")]
fn open_files(pid: u32) -> Vec<String> {
    let out = std::process::Command::new("lsof")
        .args(["-n", "-P", "-Fn", "-p", &pid.to_string()])
        .output()
        .unwrap();
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter_map(|l| l.strip_prefix('n'))
        .map(str::to_owned)
        .collect()
}

/// With `FORGE_EXIT_ON_STDIN_EOF=1` (set by the harness) the daemon shuts down
/// cleanly once its stdin pipe closes, as it does when the test process dies.
#[tokio::test]
async fn exits_when_stdin_closes() {
    let mut d = Daemon::start().await;
    let socket = PathBuf::from(&d.ready.socket_path);
    drop(d.child.stdin.take());
    let status = tokio::time::timeout(TIMEOUT, d.child.wait())
        .await
        .expect("forged kept running after stdin closed")
        .unwrap();
    assert!(status.success(), "forged exited with {status}");
    assert!(!socket.exists(), "socket left behind");
}
