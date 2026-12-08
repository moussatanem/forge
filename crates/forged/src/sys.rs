//! The few raw OS calls `forged` needs. Every `unsafe` block in the daemon
//! lives here, each with its own `SAFETY:` justification.

/// Lowest descriptor closed by [`close_inherited_fds`] (keeps stdin/stdout/stderr).
const FIRST_CLOSED_FD: i32 = 3;
/// Upper bound for the brute-force fallback when no fd listing is available.
///
/// Deliberately not `RLIMIT_NOFILE` alone: the soft limit is often 1 048 576
/// (systemd) or `RLIM_INFINITY`/`INT_MAX` (macOS `sysconf`), and one
/// `close()` per possible descriptor would add up to a second or more to
/// every daemon start. The fallback only runs when neither `close_range`
/// (Linux >= 5.9) nor an fd listing (`/proc/self/fd`, `/dev/fd`) works,
/// which in practice means a sandbox without `/proc`; and the parent (Electron)
/// hands its children low-numbered descriptors, far below this bound.
/// Descriptors above it would stay open in that rare case.
const FALLBACK_MAX_FD: i32 = 65_536;

/// Close every descriptor >= 3 inherited from the parent.
///
/// When the desktop app spawns `forged` (Electron / libuv fork+exec), the child
/// can inherit the parent's descriptors (pipes, sockets, GPU handles). Holding
/// them keeps the parent's resources alive and would leak them further into
/// every PTY child. Must run first thing in `main`, while the process is still
/// single-threaded and no Rust object owns a descriptor >= 3.
pub(crate) fn close_inherited_fds() {
    #[cfg(target_os = "linux")]
    {
        if close_range_linux() {
            return;
        }
        if close_listed("/proc/self/fd") {
            return;
        }
        close_brute_force();
    }
    #[cfg(target_os = "macos")]
    {
        if close_listed("/dev/fd") {
            return;
        }
        close_brute_force();
    }
}

/// `close_range(3, ~0, 0)` (Linux >= 5.9). Returns `false` if unsupported.
#[cfg(target_os = "linux")]
#[allow(unsafe_code)]
fn close_range_linux() -> bool {
    let first = libc::c_uint::try_from(FIRST_CLOSED_FD).unwrap_or(3);
    // SAFETY: `close_range` only closes descriptors and touches no memory. It
    // runs before any thread is started and before any Rust object in this
    // process owns a descriptor >= 3, so no live `OwnedFd`/`File` is
    // invalidated.
    let ret = unsafe {
        libc::syscall(
            libc::SYS_close_range,
            first,
            libc::c_uint::MAX,
            0 as libc::c_uint,
        )
    };
    ret == 0
}

/// Close every descriptor >= 3 named in a per-process fd directory
/// (`/proc/self/fd`, `/dev/fd`). Returns `false` if the directory is unreadable.
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn close_listed(dir: &str) -> bool {
    // Collect first: the listing's own descriptor is open while iterating and
    // is closed again when `entries` drops, so closing it below is a no-op.
    let fds: Vec<i32> = match std::fs::read_dir(dir) {
        Ok(entries) => entries
            .filter_map(Result::ok)
            .filter_map(|e| e.file_name().to_str().and_then(|n| n.parse().ok()))
            .filter(|fd| *fd >= FIRST_CLOSED_FD)
            .collect(),
        Err(_) => return false,
    };
    for fd in fds {
        close_fd(fd);
    }
    true
}

/// Close `3..min(RLIMIT_NOFILE, FALLBACK_MAX_FD)`.
#[cfg(any(target_os = "linux", target_os = "macos"))]
#[allow(unsafe_code)]
fn close_brute_force() {
    // SAFETY: `sysconf` has no memory-safety preconditions.
    let max = unsafe { libc::sysconf(libc::_SC_OPEN_MAX) };
    let max = i32::try_from(max)
        .ok()
        .filter(|m| *m > 0)
        .map_or(FALLBACK_MAX_FD, |m| m.min(FALLBACK_MAX_FD));
    for fd in FIRST_CLOSED_FD..max {
        close_fd(fd);
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[allow(unsafe_code)]
fn close_fd(fd: i32) {
    // SAFETY: see `close_inherited_fds`: single-threaded, and no Rust object
    // owns `fd`. Closing a descriptor that is not open just returns EBADF.
    let _ = unsafe { libc::close(fd) };
}

/// Real user id of this process.
#[allow(unsafe_code)]
pub(crate) fn current_uid() -> u32 {
    // SAFETY: `getuid` has no preconditions, cannot fail and touches no memory.
    unsafe { libc::getuid() }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uid_matches_owned_files() {
        use std::os::unix::fs::MetadataExt;
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(std::fs::metadata(dir.path()).unwrap().uid(), current_uid());
    }
}
