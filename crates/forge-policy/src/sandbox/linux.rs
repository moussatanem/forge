//! Linux backend: Landlock filesystem write rules applied in the child before `exec`.
//!
//! The ruleset is built in the parent (opening path fds, allocating) and only
//! `prctl(PR_SET_NO_NEW_PRIVS)` + `landlock_restrict_self` run in the forked child, which keeps the
//! `pre_exec` hook allocation-free and async-signal-safe.

use std::ffi::OsStr;
use std::io;
use std::os::unix::process::CommandExt as _;
use std::process::Command;

use landlock::{
    ABI, AccessFs, BitFlags, CompatLevel, Compatible as _, PathBeneath, PathFd, Ruleset,
    RulesetAttr as _, RulesetCreated, RulesetCreatedAttr as _, RulesetStatus, make_bitflags,
};

use super::{
    Enforcement, LINUX_WRITABLE_DEVICES, LandlockSupport, ResolvedScope, SandboxBackend,
    SandboxError, check_enforcement, check_landlock_support,
};

/// `LANDLOCK_CREATE_RULESET_VERSION` from `<linux/landlock.h>`.
const LANDLOCK_CREATE_RULESET_VERSION: libc::c_uint = 1 << 0;

pub(super) fn detect() -> LandlockSupport {
    #[allow(unsafe_code)]
    // SAFETY: with a NULL attr pointer, size 0 and only the VERSION flag, the syscall reads and
    // writes no memory; it returns the ABI version or -1 with errno set.
    let ret = unsafe {
        libc::syscall(
            libc::SYS_landlock_create_ruleset,
            std::ptr::null::<libc::c_void>(),
            0usize,
            LANDLOCK_CREATE_RULESET_VERSION,
        )
    };
    if ret >= 0 {
        LandlockSupport::Available {
            abi: u32::try_from(ret).unwrap_or(u32::MAX),
        }
    } else if io::Error::last_os_error().raw_os_error() == Some(libc::EOPNOTSUPP) {
        LandlockSupport::NotEnabled
    } else {
        LandlockSupport::NotImplemented
    }
}

fn abi_from_u32(abi: u32) -> ABI {
    // Only called with values already clamped to [LANDLOCK_MIN_ABI, LANDLOCK_TARGET_ABI].
    ABI::from(i32::try_from(abi).unwrap_or(0))
}

fn ll_err(e: impl std::fmt::Display) -> SandboxError {
    SandboxError::Landlock(e.to_string())
}

/// Builds the ruleset for `scope` in the current (parent) process. Nothing is enforced yet.
fn build_ruleset(scope: &ResolvedScope, handled_abi: u32) -> Result<RulesetCreated, SandboxError> {
    let handled = AccessFs::from_write(abi_from_u32(handled_abi));
    // Rights granted on device nodes: write/truncate (`> /dev/null` opens with O_TRUNC) and
    // device ioctls (terminal control), intersected with what this ABI handles.
    let device_rights: BitFlags<AccessFs> =
        handled & make_bitflags!(AccessFs::{WriteFile | Truncate | IoctlDev});

    // HardRequirement: any right the kernel cannot enforce is an error, never a silent downgrade.
    let mut ruleset = Ruleset::default()
        .set_compatibility(CompatLevel::HardRequirement)
        .handle_access(handled)
        .map_err(ll_err)?
        .create()
        .map_err(ll_err)?;

    for dir in &scope.writable_dirs {
        let fd = PathFd::new(dir).map_err(|e| SandboxError::InvalidScope {
            path: dir.clone(),
            reason: e.to_string(),
        })?;
        ruleset = ruleset
            .add_rule(PathBeneath::new(fd, handled))
            .map_err(ll_err)?;
    }
    for dev in LINUX_WRITABLE_DEVICES {
        // Missing device nodes (e.g. no /dev/tty in a container) are skipped, not granted.
        if let Ok(fd) = PathFd::new(dev) {
            ruleset = ruleset
                .add_rule(PathBeneath::new(fd, device_rights))
                .map_err(ll_err)?;
        }
    }
    Ok(ruleset)
}

fn enforcement(status: &RulesetStatus) -> Enforcement {
    match status {
        RulesetStatus::FullyEnforced => Enforcement::Full,
        RulesetStatus::PartiallyEnforced => Enforcement::Partial,
        RulesetStatus::NotEnforced => Enforcement::None,
    }
}

pub(super) fn command(
    scope: &ResolvedScope,
    program: &OsStr,
) -> Result<(Command, SandboxBackend), SandboxError> {
    let support = detect();
    let handled_abi = check_landlock_support(support)?;
    let kernel_abi = match support {
        LandlockSupport::Available { abi } => abi,
        LandlockSupport::NotImplemented | LandlockSupport::NotEnabled => 0,
    };
    let ruleset = build_ruleset(scope, handled_abi)?;

    let mut cmd = Command::new(program);
    // The closure runs in the forked child, so `take()` only affects the child's copy of the
    // memory: the parent keeps its ruleset and the same Command can be spawned again.
    let mut slot = Some(ruleset);
    let hook = move || -> io::Result<()> {
        let Some(ruleset) = slot.take() else {
            return Err(io::Error::from_raw_os_error(libc::EINVAL));
        };
        match ruleset.restrict_self() {
            Ok(status) => {
                if check_enforcement(enforcement(&status.ruleset), status.no_new_privs).is_ok() {
                    Ok(())
                } else {
                    Err(io::Error::from_raw_os_error(libc::ENOTSUP))
                }
            }
            Err(_) => Err(io::Error::from_raw_os_error(libc::EPERM)),
        }
    };
    #[allow(unsafe_code)]
    // SAFETY: the hook runs between fork and exec. It only calls prctl(2) and
    // landlock_restrict_self(2) on a ruleset fd prepared by the parent, builds allocation-free
    // `io::Error`s, and closes that fd on drop. It takes no locks and touches no shared state.
    unsafe {
        cmd.pre_exec(hook);
    }
    Ok((
        cmd,
        SandboxBackend::Landlock {
            kernel_abi,
            handled_abi,
        },
    ))
}
