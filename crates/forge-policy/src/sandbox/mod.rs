//! Filesystem write-scope sandbox for agent processes.
//!
//! [`sandboxed_command`] builds a [`Command`] whose child can **read** the whole filesystem but
//! can **write** only below the directories in an [`FsWriteScope`] (plus a short, fixed list of
//! terminal device nodes). Enforcement is done by the OS, not by the harness:
//!
//! - **Linux:** Landlock, applied in the child between `fork` and `exec` (`pre_exec`). Requires
//!   Landlock ABI >= [`LANDLOCK_MIN_ABI`] (Linux 6.2+, `landlock` in the active LSM list).
//! - **macOS:** a generated Seatbelt (SBPL) profile, launched through `/usr/bin/sandbox-exec`.
//! - **Anything else:** [`SandboxError::UnsupportedOs`].
//!
//! The API fails closed: when the sandbox cannot be fully applied, it returns an error (or the
//! spawn fails) instead of running the program unsandboxed. Opting out (`allow_unsandboxed`) is a
//! policy-engine decision made by the caller, never a silent fallback in here.

use std::ffi::OsStr;
use std::fmt;
use std::path::{Path, PathBuf};
use std::process::Command;

mod seatbelt_profile;

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "macos")]
mod macos;

pub use seatbelt_profile::{SEATBELT_PARAM_PREFIX, SeatbeltProfile, seatbelt_profile};

/// Oldest Landlock ABI we accept. ABI 3 (Linux 6.2) is the first one that can deny `truncate(2)`
/// outside the scope; with ABI 1/2 an agent could still truncate any file it can read the path
/// of, which is a write escape.
pub const LANDLOCK_MIN_ABI: u32 = 3;

/// Newest Landlock ABI whose filesystem write rights we handle. Pinned (not "whatever the kernel
/// has") so behaviour is deterministic: newer kernels must not silently change what agents can do.
/// ABI 5 adds `IOCTL_DEV`. ABI 9 adds `RESOLVE_UNIX` (connecting to Unix sockets), which belongs
/// to the network/IPC part of the policy and is deliberately not handled here yet.
pub const LANDLOCK_TARGET_ABI: u32 = 5;

/// Device nodes that stay writable inside the Linux sandbox. Missing entries are skipped.
///
/// `/dev/null`, `/dev/zero`, `/dev/full`: used by shells, git and most build tools.
/// `/dev/tty`, `/dev/ptmx`, `/dev/pts`: the controlling terminal and nested PTYs (an agent running
/// `script`, `tmux` or node-pty). They grant no write access to regular files.
pub const LINUX_WRITABLE_DEVICES: &[&str] = &[
    "/dev/null",
    "/dev/zero",
    "/dev/full",
    "/dev/tty",
    "/dev/ptmx",
    "/dev/pts",
];

/// Which writable directories (and private temp dir) a sandboxed process gets.
///
/// Everything not listed is read-only for the child. An empty scope means "read-only everywhere"
/// (except the device nodes listed for the platform).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FsWriteScope {
    writable_dirs: Vec<PathBuf>,
    private_tmp: Option<PathBuf>,
}

impl FsWriteScope {
    /// An empty (read-only) scope.
    pub fn new() -> Self {
        Self::default()
    }

    /// Allows writes anywhere below `dir` (which must exist when the sandbox is built).
    #[must_use]
    pub fn allow_write(mut self, dir: impl Into<PathBuf>) -> Self {
        self.writable_dirs.push(dir.into());
        self
    }

    /// Gives the child a private, writable temp dir and points `TMPDIR` at it.
    ///
    /// The shared system temp dir (`/tmp`, `/var/folders/...`) is **not** writable: it would let
    /// an agent write next to other users' and other agents' files.
    ///
    /// macOS caveat: some programs ignore `TMPDIR` and ask the OS for the per-user temp dir
    /// (`confstr(_CS_DARWIN_USER_TEMP_DIR)`, e.g. BSD `mktemp` called without a template). Their
    /// temp writes go to `/var/folders/.../T` and are denied by the sandbox, by design.
    #[must_use]
    pub fn private_tmp(mut self, dir: impl Into<PathBuf>) -> Self {
        self.private_tmp = Some(dir.into());
        self
    }

    /// Canonicalizes every path and checks it is an existing directory.
    ///
    /// Canonical paths matter on macOS: Seatbelt matches resolved paths (`/tmp` is really
    /// `/private/tmp`). Landlock works on file descriptors, so it is unaffected either way.
    fn resolve(&self) -> Result<ResolvedScope, SandboxError> {
        let canon = |p: &Path| -> Result<PathBuf, SandboxError> {
            let c = p.canonicalize().map_err(|e| SandboxError::InvalidScope {
                path: p.to_path_buf(),
                reason: e.to_string(),
            })?;
            if !c.is_dir() {
                return Err(SandboxError::InvalidScope {
                    path: p.to_path_buf(),
                    reason: "not a directory".to_owned(),
                });
            }
            Ok(c)
        };
        let mut writable_dirs = self
            .writable_dirs
            .iter()
            .map(|p| canon(p))
            .collect::<Result<Vec<_>, _>>()?;
        let private_tmp = self.private_tmp.as_deref().map(canon).transpose()?;
        if let Some(t) = &private_tmp {
            writable_dirs.push(t.clone());
        }
        Ok(ResolvedScope {
            writable_dirs,
            private_tmp,
        })
    }
}

/// A scope whose paths are canonical, existing directories. `writable_dirs` includes the private
/// temp dir.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ResolvedScope {
    pub(crate) writable_dirs: Vec<PathBuf>,
    pub(crate) private_tmp: Option<PathBuf>,
}

/// Which OS mechanism enforces the sandbox.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SandboxBackend {
    /// Linux Landlock.
    Landlock {
        /// ABI version reported by the running kernel.
        kernel_abi: u32,
        /// ABI whose write rights are actually handled (`min(kernel_abi, LANDLOCK_TARGET_ABI)`).
        handled_abi: u32,
    },
    /// macOS Seatbelt via `sandbox-exec`.
    Seatbelt,
}

/// What was applied, for the flight recorder (`policy_decision` step) and the UI.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SandboxReport {
    /// Enforcement mechanism.
    pub backend: SandboxBackend,
    /// Canonical writable directories (private temp dir included).
    pub writable_dirs: Vec<PathBuf>,
    /// Private temp dir exported as `TMPDIR`, if any.
    pub private_tmp: Option<PathBuf>,
}

/// Landlock availability on the running kernel.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LandlockSupport {
    /// Kernel built without Landlock (`ENOSYS`).
    NotImplemented,
    /// Landlock built in but not enabled at boot (`EOPNOTSUPP`): not in the `lsm=` list.
    NotEnabled,
    /// Landlock usable with this ABI version.
    Available {
        /// ABI version reported by `landlock_create_ruleset(..., LANDLOCK_CREATE_RULESET_VERSION)`.
        abi: u32,
    },
}

impl fmt::Display for LandlockSupport {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotImplemented => f.write_str("not built into this kernel"),
            Self::NotEnabled => f.write_str("built in but not enabled (add `landlock` to `lsm=`)"),
            Self::Available { abi } => write!(f, "available, ABI {abi}"),
        }
    }
}

/// Outcome reported by the kernel after the ruleset was applied to the child.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Enforcement {
    /// Every requested restriction is enforced.
    Full,
    /// Only some restrictions are enforced (best-effort downgrade).
    Partial,
    /// Nothing is enforced.
    None,
}

/// Errors from building or applying a sandbox. Every variant means "do not start the agent".
#[derive(Debug, thiserror::Error)]
pub enum SandboxError {
    /// A writable path is missing or not a directory.
    #[error("invalid sandbox scope path {path:?}: {reason}")]
    InvalidScope {
        /// The path as given.
        path: PathBuf,
        /// Why it was rejected.
        reason: String,
    },
    /// Landlock cannot be used at all.
    #[error("Landlock is {0}; refusing to start the agent unsandboxed")]
    LandlockUnavailable(LandlockSupport),
    /// Landlock is too old to confine writes completely.
    #[error(
        "Landlock ABI {found} is too old (need >= {required}, Linux 6.2+); \
         refusing to start the agent unsandboxed"
    )]
    LandlockAbiTooOld {
        /// ABI reported by the kernel.
        found: u32,
        /// Minimum ABI accepted.
        required: u32,
    },
    /// The kernel applied the ruleset only partially, or not at all.
    #[error("sandbox not fully enforced ({0:?}); refusing to start the agent")]
    NotFullyEnforced(Enforcement),
    /// `no_new_privs` could not be set, so setuid binaries could escape the sandbox.
    #[error("could not set no_new_privs; refusing to start the agent")]
    NoNewPrivs,
    /// Building the Landlock ruleset failed.
    #[error("building the Landlock ruleset failed: {0}")]
    Landlock(String),
    /// `sandbox-exec` is missing (macOS).
    #[error("{0} not found; refusing to start the agent unsandboxed")]
    SeatbeltUnavailable(PathBuf),
    /// The program name would be parsed as an option by the launcher.
    #[error("program name {0:?} must not start with '-'")]
    InvalidProgram(String),
    /// No sandbox backend exists for this OS.
    #[error("no sandbox backend for this operating system; refusing to start the agent")]
    UnsupportedOs,
}

/// Maps the detected Landlock support to the ABI whose rights we will handle, or fails closed.
pub fn check_landlock_support(support: LandlockSupport) -> Result<u32, SandboxError> {
    match support {
        LandlockSupport::NotImplemented | LandlockSupport::NotEnabled => {
            Err(SandboxError::LandlockUnavailable(support))
        }
        LandlockSupport::Available { abi } if abi < LANDLOCK_MIN_ABI => {
            Err(SandboxError::LandlockAbiTooOld {
                found: abi,
                required: LANDLOCK_MIN_ABI,
            })
        }
        LandlockSupport::Available { abi } => Ok(abi.min(LANDLOCK_TARGET_ABI)),
    }
}

/// Accepts only a fully enforced ruleset with `no_new_privs` set. Allocation-free on every path,
/// so it is safe to call between `fork` and `exec`.
pub fn check_enforcement(enforcement: Enforcement, no_new_privs: bool) -> Result<(), SandboxError> {
    match enforcement {
        Enforcement::Full if no_new_privs => Ok(()),
        Enforcement::Full => Err(SandboxError::NoNewPrivs),
        other => Err(SandboxError::NotFullyEnforced(other)),
    }
}

/// Detects Landlock support on the running kernel. Always `NotImplemented` off Linux.
pub fn detect_landlock() -> LandlockSupport {
    #[cfg(target_os = "linux")]
    {
        linux::detect()
    }
    #[cfg(not(target_os = "linux"))]
    {
        LandlockSupport::NotImplemented
    }
}

/// Builds a [`Command`] that runs `program` confined to `scope`.
///
/// Add arguments, env and the working directory to the returned command as usual. On Linux the
/// sandbox is applied when the command is spawned; if the kernel does not fully enforce it, the
/// spawn fails (`ENOTSUP` / `EPERM`) and nothing runs. On macOS the command is
/// `/usr/bin/sandbox-exec -p <profile> -D ... <program>`, and `sandbox-exec` itself refuses to
/// exec the program if the profile cannot be applied.
///
/// Inherited file descriptors are not re-checked by either backend: callers must not pass
/// writable descriptors to files outside the scope (std's `Command` marks its own fds
/// close-on-exec).
pub fn sandboxed_command(
    scope: &FsWriteScope,
    program: impl AsRef<OsStr>,
) -> Result<(Command, SandboxReport), SandboxError> {
    let program = program.as_ref();
    if program.as_encoded_bytes().first() == Some(&b'-') {
        return Err(SandboxError::InvalidProgram(
            program.to_string_lossy().into_owned(),
        ));
    }
    let resolved = scope.resolve()?;
    let (mut cmd, backend) = platform_command(&resolved, program)?;
    if let Some(tmp) = &resolved.private_tmp {
        cmd.env("TMPDIR", tmp);
    }
    Ok((
        cmd,
        SandboxReport {
            backend,
            writable_dirs: resolved.writable_dirs,
            private_tmp: resolved.private_tmp,
        },
    ))
}

#[cfg(target_os = "linux")]
fn platform_command(
    scope: &ResolvedScope,
    program: &OsStr,
) -> Result<(Command, SandboxBackend), SandboxError> {
    linux::command(scope, program)
}

#[cfg(target_os = "macos")]
fn platform_command(
    scope: &ResolvedScope,
    program: &OsStr,
) -> Result<(Command, SandboxBackend), SandboxError> {
    macos::command(scope, program)
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn platform_command(
    _scope: &ResolvedScope,
    _program: &OsStr,
) -> Result<(Command, SandboxBackend), SandboxError> {
    Err(SandboxError::UnsupportedOs)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn landlock_missing_or_disabled_fails_closed() {
        for s in [LandlockSupport::NotImplemented, LandlockSupport::NotEnabled] {
            assert!(matches!(
                check_landlock_support(s),
                Err(SandboxError::LandlockUnavailable(x)) if x == s
            ));
        }
    }

    #[test]
    fn landlock_abi_below_minimum_fails_closed() {
        for abi in 0..LANDLOCK_MIN_ABI {
            assert!(matches!(
                check_landlock_support(LandlockSupport::Available { abi }),
                Err(SandboxError::LandlockAbiTooOld { found, required })
                    if found == abi && required == LANDLOCK_MIN_ABI
            ));
        }
    }

    #[test]
    fn landlock_abi_is_capped_at_target() {
        assert_eq!(
            check_landlock_support(LandlockSupport::Available { abi: 3 }).ok(),
            Some(3)
        );
        assert_eq!(
            check_landlock_support(LandlockSupport::Available {
                abi: LANDLOCK_TARGET_ABI
            })
            .ok(),
            Some(LANDLOCK_TARGET_ABI)
        );
        assert_eq!(
            check_landlock_support(LandlockSupport::Available { abi: 42 }).ok(),
            Some(LANDLOCK_TARGET_ABI)
        );
    }

    #[test]
    fn only_full_enforcement_with_nnp_is_accepted() {
        assert!(check_enforcement(Enforcement::Full, true).is_ok());
        assert!(matches!(
            check_enforcement(Enforcement::Full, false),
            Err(SandboxError::NoNewPrivs)
        ));
        for e in [Enforcement::Partial, Enforcement::None] {
            for nnp in [true, false] {
                assert!(matches!(
                    check_enforcement(e, nnp),
                    Err(SandboxError::NotFullyEnforced(x)) if x == e
                ));
            }
        }
    }

    #[test]
    fn scope_rejects_missing_and_non_dir_paths() -> Result<(), Box<dyn std::error::Error>> {
        let root = tempfile::tempdir()?;
        let missing = root.path().join("nope");
        let err = FsWriteScope::new().allow_write(&missing).resolve();
        assert!(matches!(err, Err(SandboxError::InvalidScope { .. })));

        let file = root.path().join("file");
        std::fs::write(&file, b"x")?;
        let err = FsWriteScope::new().private_tmp(&file).resolve();
        assert!(matches!(err, Err(SandboxError::InvalidScope { .. })));
        Ok(())
    }

    #[test]
    fn scope_canonicalizes_and_includes_private_tmp() -> Result<(), Box<dyn std::error::Error>> {
        let root = tempfile::tempdir()?;
        let work = root.path().join("work");
        let tmp = root.path().join("tmp");
        std::fs::create_dir(&work)?;
        std::fs::create_dir(&tmp)?;
        let r = FsWriteScope::new()
            .allow_write(work.join("..").join("work"))
            .private_tmp(&tmp)
            .resolve()?;
        assert_eq!(
            r.writable_dirs,
            vec![work.canonicalize()?, tmp.canonicalize()?]
        );
        assert_eq!(r.private_tmp, Some(tmp.canonicalize()?));
        Ok(())
    }

    /// Seatbelt matches resolved paths, so a scope given through a symlink (like macOS's
    /// `/var` -> `/private/var` or `/tmp` -> `/private/tmp`) must reach the profile resolved.
    #[cfg(unix)]
    #[test]
    fn scope_resolves_symlinked_paths() -> Result<(), Box<dyn std::error::Error>> {
        let root = tempfile::tempdir()?;
        let real = root.path().join("real");
        std::fs::create_dir_all(real.join("work"))?;
        std::fs::create_dir_all(real.join("tmp"))?;
        let link = root.path().join("link");
        std::os::unix::fs::symlink(&real, &link)?;
        let r = FsWriteScope::new()
            .allow_write(link.join("work"))
            .private_tmp(link.join("tmp"))
            .resolve()?;
        let real = real.canonicalize()?;
        assert_eq!(r.writable_dirs, vec![real.join("work"), real.join("tmp")]);
        assert_eq!(r.private_tmp, Some(real.join("tmp")));
        let profile = r.seatbelt_profile();
        for (_, p) in &profile.params {
            assert!(p.starts_with(&real), "{p:?} not resolved");
            assert!(!p.starts_with(&link));
        }
        Ok(())
    }

    #[test]
    fn program_starting_with_dash_is_rejected() {
        let err = sandboxed_command(&FsWriteScope::new(), "-n");
        assert!(matches!(err, Err(SandboxError::InvalidProgram(_))));
    }
}
