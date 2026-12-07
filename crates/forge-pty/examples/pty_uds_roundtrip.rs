//! Spike B: PTY round-trip over a Unix domain socket.
//!
//! ```text
//! cargo run -p forge-pty --example pty_uds_roundtrip -- server /tmp/x.sock [-- prog args..]
//! cargo run -p forge-pty --example pty_uds_roundtrip -- client /tmp/x.sock
//! ```
//!
//! The server accepts ONE client, spawns `$SHELL` (or the given program) on a PTY and
//! bridges it to the socket. The client forwards stdin/stdout (raw mode via `stty` when
//! stdin is a terminal) and exits with the remote exit code.
//!
//! Wire format (spike-local, NOT the real protocol; see `forge-protocol` in Phase 1):
//! every frame is `[u8 kind][u32 BE len][payload]`.
//! - kind 0: JSON-RPC-2.0-shaped text. Client→server request `session.resize {cols,rows}`
//!   (response sent if it has an `id`); server→client notification `exit {code,signal}`.
//! - kind 1: PTY output, server→client.
//! - kind 2: PTY input, client→server.
//!
//! Open for Phase 1: handshake + protocol version, auth token, session ids / multiple
//! sessions per connection, detach/attach (here a client disconnect kills the child),
//! backpressure/throttling of output, SIGWINCH forwarding in the client.

use std::error::Error;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use forge_pty::{ExitInfo, PtySize, SpawnSpec};
use serde_json::{Value, json};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::{mpsc, oneshot};

pub(crate) type BoxError = Box<dyn Error + Send + Sync + 'static>;

pub(crate) const KIND_CONTROL: u8 = 0;
pub(crate) const KIND_OUTPUT: u8 = 1;
pub(crate) const KIND_INPUT: u8 = 2;
/// Upper bound on a single frame payload; larger frames are a protocol error.
pub(crate) const MAX_FRAME_LEN: u32 = 1 << 20;
/// How long to keep draining output after the child exited (a background
/// grandchild may still hold the tty open).
const OUTPUT_GRACE: Duration = Duration::from_millis(500);

/// Write one frame.
pub(crate) async fn write_frame<W: AsyncWrite + Unpin>(
    w: &mut W,
    kind: u8,
    payload: &[u8],
) -> std::io::Result<()> {
    let len = u32::try_from(payload.len())
        .ok()
        .filter(|l| *l <= MAX_FRAME_LEN)
        .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::InvalidInput, "frame too large"))?;
    let mut header = [0u8; 5];
    header[0] = kind;
    header[1..].copy_from_slice(&len.to_be_bytes());
    w.write_all(&header).await?;
    w.write_all(payload).await?;
    w.flush().await
}

/// Read one frame. `Ok(None)` on clean EOF at a frame boundary. Not cancel-safe:
/// call it from a dedicated task, not inside `select!`.
pub(crate) async fn read_frame<R: AsyncRead + Unpin>(
    r: &mut R,
) -> std::io::Result<Option<(u8, Vec<u8>)>> {
    let mut header = [0u8; 5];
    match r.read_exact(&mut header).await {
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(e) => return Err(e),
    }
    let len = u32::from_be_bytes([header[1], header[2], header[3], header[4]]);
    if len > MAX_FRAME_LEN {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "frame too large",
        ));
    }
    let mut payload = vec![0u8; len as usize];
    r.read_exact(&mut payload).await?;
    Ok(Some((header[0], payload)))
}

/// Build a `session.resize` request.
pub(crate) fn resize_request(id: u64, cols: u16, rows: u16) -> Vec<u8> {
    json!({"jsonrpc": "2.0", "id": id, "method": "session.resize",
           "params": {"cols": cols, "rows": rows}})
    .to_string()
    .into_bytes()
}

/// Result of serving one client.
#[derive(Debug)]
pub(crate) struct ServeOutcome {
    pub(crate) pid: Option<u32>,
    pub(crate) exit: ExitInfo,
}

/// Accept one client on `listener`, run `spec` on a PTY and bridge it until the child exits.
pub(crate) async fn serve_one(
    listener: UnixListener,
    spec: SpawnSpec,
) -> Result<ServeOutcome, BoxError> {
    let (stream, _) = listener.accept().await?;
    let (mut sock_rd, mut sock_wr) = stream.into_split();

    let pty = forge_pty::spawn(&spec)?;
    let forge_pty::SpawnedPty {
        control,
        mut reader,
        mut writer,
        mut child,
    } = pty;
    let pid = child.pid();
    let mut killer = child.killer();

    // PTY output: blocking reads on a dedicated thread.
    let (out_tx, mut out_rx) = mpsc::channel::<Vec<u8>>(64);
    std::thread::Builder::new()
        .name("pty-reader".into())
        .spawn(move || {
            let mut buf = vec![0u8; 16 * 1024];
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
        })?;

    // PTY input: blocking writes on a dedicated thread.
    let (in_tx, in_rx) = std::sync::mpsc::channel::<Vec<u8>>();
    std::thread::Builder::new()
        .name("pty-writer".into())
        .spawn(move || {
            while let Ok(bytes) = in_rx.recv() {
                if writer
                    .write_all(&bytes)
                    .and_then(|()| writer.flush())
                    .is_err()
                {
                    break;
                }
            }
        })?;

    // Child wait/reap.
    let (exit_tx, mut exit_rx) = oneshot::channel::<Result<ExitInfo, forge_pty::PtyError>>();
    std::thread::Builder::new()
        .name("pty-wait".into())
        .spawn(move || {
            let _ = exit_tx.send(child.wait());
        })?;

    // Socket reads in their own task (read_frame is not cancel-safe).
    let (frame_tx, mut frame_rx) = mpsc::channel::<std::io::Result<Option<(u8, Vec<u8>)>>>(64);
    let sock_task = tokio::spawn(async move {
        loop {
            let res = read_frame(&mut sock_rd).await;
            let stop = !matches!(res, Ok(Some(_)));
            if frame_tx.send(res).await.is_err() || stop {
                break;
            }
        }
    });

    let mut exit: Option<ExitInfo> = None;
    let mut output_done = false;
    let mut client_gone = false;
    let grace = tokio::time::sleep(Duration::MAX);
    tokio::pin!(grace);

    let result = loop {
        if let Some(info) = &exit
            && output_done
        {
            break Ok(info.clone());
        }
        tokio::select! {
            chunk = out_rx.recv(), if !output_done => match chunk {
                Some(bytes) => {
                    if !client_gone && write_frame(&mut sock_wr, KIND_OUTPUT, &bytes).await.is_err() {
                        client_gone = true;
                        let _ = killer.kill();
                    }
                }
                None => output_done = true,
            },
            res = &mut exit_rx, if exit.is_none() => match res {
                Ok(Ok(info)) => {
                    exit = Some(info);
                    grace.as_mut().reset(tokio::time::Instant::now() + OUTPUT_GRACE);
                }
                Ok(Err(e)) => break Err(BoxError::from(e)),
                Err(_) => break Err("wait thread vanished".into()),
            },
            () = &mut grace, if exit.is_some() => output_done = true,
            frame = frame_rx.recv(), if !client_gone => match frame {
                Some(Ok(Some((KIND_INPUT, bytes)))) => {
                    let _ = in_tx.send(bytes);
                }
                Some(Ok(Some((KIND_CONTROL, bytes)))) => {
                    if let Some(reply) = handle_control(&control, &bytes) {
                        let _ = write_frame(&mut sock_wr, KIND_CONTROL, &reply).await;
                    }
                }
                Some(Ok(Some((_, _)))) => {} // unknown kind from client: ignore
                Some(Ok(None)) | Some(Err(_)) | None => {
                    // Client disconnected. No detach in the spike: terminate the child.
                    client_gone = true;
                    let _ = killer.kill();
                }
            },
        }
    };

    drop(in_tx);
    sock_task.abort();
    let exit = result?;
    if !client_gone {
        let note = json!({"jsonrpc": "2.0", "method": "exit",
                          "params": {"code": exit.code, "signal": exit.signal}});
        let _ = write_frame(&mut sock_wr, KIND_CONTROL, note.to_string().as_bytes()).await;
        let _ = sock_wr.shutdown().await;
    }
    Ok(ServeOutcome { pid, exit })
}

/// Handle one control message; returns the JSON-RPC response to send, if any.
fn handle_control(control: &forge_pty::PtyControl, bytes: &[u8]) -> Option<Vec<u8>> {
    let msg: Value = match serde_json::from_slice(bytes) {
        Ok(v) => v,
        Err(_) => {
            return Some(error_reply(&Value::Null, -32700, "parse error"));
        }
    };
    let id = msg.get("id").cloned();
    let result: Result<Value, (i64, &str)> = match msg.get("method").and_then(Value::as_str) {
        Some("session.resize") => {
            let params = msg.get("params");
            let dim = |k: &str| {
                params
                    .and_then(|p| p.get(k))
                    .and_then(Value::as_u64)
                    .and_then(|v| u16::try_from(v).ok())
                    .filter(|v| *v > 0)
            };
            match (dim("cols"), dim("rows")) {
                (Some(cols), Some(rows)) => control
                    .resize(PtySize { cols, rows })
                    .map(|()| Value::Null)
                    .map_err(|_| (-32000, "resize failed")),
                _ => Err((-32602, "invalid params")),
            }
        }
        _ => Err((-32601, "method not found")),
    };
    let id = id?; // notifications get no reply
    Some(match result {
        Ok(v) => json!({"jsonrpc": "2.0", "id": id, "result": v})
            .to_string()
            .into_bytes(),
        Err((code, m)) => error_reply(&id, code, m),
    })
}

fn error_reply(id: &Value, code: i64, message: &str) -> Vec<u8> {
    json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": message}})
        .to_string()
        .into_bytes()
}

// ---------------------------------------------------------------------------------
// CLI
// ---------------------------------------------------------------------------------

/// Restores the saved `stty` state on drop.
struct RawMode {
    saved: String,
}

impl RawMode {
    /// Put the controlling tty in raw mode using `stty` (no extra deps). `None` if stdin
    /// is not a terminal or `stty` is unavailable.
    fn enable() -> Option<Self> {
        use std::io::IsTerminal;
        if !std::io::stdin().is_terminal() {
            return None;
        }
        let saved = stty(&["-g"])?;
        stty(&["raw", "-echo"])?;
        Some(Self {
            saved: saved.trim().to_owned(),
        })
    }
}

impl Drop for RawMode {
    fn drop(&mut self) {
        let _ = stty(&[self.saved.as_str()]);
    }
}

/// Run `stty` against the terminal on stdin; returns stdout on success.
fn stty(args: &[&str]) -> Option<String> {
    let out = std::process::Command::new("stty")
        .args(args)
        .stdin(std::process::Stdio::inherit())
        .stderr(std::process::Stdio::null())
        .output()
        .ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).into_owned())
}

fn local_size() -> Option<(u16, u16)> {
    let s = stty(&["size"])?;
    let mut it = s.split_whitespace().map(str::parse::<u16>);
    let rows = it.next()?.ok()?;
    let cols = it.next()?.ok()?;
    Some((cols, rows))
}

async fn run_client(sock: &Path) -> Result<i32, BoxError> {
    let stream = UnixStream::connect(sock).await?;
    let (mut rd, mut wr) = stream.into_split();
    let raw = RawMode::enable();

    if let Some((cols, rows)) = local_size() {
        write_frame(&mut wr, KIND_CONTROL, &resize_request(1, cols, rows)).await?;
    }

    // stdin -> socket. On stdin EOF keep the write half open: the server treats a
    // closed connection as "client gone" and kills the child, but piped input
    // (`printf 'cmd\nexit 3\n' | client`) must still run to completion.
    let stdin_task = tokio::spawn(async move {
        let mut stdin = tokio::io::stdin();
        let mut buf = vec![0u8; 4096];
        loop {
            match stdin.read(&mut buf).await {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    if write_frame(&mut wr, KIND_INPUT, &buf[..n]).await.is_err() {
                        return;
                    }
                }
            }
        }
        std::future::pending::<()>().await;
        drop(wr);
    });

    let mut stdout = tokio::io::stdout();
    let mut code = 1;
    while let Some((kind, payload)) = read_frame(&mut rd).await? {
        match kind {
            KIND_OUTPUT => {
                stdout.write_all(&payload).await?;
                stdout.flush().await?;
            }
            KIND_CONTROL => {
                let msg: Value = serde_json::from_slice(&payload)?;
                if msg.get("method").and_then(Value::as_str) == Some("exit") {
                    code = msg
                        .pointer("/params/code")
                        .and_then(Value::as_i64)
                        .and_then(|c| i32::try_from(c).ok())
                        .unwrap_or(1);
                    break;
                }
            }
            _ => {}
        }
    }
    stdin_task.abort();
    drop(raw);
    Ok(code)
}

async fn run_server(sock: PathBuf, cmd: Vec<String>) -> Result<i32, BoxError> {
    let listener = UnixListener::bind(&sock)?;
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&sock, std::fs::Permissions::from_mode(0o600))?;
    }
    let spec = match cmd.split_first() {
        Some((prog, args)) => {
            let mut s = SpawnSpec::new(prog);
            s.args = args.iter().map(Into::into).collect();
            s
        }
        None => SpawnSpec::user_shell(),
    };
    eprintln!("listening on {} ({:?})", sock.display(), spec.program);
    let outcome = serve_one(listener, spec).await;
    let _ = std::fs::remove_file(&sock);
    let outcome = outcome?;
    eprintln!("child {:?} exited: {:?}", outcome.pid, outcome.exit);
    Ok(i32::try_from(outcome.exit.code).unwrap_or(1))
}

fn usage() -> BoxError {
    "usage: pty_uds_roundtrip server <sock> [-- prog args..] | client <sock>".into()
}

#[tokio::main]
async fn main() -> Result<(), BoxError> {
    let mut args = std::env::args().skip(1);
    let mode = args.next().ok_or_else(usage)?;
    let sock = PathBuf::from(args.next().ok_or_else(usage)?);
    let rest: Vec<String> = args.skip_while(|a| a == "--").collect();
    let code = match mode.as_str() {
        "server" => run_server(sock, rest).await?,
        "client" => run_client(&sock).await?,
        _ => return Err(usage()),
    };
    std::process::exit(code);
}
