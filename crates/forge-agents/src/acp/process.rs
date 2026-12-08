//! Child process handling for stdio ACP agents: spawn in its own process
//! group, capture stderr in a ring buffer (and forward it in coalesced
//! chunks), and stop with escalation.

use std::collections::VecDeque;
use std::process::{ExitStatus, Stdio};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use forge_protocol::agent::AgentUpdate;
use tokio::io::AsyncReadExt;
use tokio::process::{Child, ChildStderr, ChildStdin, ChildStdout, Command};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;

use crate::adapter::{AgentError, AgentEvent, LaunchSpec};
use crate::procgroup::{self, Group, GroupSignal};

/// Bytes of stderr kept for the exit report.
const STDERR_RING_BYTES: usize = 64 * 1024;
/// Min time between two forwarded stderr updates.
const STDERR_FLUSH_EVERY: Duration = Duration::from_millis(250);
/// Most stderr bytes forwarded in one update; a flood beyond this between
/// two flushes keeps only its newest bytes (the ring keeps everything recent).
const STDERR_CHUNK_MAX: usize = 8 * 1024;
/// Max wait for the stderr reader to finish when the agent is gone (a
/// grandchild in another process group could keep the pipe open).
const STDERR_DRAIN_WAIT: Duration = Duration::from_millis(500);
/// Time between SIGTERM and SIGKILL.
pub(crate) const TERM_GRACE: Duration = Duration::from_secs(1);

/// Last bytes of a stream.
#[derive(Debug, Default)]
pub(crate) struct Ring {
    buf: VecDeque<u8>,
}

impl Ring {
    pub(crate) fn push(&mut self, data: &[u8]) {
        let data = if data.len() > STDERR_RING_BYTES {
            &data[data.len() - STDERR_RING_BYTES..]
        } else {
            data
        };
        let overflow = (self.buf.len() + data.len()).saturating_sub(STDERR_RING_BYTES);
        self.buf.drain(..overflow);
        self.buf.extend(data);
    }

    /// The buffered bytes as lossy UTF-8.
    pub(crate) fn text(&self) -> String {
        let (a, b) = self.buf.as_slices();
        let mut v = Vec::with_capacity(a.len() + b.len());
        v.extend_from_slice(a);
        v.extend_from_slice(b);
        String::from_utf8_lossy(&v).into_owned()
    }
}

pub(crate) type SharedRing = Arc<Mutex<Ring>>;

pub(crate) fn ring_text(r: &SharedRing) -> String {
    r.lock().unwrap_or_else(PoisonError::into_inner).text()
}

/// A spawned agent process.
#[derive(Debug)]
pub(crate) struct AgentProcess {
    pub(crate) child: Child,
    /// Pipes for the ACP transport; taken once by the actor.
    pub(crate) stdio: Option<(ChildStdin, ChildStdout)>,
    pub(crate) stderr_ring: SharedRing,
    /// The stderr reader; returns the text it did not forward yet.
    stderr_task: Option<JoinHandle<Option<String>>>,
    /// Process group (= child pid), if known and safe to signal.
    group: Group,
}

/// Spawns `spec` with piped stdio in a new process group and starts the
/// stderr reader, which forwards text as [`AgentUpdate::Stderr`] chunks (at
/// most one per 250 ms, each at most 8 KiB). The process runs in
/// `spec.process_cwd` when set, else in `spec.cwd`.
pub(crate) fn spawn(
    spec: &LaunchSpec,
    events: mpsc::Sender<AgentEvent>,
) -> Result<AgentProcess, AgentError> {
    if !spec.cwd.is_absolute() {
        return Err(AgentError::InvalidSpec(format!(
            "cwd must be absolute: {}",
            spec.cwd.display()
        )));
    }
    let process_cwd = spec.process_cwd.as_deref().unwrap_or(&spec.cwd);
    if !process_cwd.is_absolute() {
        return Err(AgentError::InvalidSpec(format!(
            "process cwd must be absolute: {}",
            process_cwd.display()
        )));
    }
    let mut cmd = Command::new(&spec.program);
    cmd.args(&spec.args)
        .envs(spec.env.iter().map(|(k, v)| (k, v)))
        .current_dir(process_cwd)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        // Last resort if the actor is dropped without a stop.
        .kill_on_drop(true);
    // Own process group so stop can signal the whole tree (killpg).
    procgroup::configure(&mut cmd);
    let mut child = cmd.spawn().map_err(AgentError::Spawn)?;
    let (Some(stdin), Some(stdout), Some(stderr)) =
        (child.stdin.take(), child.stdout.take(), child.stderr.take())
    else {
        return Err(AgentError::Protocol("child stdio not piped".to_owned()));
    };
    let group = Group::of(&child);
    let stderr_ring = SharedRing::default();
    let stderr_task = tokio::spawn(read_stderr(stderr, stderr_ring.clone(), events));
    Ok(AgentProcess {
        child,
        stdio: Some((stdin, stdout)),
        stderr_ring,
        stderr_task: Some(stderr_task),
        group,
    })
}

/// Stderr bytes waiting to be forwarded.
#[derive(Debug, Default)]
pub(crate) struct StderrBatch {
    buf: Vec<u8>,
    /// Bytes dropped from the front because a flood exceeded the cap.
    skipped: usize,
}

impl StderrBatch {
    pub(crate) fn push(&mut self, data: &[u8]) {
        self.buf.extend_from_slice(data);
        if self.buf.len() > STDERR_CHUNK_MAX {
            let cut = self.buf.len() - STDERR_CHUNK_MAX;
            self.buf.drain(..cut);
            self.skipped += cut;
        }
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.buf.is_empty() && self.skipped == 0
    }

    /// Takes the text to forward: up to the last complete line, or
    /// everything when there is no complete line or `all` is set (an
    /// unterminated line is not held back longer than one interval).
    pub(crate) fn take(&mut self, all: bool) -> Option<String> {
        if self.is_empty() {
            return None;
        }
        let end = match self.buf.iter().rposition(|&b| b == b'\n') {
            Some(i) if !all => i + 1,
            _ => self.buf.len(),
        };
        let bytes: Vec<u8> = self.buf.drain(..end).collect();
        let mut text = String::new();
        if self.skipped > 0 {
            text.push_str(&format!(
                "[{} bytes of stderr not shown]\n",
                std::mem::take(&mut self.skipped)
            ));
        }
        text.push_str(String::from_utf8_lossy(&bytes).trim_end_matches(['\n', '\r']));
        if text.is_empty() { None } else { Some(text) }
    }
}

/// Reads stderr into the ring and forwards it in coalesced chunks. Never
/// waits on the event channel (a full channel keeps the text pending, so
/// stderr keeps draining and the child never blocks on it). Returns the
/// text not forwarded when stderr closed; the actor sends it before
/// `Exited`, so `Exited` stays the last event.
async fn read_stderr(
    mut stderr: ChildStderr,
    ring: SharedRing,
    events: mpsc::Sender<AgentEvent>,
) -> Option<String> {
    let mut chunk = vec![0u8; 4096];
    let mut batch = StderrBatch::default();
    let mut next_flush = tokio::time::Instant::now();
    let mut events_open = true;
    loop {
        tokio::select! {
            r = stderr.read(&mut chunk) => match r {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    let data = &chunk[..n];
                    ring.lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .push(data);
                    if events_open {
                        batch.push(data);
                    }
                }
            },
            () = tokio::time::sleep_until(next_flush), if !batch.is_empty() => {
                match events.try_reserve() {
                    Ok(permit) => {
                        if let Some(text) = batch.take(false) {
                            permit.send(AgentEvent::Update(AgentUpdate::Stderr { text }));
                        }
                        next_flush = tokio::time::Instant::now() + STDERR_FLUSH_EVERY;
                    }
                    // Full: keep it and try again next interval.
                    Err(mpsc::error::TrySendError::Full(())) => {
                        next_flush = tokio::time::Instant::now() + STDERR_FLUSH_EVERY;
                    }
                    // Daemon shutting down: keep draining, forward nothing.
                    Err(mpsc::error::TrySendError::Closed(())) => {
                        events_open = false;
                        batch = StderrBatch::default();
                    }
                }
            }
        }
    }
    batch.take(true)
}

impl AgentProcess {
    fn signal_group(&mut self, sig: GroupSignal) {
        if self.group.is_known() {
            self.group.signal(sig);
        } else if sig == GroupSignal::Kill {
            // Unknown group (or no groups on this platform): at least kill
            // the leader.
            let _ = self.child.start_kill();
        }
    }

    fn group_alive(&self) -> bool {
        self.group.alive()
    }

    /// Waits (briefly) for the stderr reader to see EOF and returns the
    /// text it had not forwarded. Call after the process is gone.
    pub(crate) async fn stderr_leftover(&mut self) -> Option<String> {
        let mut task = self.stderr_task.take()?;
        match tokio::time::timeout(STDERR_DRAIN_WAIT, &mut task).await {
            Ok(Ok(left)) => left,
            Ok(Err(_)) => None,
            Err(_) => {
                // Pipe held open by an escaped grandchild: stop reading.
                task.abort();
                None
            }
        }
    }

    /// Stops the process after stdin has been closed by the caller.
    ///
    /// Graceful: wait `grace` for the leader to exit, then SIGTERM the group,
    /// wait [`TERM_GRACE`], then SIGKILL. The group is swept even when the
    /// leader exits on its own, so grandchildren do not outlive the agent.
    /// `force` skips straight to SIGKILL.
    pub(crate) async fn stop(&mut self, force: bool, grace: Duration) -> Option<ExitStatus> {
        let mut status = None;
        if !force {
            status = tokio::time::timeout(grace, self.child.wait())
                .await
                .ok()
                .and_then(Result::ok);
            if status.is_none() || self.group_alive() {
                self.signal_group(GroupSignal::Term);
                status = match status {
                    Some(s) => Some(s),
                    None => tokio::time::timeout(TERM_GRACE, self.child.wait())
                        .await
                        .ok()
                        .and_then(Result::ok),
                };
                let deadline = tokio::time::Instant::now() + TERM_GRACE;
                while self.group_alive() && tokio::time::Instant::now() < deadline {
                    tokio::time::sleep(Duration::from_millis(25)).await;
                }
            }
        }
        if status.is_none() || self.group_alive() {
            self.signal_group(GroupSignal::Kill);
        }
        match status {
            Some(s) => Some(s),
            None => self.child.wait().await.ok(),
        }
    }

    /// Waits for the leader to exit on its own (used after the agent closed
    /// stdout), then sweeps the group like [`AgentProcess::stop`].
    pub(crate) async fn reap(&mut self, grace: Duration) -> Option<ExitStatus> {
        self.stop(false, grace).await
    }
}

/// Exit code and signal of a status.
pub(crate) fn split_status(s: Option<ExitStatus>) -> (Option<i32>, Option<i32>) {
    let Some(s) = s else {
        return (None, None);
    };
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        (s.code(), s.signal())
    }
    #[cfg(not(unix))]
    {
        (s.code(), None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stderr_batch_coalesces_lines_and_holds_partial_ones() {
        let mut b = StderrBatch::default();
        assert_eq!(b.take(false), None);
        b.push(b"one\ntwo\nthr");
        assert_eq!(b.take(false).as_deref(), Some("one\ntwo"));
        // Only a partial line left: it goes out on the next interval.
        assert_eq!(b.take(false).as_deref(), Some("thr"));
        assert!(b.is_empty());
        b.push(b"x\r\n");
        assert_eq!(b.take(true).as_deref(), Some("x"));
        b.push(b"\n");
        assert_eq!(b.take(false), None, "blank output is not forwarded");
    }

    #[test]
    fn stderr_batch_caps_a_flood() {
        let mut b = StderrBatch::default();
        for i in 0..2000 {
            b.push(format!("line {i}\n").as_bytes());
        }
        let t = b.take(false).unwrap();
        assert!(t.len() <= STDERR_CHUNK_MAX + 64, "{}", t.len());
        assert!(t.starts_with('['), "{}", &t[..40]);
        assert!(t.contains("bytes of stderr not shown"));
        assert!(t.ends_with("line 1999"));
        assert!(b.is_empty());
    }

    #[test]
    fn ring_keeps_tail() {
        let mut r = Ring::default();
        r.push(b"hello ");
        r.push(b"world");
        assert_eq!(r.text(), "hello world");
        let big = vec![b'a'; STDERR_RING_BYTES + 10];
        r.push(&big);
        r.push(b"end");
        let t = r.text();
        assert_eq!(t.len(), STDERR_RING_BYTES);
        assert!(t.ends_with("aend"));
    }
}
