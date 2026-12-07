//! Spike B integration test: PTY <-> Unix socket round-trip, resize, exit code, reaping.
//!
//! Reuses the server and framing from `examples/pty_uds_roundtrip.rs` in-process, talking
//! to it over a real Unix domain socket in a throwaway temp dir.

#![allow(clippy::unwrap_used, clippy::expect_used)]

#[allow(dead_code)]
#[path = "../examples/pty_uds_roundtrip.rs"]
mod roundtrip;

use std::time::Duration;

use forge_pty::SpawnSpec;
use roundtrip::{KIND_CONTROL, KIND_INPUT, KIND_OUTPUT, read_frame, resize_request, write_frame};
use serde_json::Value;
use tokio::net::unix::{OwnedReadHalf, OwnedWriteHalf};
use tokio::net::{UnixListener, UnixStream};
use tokio::time::{Instant, timeout};

const STEP_TIMEOUT: Duration = Duration::from_secs(10);

struct Client {
    rd: OwnedReadHalf,
    wr: OwnedWriteHalf,
    /// All PTY output seen so far that has not been consumed by `expect_output`.
    output: String,
}

impl Client {
    async fn send_input(&mut self, s: &str) {
        write_frame(&mut self.wr, KIND_INPUT, s.as_bytes())
            .await
            .unwrap();
    }

    async fn next_frame(&mut self, deadline: Instant) -> Option<(u8, Vec<u8>)> {
        tokio::time::timeout_at(deadline, read_frame(&mut self.rd))
            .await
            .expect("timed out waiting for a frame")
            .unwrap()
    }

    /// Read output frames until `needle` appears; consume output up to and including it.
    async fn expect_output(&mut self, needle: &str) {
        let deadline = Instant::now() + STEP_TIMEOUT;
        loop {
            if let Some(pos) = self.output.find(needle) {
                self.output.drain(..pos + needle.len());
                return;
            }
            match self.next_frame(deadline).await {
                Some((KIND_OUTPUT, bytes)) => {
                    self.output.push_str(&String::from_utf8_lossy(&bytes))
                }
                Some((KIND_CONTROL, bytes)) => {
                    panic!(
                        "unexpected control frame while waiting for {needle:?}: {}",
                        String::from_utf8_lossy(&bytes)
                    )
                }
                Some(_) => {}
                None => panic!(
                    "EOF while waiting for {needle:?}; output so far: {:?}",
                    self.output
                ),
            }
        }
    }

    /// Read until a control frame arrives (skipping output) and return it as JSON.
    async fn expect_control(&mut self) -> Value {
        let deadline = Instant::now() + STEP_TIMEOUT;
        loop {
            match self.next_frame(deadline).await {
                Some((KIND_CONTROL, bytes)) => return serde_json::from_slice(&bytes).unwrap(),
                Some((KIND_OUTPUT, bytes)) => {
                    self.output.push_str(&String::from_utf8_lossy(&bytes))
                }
                Some(_) => {}
                None => panic!("EOF while waiting for a control frame"),
            }
        }
    }
}

/// A deterministic shell: plain `/bin/sh`, no rc files (`ENV` unset), fixed prompt.
fn test_shell() -> SpawnSpec {
    let mut spec = SpawnSpec::new("/bin/sh");
    spec.env_remove = vec!["ENV".into(), "BASH_ENV".into()];
    spec.env = vec![
        ("PS1".into(), "$ ".into()),
        ("TERM".into(), "xterm-256color".into()),
    ];
    spec
}

/// True if `pid` still exists (zombie or alive), per `ps` (portable to Linux and macOS).
fn process_exists(pid: u32) -> Option<String> {
    let out = std::process::Command::new("ps")
        .args(["-o", "stat=", "-p", &pid.to_string()])
        .output()
        .unwrap();
    let stat = String::from_utf8_lossy(&out.stdout).trim().to_owned();
    (out.status.success() && !stat.is_empty()).then_some(stat)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn pty_round_trip_resize_and_exit() {
    let dir = tempfile::tempdir().unwrap();
    let sock = dir.path().join("spike-b.sock");
    let listener = UnixListener::bind(&sock).unwrap();
    let server = tokio::spawn(roundtrip::serve_one(listener, test_shell()));

    let stream = timeout(STEP_TIMEOUT, UnixStream::connect(&sock))
        .await
        .unwrap()
        .unwrap();
    let (rd, wr) = stream.into_split();
    let mut c = Client {
        rd,
        wr,
        output: String::new(),
    };

    // (1) Echo round-trip. The tty echoes the command literally (`forge-$((1+1))`), so
    // `forge-2` can only come from the shell evaluating it.
    let t0 = Instant::now();
    c.send_input("echo forge-$((1+1))\n").await;
    c.expect_output("forge-2").await;
    eprintln!("echo round-trip (incl. shell startup): {:?}", t0.elapsed());

    // Steady-state latency: single command round-trip after the shell is up.
    let t1 = Instant::now();
    c.send_input("echo rt-$((2+3))\n").await;
    c.expect_output("rt-5").await;
    eprintln!("echo round-trip (warm): {:?}", t1.elapsed());

    // (2) Resize, wait for the ack, then ask the tty for its size.
    write_frame(&mut c.wr, KIND_CONTROL, &resize_request(7, 120, 40))
        .await
        .unwrap();
    let ack = c.expect_control().await;
    assert_eq!(ack["id"], 7, "unexpected reply: {ack}");
    assert!(ack.get("error").is_none(), "resize failed: {ack}");
    c.send_input("stty size\n").await;
    c.expect_output("40 120").await;

    // Invalid resize is rejected with a JSON-RPC error, not a crash.
    write_frame(
        &mut c.wr,
        KIND_CONTROL,
        br#"{"jsonrpc":"2.0","id":8,"method":"session.resize","params":{"cols":0}}"#,
    )
    .await
    .unwrap();
    let err = c.expect_control().await;
    assert_eq!(err["error"]["code"], -32602, "unexpected reply: {err}");

    // (3) Exit code propagates and the child is reaped.
    c.send_input("exit 3\n").await;
    let note = c.expect_control().await;
    assert_eq!(note["method"], "exit", "unexpected control: {note}");
    assert_eq!(note["params"]["code"], 3);

    let outcome = timeout(STEP_TIMEOUT, server)
        .await
        .expect("server did not finish")
        .unwrap()
        .unwrap();
    assert_eq!(outcome.exit.code, 3);
    let pid = outcome.pid.expect("child pid");
    assert_eq!(
        process_exists(pid),
        None,
        "child {pid} still in process table (zombie?)"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn client_disconnect_kills_and_reaps_child() {
    let dir = tempfile::tempdir().unwrap();
    let sock = dir.path().join("spike-b.sock");
    let listener = UnixListener::bind(&sock).unwrap();
    let server = tokio::spawn(roundtrip::serve_one(listener, test_shell()));

    let stream = UnixStream::connect(&sock).await.unwrap();
    let (rd, wr) = stream.into_split();
    let mut c = Client {
        rd,
        wr,
        output: String::new(),
    };
    c.send_input("echo up-$((4+4))\n").await;
    c.expect_output("up-8").await;
    drop(c);

    let outcome = timeout(STEP_TIMEOUT, server)
        .await
        .expect("server did not finish after client disconnect")
        .unwrap()
        .unwrap();
    assert!(
        outcome.exit.signal.is_some() || outcome.exit.code != 0,
        "child should have been killed: {:?}",
        outcome.exit
    );
    let pid = outcome.pid.expect("child pid");
    assert_eq!(process_exists(pid), None, "child {pid} not reaped");
}
