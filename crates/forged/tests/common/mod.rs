//! Helpers shared by the `forged` integration tests: start the daemon so it
//! can never outlive the test process.
//!
//! Three layers:
//! - the daemon gets `FORGE_EXIT_ON_STDIN_EOF=1` and a pipe on its stdin, so
//!   it shuts down as soon as the test process dies, however it dies
//!   (panic, timeout, SIGKILL): the kernel closes the pipe;
//! - [`reap`] (called from the harnesses' `Drop`) sends SIGTERM, waits, then
//!   SIGKILLs, so a failed or panicking test still stops its daemon;
//! - tokio's `kill_on_drop` as a last resort.
//!
//! Test daemons also get a minimal `PATH` ([`isolate_path`]) so they can
//! never find, probe or launch a real coding agent installed on the machine.

#![allow(dead_code, clippy::unwrap_used, clippy::expect_used)]

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, Instant};

use tokio::process::{Child, Command};

/// How long [`reap`] waits after SIGTERM before SIGKILL.
const TERM_GRACE: Duration = Duration::from_secs(5);

/// Prepares `cmd` (which runs forged, possibly through `exec`) so the daemon
/// exits when the test process goes away.
pub(crate) fn tie_to_test(cmd: &mut Command) -> &mut Command {
    cmd.env("FORGE_EXIT_ON_STDIN_EOF", "1")
        .stdin(Stdio::piped())
        .kill_on_drop(true)
}

/// The only programs a test daemon finds on its `PATH`: what forged itself
/// runs (`git`) and what the test shells use. No harness.
const TOOLS: &[&str] = &[
    "sh", "git", "cat", "echo", "sleep", "yes", "env", "printf", "true", "false", "ls", "pwd",
    "kill", "stty", "tty", "head", "tail", "wc", "sed", "grep", "tr", "mkdir", "rm", "touch", "id",
    "uname", "sort",
];

/// Where `name` is on the test process's own `PATH`.
fn which(name: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path)
        .map(|d| d.join(name))
        .find(|p| std::fs::metadata(p).is_ok_and(|m| m.is_file()))
}

/// Creates `<dir>/bin` with links to [`TOOLS`] and returns it.
pub(crate) fn minimal_bin(dir: &Path) -> PathBuf {
    let bin = dir.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    for tool in TOOLS {
        if let Some(target) = which(tool) {
            let link = bin.join(tool);
            if !link.exists() {
                std::os::unix::fs::symlink(target, link).unwrap();
            }
        }
    }
    bin
}

/// Gives the daemon a `PATH` (and harness detection PATH,
/// `FORGE_HARNESS_PATH`) holding only [`TOOLS`], linked into `<dir>/bin`.
pub(crate) fn isolate_path<'a>(cmd: &'a mut Command, dir: &Path) -> &'a mut Command {
    let bin: OsString = minimal_bin(dir).into_os_string();
    cmd.env("PATH", &bin).env("FORGE_HARNESS_PATH", &bin)
}

/// Stops `child` if it is still running: SIGTERM, wait up to [`TERM_GRACE`],
/// then SIGKILL. Blocking; meant for `Drop`.
pub(crate) fn reap(child: &mut Child) {
    // `None`: already waited for.
    let Some(pid) = child.id() else {
        return;
    };
    if matches!(child.try_wait(), Ok(Some(_))) {
        return;
    }
    let _ = std::process::Command::new("kill")
        .arg("-TERM")
        .arg(pid.to_string())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
    let deadline = Instant::now() + TERM_GRACE;
    while Instant::now() < deadline {
        if !matches!(child.try_wait(), Ok(None)) {
            return;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    let _ = child.start_kill();
    let deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < deadline && matches!(child.try_wait(), Ok(None)) {
        std::thread::sleep(Duration::from_millis(20));
    }
}
