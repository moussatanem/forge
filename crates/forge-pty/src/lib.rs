//! `forge-pty`: PTY management and headless terminal state for daemon sessions.
//!
//! Phase 0 (Spike B) API: a thin, blocking wrapper over `portable-pty` that spawns a
//! program on a fresh PTY and hands back its reader, writer, resize control and child
//! handle. Callers on an async runtime must move the blocking parts (`read`, `write`,
//! [`PtyChild::wait`]) onto dedicated threads or `spawn_blocking`.
//!
//! This is deliberately small; Phase 1 redesigns it (sessions, process groups, signals,
//! headless terminal state).

pub mod osc133;

use std::ffi::OsString;
use std::io::{Read, Write};
use std::path::PathBuf;

use portable_pty::{ChildKiller, CommandBuilder, MasterPty, native_pty_system};

/// Name of this crate, used in diagnostics.
pub const CRATE_NAME: &str = env!("CARGO_PKG_NAME");

/// Boxed error source coming from `portable-pty` (which reports `anyhow` errors).
type Source = Box<dyn std::error::Error + Send + Sync + 'static>;

/// Errors returned by this crate.
#[derive(Debug, thiserror::Error)]
pub enum PtyError {
    /// Opening the PTY pair failed.
    #[error("failed to open pty: {0}")]
    Open(#[source] Source),
    /// Spawning the child process on the PTY failed.
    #[error("failed to spawn {program:?}: {source}")]
    Spawn {
        /// Program that was being spawned.
        program: OsString,
        /// Underlying error.
        #[source]
        source: Source,
    },
    /// Obtaining the reader or writer side of the PTY master failed.
    #[error("failed to access pty master: {0}")]
    Io(#[source] Source),
    /// Resizing the PTY failed.
    #[error("failed to resize pty: {0}")]
    Resize(#[source] Source),
    /// Waiting for or signalling the child failed.
    #[error("child process error: {0}")]
    Child(#[from] std::io::Error),
}

/// Terminal size in character cells.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PtySize {
    /// Columns.
    pub cols: u16,
    /// Rows.
    pub rows: u16,
}

impl Default for PtySize {
    fn default() -> Self {
        Self { cols: 80, rows: 24 }
    }
}

impl From<PtySize> for portable_pty::PtySize {
    fn from(s: PtySize) -> Self {
        Self {
            rows: s.rows,
            cols: s.cols,
            pixel_width: 0,
            pixel_height: 0,
        }
    }
}

/// What to spawn on the PTY.
#[derive(Debug, Clone)]
pub struct SpawnSpec {
    /// Program to execute (looked up in `PATH` if not absolute).
    pub program: OsString,
    /// Arguments, excluding the program itself.
    pub args: Vec<OsString>,
    /// Working directory. `None` uses the daemon's current directory.
    pub cwd: Option<PathBuf>,
    /// Extra environment variables set on top of the inherited environment.
    pub env: Vec<(OsString, OsString)>,
    /// Inherited environment variables to remove.
    pub env_remove: Vec<OsString>,
    /// Initial terminal size.
    pub size: PtySize,
}

impl SpawnSpec {
    /// A spec for `program` with no arguments, inherited env and the default size.
    pub fn new(program: impl Into<OsString>) -> Self {
        Self {
            program: program.into(),
            args: Vec::new(),
            cwd: None,
            env: Vec::new(),
            env_remove: Vec::new(),
            size: PtySize::default(),
        }
    }

    /// The user's login shell from `$SHELL`, falling back to `/bin/sh`.
    pub fn user_shell() -> Self {
        let shell = std::env::var_os("SHELL")
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| OsString::from("/bin/sh"));
        Self::new(shell)
    }
}

/// How a child process ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExitInfo {
    /// Exit code. When the process was killed by a signal this is `1`
    /// (`portable-pty` convention) and [`ExitInfo::signal`] is set.
    pub code: u32,
    /// Name of the terminating signal, if any.
    pub signal: Option<String>,
}

/// Resize handle for the PTY master.
pub struct PtyControl {
    master: Box<dyn MasterPty + Send>,
}

impl std::fmt::Debug for PtyControl {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PtyControl").finish_non_exhaustive()
    }
}

impl PtyControl {
    /// Resize the terminal; the kernel delivers `SIGWINCH` to the foreground process group.
    pub fn resize(&self, size: PtySize) -> Result<(), PtyError> {
        self.master
            .resize(size.into())
            .map_err(|e| PtyError::Resize(e.into()))
    }

    /// Current terminal size as reported by the PTY.
    pub fn size(&self) -> Result<PtySize, PtyError> {
        let s = self.master.get_size().map_err(|e| PtyError::Io(e.into()))?;
        Ok(PtySize {
            cols: s.cols,
            rows: s.rows,
        })
    }
}

/// The spawned child process.
#[derive(Debug)]
pub struct PtyChild {
    child: Box<dyn portable_pty::Child + Send + Sync>,
}

impl PtyChild {
    /// OS process id, if still known.
    pub fn pid(&self) -> Option<u32> {
        self.child.process_id()
    }

    /// Block until the child exits and reap it (no zombie is left behind).
    pub fn wait(&mut self) -> Result<ExitInfo, PtyError> {
        let status = self.child.wait()?;
        Ok(ExitInfo {
            code: status.exit_code(),
            signal: status.signal().map(str::to_owned),
        })
    }

    /// Non-blocking check; reaps the child if it has exited.
    pub fn try_wait(&mut self) -> Result<Option<ExitInfo>, PtyError> {
        Ok(self.child.try_wait()?.map(|status| ExitInfo {
            code: status.exit_code(),
            signal: status.signal().map(str::to_owned),
        }))
    }

    /// A handle that can kill the child from another thread.
    pub fn killer(&self) -> PtyKiller {
        PtyKiller {
            inner: self.child.clone_killer(),
        }
    }
}

/// Kills the child from any thread. Still call [`PtyChild::wait`] to reap it.
#[derive(Debug)]
pub struct PtyKiller {
    inner: Box<dyn ChildKiller + Send + Sync>,
}

impl PtyKiller {
    /// Send `SIGHUP` to the child (leader pid only, no escalation, on Unix).
    /// Process-group kill with `SIGKILL` escalation is a Phase 1 task.
    pub fn kill(&mut self) -> Result<(), PtyError> {
        Ok(self.inner.kill()?)
    }
}

/// Everything produced by [`spawn`]. Each part can be moved to its own thread.
pub struct SpawnedPty {
    /// Resize control (owns the PTY master).
    pub control: PtyControl,
    /// Output from the child. Returns `Ok(0)` once the child side is closed.
    pub reader: Box<dyn Read + Send>,
    /// Input to the child.
    pub writer: Box<dyn Write + Send>,
    /// The child process.
    pub child: PtyChild,
}

impl std::fmt::Debug for SpawnedPty {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SpawnedPty")
            .field("control", &self.control)
            .field("child", &self.child)
            .finish_non_exhaustive()
    }
}

/// Open a PTY and spawn `spec` on it as a session leader with the PTY as its
/// controlling terminal (`portable-pty` calls `setsid` + `TIOCSCTTY` on Unix).
pub fn spawn(spec: &SpawnSpec) -> Result<SpawnedPty, PtyError> {
    let pair = native_pty_system()
        .openpty(spec.size.into())
        .map_err(|e| PtyError::Open(e.into()))?;

    let mut cmd = CommandBuilder::new(&spec.program);
    cmd.args(&spec.args);
    for key in &spec.env_remove {
        cmd.env_remove(key);
    }
    for (k, v) in &spec.env {
        cmd.env(k, v);
    }
    let cwd = match &spec.cwd {
        Some(dir) => Some(dir.clone()),
        None => std::env::current_dir().ok(),
    };
    if let Some(dir) = cwd {
        cmd.cwd(dir);
    }

    let child = pair.slave.spawn_command(cmd).map_err(|e| PtyError::Spawn {
        program: spec.program.clone(),
        source: e.into(),
    })?;
    // Drop our copy of the slave so the reader sees EOF once the child (and anything
    // it left holding the tty) is gone.
    drop(pair.slave);

    let reader = pair
        .master
        .try_clone_reader()
        .map_err(|e| PtyError::Io(e.into()))?;
    let writer = pair
        .master
        .take_writer()
        .map_err(|e| PtyError::Io(e.into()))?;

    Ok(SpawnedPty {
        control: PtyControl {
            master: pair.master,
        },
        reader,
        writer,
        child: PtyChild { child },
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crate_name_matches() {
        assert_eq!(CRATE_NAME, "forge-pty");
    }

    #[test]
    fn spawn_reports_exit_code_and_reaps() {
        let mut spec = SpawnSpec::new("/bin/sh");
        spec.args = vec!["-c".into(), "exit 7".into()];
        let mut pty = spawn(&spec).unwrap();
        let mut out = Vec::new();
        // Drains until EOF so the child is never blocked on a full PTY buffer.
        let _ = pty.reader.read_to_end(&mut out);
        let exit = pty.child.wait().unwrap();
        assert_eq!(exit.code, 7);
        assert_eq!(exit.signal, None);
    }

    #[test]
    fn resize_is_visible_via_get_size() {
        let mut spec = SpawnSpec::new("/bin/sh");
        spec.args = vec!["-c".into(), "exit 0".into()];
        let mut pty = spawn(&spec).unwrap();
        pty.control
            .resize(PtySize {
                cols: 132,
                rows: 50,
            })
            .unwrap();
        assert_eq!(
            pty.control.size().unwrap(),
            PtySize {
                cols: 132,
                rows: 50
            }
        );
        let mut out = Vec::new();
        let _ = pty.reader.read_to_end(&mut out);
        pty.child.wait().unwrap();
    }
}
