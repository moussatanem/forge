//! [`PtyHost`] over the session manager (D-040): a terminal agent's PTY is an
//! ordinary forged session tagged with the agent as owner, so clients watch
//! it with `session.attach` like any other terminal.

use std::sync::Arc;

use forge_agents::adapter::{AgentError, AgentId, PtyControl, PtyExit, PtyHost, PtyTap, SpawnSpec};
use forge_protocol::rpc::{ErrorCode, RpcError};
use forge_protocol::session::SessionId;
use forge_pty::PtySize;

use tokio::sync::oneshot;

use crate::session_mgr::{SessionExit, SessionManager};

/// Size used when the adapter does not ask for one.
const DEFAULT_SIZE: (u16, u16) = (120, 32);

fn pty_err(e: &RpcError) -> AgentError {
    AgentError::Pty(e.message.clone())
}

fn pty_exit(e: &SessionExit) -> PtyExit {
    PtyExit {
        code: e.code,
        signal: e.signal.as_deref().and_then(signal_number),
    }
}

/// Signal number for a name as reported by the PTY layer: `SIGTERM`,
/// `TERM` or the `strsignal` description (`Terminated`). Numbers come from
/// libc, so they are right on Linux and macOS alike.
fn signal_number(name: &str) -> Option<i32> {
    let n = name.trim();
    let n = n.strip_prefix("SIG").unwrap_or(n);
    let sig = match n.to_ascii_lowercase().as_str() {
        "hup" | "hangup" => libc::SIGHUP,
        "int" | "interrupt" => libc::SIGINT,
        "quit" => libc::SIGQUIT,
        "ill" | "illegal instruction" => libc::SIGILL,
        "trap" | "trace/breakpoint trap" => libc::SIGTRAP,
        "abrt" | "aborted" | "abort trap" => libc::SIGABRT,
        "bus" | "bus error" => libc::SIGBUS,
        "fpe" | "floating point exception" | "floating-point exception" => libc::SIGFPE,
        "kill" | "killed" => libc::SIGKILL,
        "usr1" | "user defined signal 1" => libc::SIGUSR1,
        "segv" | "segmentation fault" => libc::SIGSEGV,
        "usr2" | "user defined signal 2" => libc::SIGUSR2,
        "pipe" | "broken pipe" => libc::SIGPIPE,
        "alrm" | "alarm clock" => libc::SIGALRM,
        "term" | "terminated" => libc::SIGTERM,
        _ => return n.parse().ok(),
    };
    Some(sig)
}

/// Spawns agent PTYs as owned sessions.
#[derive(Debug, Clone)]
pub(crate) struct SessionPtyHost {
    sessions: Arc<SessionManager>,
}

impl SessionPtyHost {
    pub(crate) fn new(sessions: Arc<SessionManager>) -> Self {
        Self { sessions }
    }
}

impl PtyHost for SessionPtyHost {
    fn spawn(&self, spec: SpawnSpec, owner: AgentId) -> Result<PtyTap, AgentError> {
        if !spec.cwd.is_absolute() {
            return Err(AgentError::InvalidSpec(format!(
                "cwd {} is not absolute",
                spec.cwd.display()
            )));
        }
        let (cols, rows) = spec.size.unwrap_or(DEFAULT_SIZE);
        let mut pty_spec = forge_pty::SpawnSpec::new(spec.program.as_os_str());
        pty_spec.args = spec.args;
        pty_spec.env = spec.env;
        pty_spec.cwd = Some(spec.cwd);
        pty_spec.size = PtySize { cols, rows };
        let owned = self
            .sessions
            .spawn_owned(pty_spec, owner)
            .map_err(|e| pty_err(&e))?;
        let info = owned.info;
        let (exit_tx, exit_rx) = oneshot::channel();
        let session_exit = owned.exit;
        tokio::spawn(async move {
            // Err: status unknown; dropping `exit_tx` says so.
            if let Ok(e) = session_exit.await {
                let _ = exit_tx.send(pty_exit(&e));
            }
        });
        Ok(PtyTap {
            session_id: info.id.clone(),
            output: owned.tap,
            exit: exit_rx,
            control: Arc::new(SessionControl {
                sessions: self.sessions.clone(),
                id: info.id,
            }),
        })
    }
}

/// Input and lifecycle of one owned session.
#[derive(Debug)]
struct SessionControl {
    sessions: Arc<SessionManager>,
    id: SessionId,
}

impl PtyControl for SessionControl {
    fn write(&self, data: &[u8]) -> Result<(), AgentError> {
        self.sessions
            .write(&self.id, data.to_vec())
            .map_err(|e| match e.error_code() {
                Some(ErrorCode::SessionNotFound | ErrorCode::SessionNotRunning) => {
                    AgentError::NotRunning
                }
                _ => pty_err(&e),
            })
    }

    /// Same as a non-forced `session.close`: hang up; the session stays
    /// listed until the process exits. Closing a session that is already
    /// gone is not an error.
    fn close(&self) -> Result<(), AgentError> {
        match self.sessions.close(&self.id, false) {
            Ok(()) => Ok(()),
            Err(e) if e.error_code() == Some(ErrorCode::SessionNotFound) => Ok(()),
            Err(e) => Err(pty_err(&e)),
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use std::ffi::OsString;
    use std::path::PathBuf;
    use std::time::Duration;

    use forge_protocol::event::Event;
    use tokio::sync::broadcast;

    use super::*;

    const WAIT: Duration = Duration::from_secs(30);

    fn sh_spec(script: &str, cwd: PathBuf) -> SpawnSpec {
        SpawnSpec {
            program: "/bin/sh".into(),
            args: vec![OsString::from("-c"), OsString::from(script)],
            env: vec![(OsString::from("FORGE_TAP_TEST"), OsString::from("tap-env"))],
            cwd,
            size: Some((100, 30)),
        }
    }

    /// Reads the tap until `needle` shows up; tolerates lag.
    async fn read_until(tap: &mut broadcast::Receiver<Arc<[u8]>>, needle: &str) -> String {
        let mut seen = String::new();
        tokio::time::timeout(WAIT, async {
            loop {
                match tap.recv().await {
                    Ok(chunk) => {
                        seen.push_str(&String::from_utf8_lossy(&chunk));
                        if seen.contains(needle) {
                            return;
                        }
                    }
                    Err(broadcast::error::RecvError::Lagged(_)) => {}
                    Err(broadcast::error::RecvError::Closed) => {
                        panic!("tap closed before {needle:?}; saw {seen:?}")
                    }
                }
            }
        })
        .await
        .unwrap_or_else(|_| panic!("timed out waiting for {needle:?}; saw {seen:?}"));
        seen
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn spawn_read_write_close() {
        let (events, mut ev_rx) = broadcast::channel(64);
        let sessions = SessionManager::new(events);
        let host = SessionPtyHost::new(sessions.clone());
        let dir = tempfile::tempdir().unwrap();
        let owner = AgentId("agent-1".into());
        let mut tap = host
            .spawn(
                sh_spec(
                    "echo ready $FORGE_TAP_TEST; pwd -P; read line; echo got:$line; sleep 30",
                    dir.path().to_path_buf(),
                ),
                owner.clone(),
            )
            .unwrap();
        // Listed as an ordinary session tagged with its owner.
        let info = sessions
            .list()
            .into_iter()
            .find(|s| s.id == tap.session_id)
            .unwrap();
        assert_eq!(info.owner, Some(owner));
        assert_eq!(info.size.cols, 100);
        match ev_rx.recv().await.unwrap() {
            Event::SessionCreated { info } => assert!(info.owner.is_some()),
            other => panic!("unexpected {other:?}"),
        }
        // Env and cwd from the spec.
        let canon = std::fs::canonicalize(dir.path()).unwrap();
        let seen = read_until(&mut tap.output, &canon.display().to_string()).await;
        assert!(seen.contains("ready tap-env"), "{seen:?}");

        tap.control.write(b"hello\r").unwrap();
        read_until(&mut tap.output, "got:hello").await;

        // Close = non-forced session.close: hang up, then gone on exit.
        tap.control.close().unwrap();
        tokio::time::timeout(WAIT, async {
            while sessions.list().iter().any(|s| s.id == tap.session_id) {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .unwrap();
        // The tap ends with the output.
        tokio::time::timeout(WAIT, async {
            loop {
                match tap.output.recv().await {
                    Err(broadcast::error::RecvError::Closed) => return,
                    _ => continue,
                }
            }
        })
        .await
        .unwrap();
        // The real exit status follows (hung up: SIGHUP, or the shell's
        // own exit status if it handled the hangup).
        let exit = tokio::time::timeout(WAIT, tap.exit).await.unwrap().unwrap();
        assert!(
            exit.code.is_some() || exit.signal == Some(libc::SIGHUP),
            "{exit:?}"
        );
        // Idempotent close; writes to a gone session are NotRunning.
        tap.control.close().unwrap();
        assert!(matches!(
            tap.control.write(b"x"),
            Err(AgentError::NotRunning)
        ));
    }

    /// A tap nobody reads must not hold back the PTY or attached clients.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn unread_tap_never_blocks_output() {
        let (events, _ev) = broadcast::channel(64);
        let sessions = SessionManager::new(events);
        let host = SessionPtyHost::new(sessions.clone());
        let dir = tempfile::tempdir().unwrap();
        // ~8 MiB: far beyond the tap's capacity.
        let mut tap = host
            .spawn(
                sh_spec(
                    "yes | head -c 8000000; echo; echo TAP-DONE; sleep 30",
                    dir.path().to_path_buf(),
                ),
                AgentId("a".into()),
            )
            .unwrap();
        // Never read the tap until the process is done: wait for the marker
        // in the replay (the pump kept going).
        let id = tap.session_id.clone();
        tokio::time::timeout(Duration::from_secs(60), async {
            loop {
                if sessions.replay_contains(&id, b"TAP-DONE") {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("pump stalled behind an unread tap");
        // The tap lagged instead of blocking.
        assert!(matches!(
            tap.output.try_recv(),
            Err(broadcast::error::TryRecvError::Lagged(_))
        ));
        sessions.close(&id, true).unwrap();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn exit_status_after_last_output() {
        let (events, _ev) = broadcast::channel(64);
        let host = SessionPtyHost::new(SessionManager::new(events));
        let dir = tempfile::tempdir().unwrap();
        let mut tap = host
            .spawn(
                sh_spec("echo last-words; exit 7", dir.path().to_path_buf()),
                AgentId("a".into()),
            )
            .unwrap();
        // Output first, then the tap closes, then the status.
        read_until(&mut tap.output, "last-words").await;
        tokio::time::timeout(WAIT, async {
            while !matches!(
                tap.output.recv().await,
                Err(broadcast::error::RecvError::Closed)
            ) {}
        })
        .await
        .unwrap();
        let exit = tokio::time::timeout(WAIT, tap.exit).await.unwrap().unwrap();
        assert_eq!(
            exit,
            PtyExit {
                code: Some(7),
                signal: None
            }
        );

        let mut tap = host
            .spawn(
                sh_spec("kill -TERM $$", dir.path().to_path_buf()),
                AgentId("a".into()),
            )
            .unwrap();
        let exit = tokio::time::timeout(WAIT, &mut tap.exit)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            exit,
            PtyExit {
                code: None,
                signal: Some(libc::SIGTERM)
            }
        );
    }

    #[test]
    fn signal_names() {
        assert_eq!(signal_number("SIGHUP"), Some(libc::SIGHUP));
        assert_eq!(signal_number("Terminated"), Some(libc::SIGTERM));
        assert_eq!(signal_number("KILL"), Some(libc::SIGKILL));
        assert_eq!(signal_number("Segmentation fault"), Some(libc::SIGSEGV));
        assert_eq!(signal_number("12"), Some(12));
        assert_eq!(signal_number("weird"), None);
    }

    #[tokio::test]
    async fn spawn_errors() {
        let (events, _ev) = broadcast::channel(8);
        let host = SessionPtyHost::new(SessionManager::new(events));
        let e = host
            .spawn(
                sh_spec("true", PathBuf::from("relative")),
                AgentId("a".into()),
            )
            .unwrap_err();
        assert!(matches!(e, AgentError::InvalidSpec(_)), "{e}");
        let e = host
            .spawn(
                sh_spec("true", PathBuf::from("/definitely/not/here")),
                AgentId("a".into()),
            )
            .unwrap_err();
        assert!(matches!(e, AgentError::Pty(_)), "{e}");
        // Current-thread runtime: spawns inline, still works.
        let dir = tempfile::tempdir().unwrap();
        let mut tap = host
            .spawn(
                sh_spec("echo inline-ok", dir.path().to_path_buf()),
                AgentId("a".into()),
            )
            .unwrap();
        read_until(&mut tap.output, "inline-ok").await;
    }
}
