//! macOS backend: generated Seatbelt profile launched through `/usr/bin/sandbox-exec`.
//!
//! `sandbox-exec` is marked deprecated in its man page (since macOS 10.12) but still ships and
//! works on current macOS; it is what Chromium, Bazel and the major coding-agent CLIs use. The
//! profile is passed inline (`-p`) rather than via a temp file (`-f`), so there is no file another
//! process could swap between writing and launching. If `sandbox_init` fails, `sandbox-exec`
//! exits non-zero without running the program, which is the fail-closed behaviour we need.

use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::process::Command;

use super::{ResolvedScope, SandboxBackend, SandboxError};

/// Absolute path; never resolved through `PATH`.
const SANDBOX_EXEC: &str = "/usr/bin/sandbox-exec";

pub(super) fn command(
    scope: &ResolvedScope,
    program: &OsStr,
) -> Result<(Command, SandboxBackend), SandboxError> {
    if !Path::new(SANDBOX_EXEC).is_file() {
        return Err(SandboxError::SeatbeltUnavailable(PathBuf::from(
            SANDBOX_EXEC,
        )));
    }
    let profile = scope.seatbelt_profile();
    let mut cmd = Command::new(SANDBOX_EXEC);
    cmd.arg("-p").arg(&profile.sbpl);
    for (name, path) in &profile.params {
        let mut kv = OsString::from(name);
        kv.push("=");
        kv.push(path);
        cmd.arg("-D").arg(kv);
    }
    cmd.arg(program);
    Ok((cmd, SandboxBackend::Seatbelt))
}
