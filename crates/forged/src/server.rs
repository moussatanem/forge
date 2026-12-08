//! Daemon startup: directories, single-instance lock, token, socket, accept loop.

use std::fs::{File, OpenOptions};
use std::io::Write;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use forge_protocol::event::Event;
use tokio::net::UnixListener;
use tokio::sync::broadcast;

use crate::agent_mgr::{AgentManager, AgentOptions, builtin_registry};
use crate::agent_pty::SessionPtyHost;
use crate::inbox::{Inbox, MemoryRules};
use crate::paths::{Paths, ensure_private_dir, prepare_dir};
use crate::recorder_svc::RecorderSvc;
use crate::session_mgr::SessionManager;
use crate::ui_state::UiStateStore;
use crate::workspace::Workspace;

/// Capacity of the event broadcast channel.
const EVENT_CAPACITY: usize = 1024;

/// Shared daemon state.
pub(crate) struct Daemon {
    pub(crate) token: String,
    pub(crate) sessions: Arc<SessionManager>,
    pub(crate) agents: Arc<AgentManager>,
    pub(crate) workspace: Arc<Workspace>,
    pub(crate) recorder: Arc<RecorderSvc>,
    pub(crate) ui_state: UiStateStore,
    pub(crate) events: broadcast::Sender<Event>,
}

impl std::fmt::Debug for Daemon {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Daemon")
            .field("token", &"<redacted>")
            .field("sessions", &self.sessions)
            .field("agents", &self.agents)
            .field("ui_state", &self.ui_state)
            .finish_non_exhaustive()
    }
}

/// Startup errors.
#[derive(Debug, thiserror::Error)]
pub(crate) enum StartError {
    #[error("{0}")]
    Paths(#[from] crate::paths::PathError),
    #[error("another forged is already running (lock {0} is held)")]
    AlreadyRunning(String),
    #[error("{what} {path}: {source}")]
    Io {
        what: &'static str,
        path: String,
        #[source]
        source: std::io::Error,
    },
    #[error("cannot generate token: {0}")]
    Random(String),
}

fn io_err(what: &'static str, path: &Path) -> impl FnOnce(std::io::Error) -> StartError {
    let path = path.display().to_string();
    move |source| StartError::Io { what, path, source }
}

/// The agent manager with the built-in harnesses, in-memory approval rules,
/// agent terminals as owned sessions and worktrees under
/// `<data>/worktrees`.
pub(crate) fn new_agent_manager(
    events: &broadcast::Sender<Event>,
    sessions: &Arc<SessionManager>,
    data_dir: &Path,
) -> Arc<AgentManager> {
    let inbox = Arc::new(Inbox::new(Arc::new(MemoryRules::default()), events.clone()));
    AgentManager::new(
        events.clone(),
        inbox,
        Arc::new(builtin_registry(data_dir.join("npx"))),
        Arc::new(SessionPtyHost::new(sessions.clone())),
        AgentOptions {
            worktrees_dir: Some(data_dir.join("worktrees")),
            sessions: Some(sessions.clone()),
        },
    )
}

/// The workspace service: projects in `<data>/workspace`, worktrees under
/// `<data>/worktrees` (tests; `Server::start` uses the resolved paths).
#[cfg(test)]
pub(crate) async fn new_workspace(
    events: &broadcast::Sender<Event>,
    sessions: &Arc<SessionManager>,
    agents: &Arc<AgentManager>,
    data_dir: &Path,
) -> Arc<Workspace> {
    Workspace::new(
        events.clone(),
        sessions.clone(),
        agents.clone(),
        &data_dir.join("workspace"),
        data_dir.join("worktrees"),
    )
    .await
}

/// A bound, locked daemon ready to accept connections.
#[derive(Debug)]
pub(crate) struct Server {
    pub(crate) paths: Paths,
    pub(crate) daemon: Arc<Daemon>,
    listener: UnixListener,
    /// Held for the process lifetime; the OS releases the lock on exit.
    _lock: File,
}

/// 32 random bytes, hex-encoded.
fn new_token() -> Result<String, StartError> {
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes).map_err(|e| StartError::Random(e.to_string()))?;
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}

/// Write `contents` to `path` atomically with mode 0600.
fn write_private(path: &Path, contents: &[u8]) -> std::io::Result<()> {
    let tmp = path.with_extension("tmp");
    let _ = std::fs::remove_file(&tmp);
    let mut f = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&tmp)?;
    f.write_all(contents)?;
    f.sync_all()?;
    std::fs::rename(&tmp, path)
}

impl Server {
    /// Prepare directories, take the lock, write the token and bind the socket.
    pub(crate) async fn start(paths: Paths) -> Result<Self, StartError> {
        ensure_private_dir(&paths.runtime_dir).map_err(io_err("prepare", &paths.runtime_dir))?;
        prepare_dir(&paths.data_dir, paths.data_dir_from_user)
            .map_err(io_err("prepare", &paths.data_dir))?;

        let lock = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .open(&paths.lock)
            .map_err(io_err("open", &paths.lock))?;
        match lock.try_lock() {
            Ok(()) => {}
            Err(std::fs::TryLockError::WouldBlock) => {
                return Err(StartError::AlreadyRunning(paths.lock.display().to_string()));
            }
            Err(std::fs::TryLockError::Error(e)) => return Err(io_err("lock", &paths.lock)(e)),
        }

        let token = new_token()?;
        write_private(&paths.token, token.as_bytes()).map_err(io_err("write", &paths.token))?;

        // We hold the lock, so any existing socket file is stale.
        match std::fs::remove_file(&paths.socket) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(io_err("remove stale", &paths.socket)(e)),
        }
        let listener = UnixListener::bind(&paths.socket).map_err(io_err("bind", &paths.socket))?;
        std::fs::set_permissions(&paths.socket, std::fs::Permissions::from_mode(0o600))
            .map_err(io_err("chmod", &paths.socket))?;

        let (events, _) = broadcast::channel(EVENT_CAPACITY);
        let sessions = SessionManager::new(events.clone());
        let agents = new_agent_manager(&events, &sessions, &paths.data_dir);
        let workspace = Workspace::new(
            events.clone(),
            sessions.clone(),
            agents.clone(),
            &paths.workspace_dir,
            paths.worktrees_dir.clone(),
        )
        .await;
        let recorder =
            RecorderSvc::open(&paths.recorder_dir, paths.forks_dir.clone(), events.clone()).await;
        recorder.wire(&agents, &sessions);
        recorder.spawn_gc();
        let daemon = Arc::new(Daemon {
            token,
            agents,
            workspace,
            recorder,
            sessions,
            ui_state: UiStateStore::load(paths.ui_state.clone()).await,
            events,
        });
        Ok(Self {
            paths,
            daemon,
            listener,
            _lock: lock,
        })
    }

    /// Accept connections until `shutdown` resolves.
    pub(crate) async fn run(self, shutdown: impl std::future::Future<Output = ()>) {
        static NEXT_CONN: AtomicU64 = AtomicU64::new(1);
        tokio::pin!(shutdown);
        loop {
            tokio::select! {
                () = &mut shutdown => break,
                accepted = self.listener.accept() => match accepted {
                    Ok((stream, _)) => {
                        let id = NEXT_CONN.fetch_add(1, Ordering::Relaxed);
                        tokio::spawn(crate::conn::serve(stream, self.daemon.clone(), id));
                    }
                    Err(e) => {
                        tracing::warn!(error = %e, "accept failed");
                        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
                    }
                },
            }
        }
        tracing::info!("shutting down");
        self.daemon.agents.shutdown().await;
        self.daemon.recorder.shutdown().await;
        self.daemon.sessions.shutdown();
        let _ = std::fs::remove_file(&self.paths.socket);
        let _ = std::fs::remove_file(&self.paths.token);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn token_is_64_hex_chars_and_random() {
        let a = new_token().unwrap();
        let b = new_token().unwrap();
        assert_eq!(a.len(), 64);
        assert!(a.bytes().all(|c| c.is_ascii_hexdigit()));
        assert_ne!(a, b);
    }

    #[test]
    fn daemon_debug_redacts_token() {
        let (events, _) = broadcast::channel(1);
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let dir = tempfile::tempdir().unwrap();
        let sessions = SessionManager::new(events.clone());
        let agents = new_agent_manager(&events, &sessions, dir.path());
        let workspace = rt.block_on(new_workspace(&events, &sessions, &agents, dir.path()));
        let recorder = rt.block_on(RecorderSvc::open(
            &dir.path().join("recorder"),
            dir.path().join("forks"),
            events.clone(),
        ));
        let daemon = Daemon {
            token: "deadbeefsecret".into(),
            agents,
            workspace,
            recorder,
            sessions,
            ui_state: rt.block_on(UiStateStore::load(dir.path().join("ui.json"))),
            events,
        };
        let s = format!("{daemon:?}");
        assert!(!s.contains("deadbeefsecret"), "{s}");
        assert!(s.contains("<redacted>"), "{s}");
    }

    #[test]
    fn private_file_mode() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("t");
        write_private(&p, b"x").unwrap();
        write_private(&p, b"y").unwrap();
        assert_eq!(std::fs::read(&p).unwrap(), b"y");
        assert_eq!(
            std::fs::metadata(&p).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }
}
