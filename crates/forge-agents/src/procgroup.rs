//! Process groups for harness children.
//!
//! On Unix every harness child (ACP agents, `--version` probes) runs in its
//! own process group so a stop or a timeout can signal the whole tree. On
//! other platforms there is no group: only the leader is killed.

use tokio::process::{Child, Command};

/// Puts the child spawned by `cmd` in a new process group (Unix).
pub(crate) fn configure(cmd: &mut Command) {
    #[cfg(unix)]
    {
        cmd.process_group(0);
    }
    #[cfg(not(unix))]
    {
        let _ = cmd;
    }
}

/// The process group of a spawned child, if known and safe to signal.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Group {
    #[cfg(unix)]
    pgid: Option<rustix::process::Pid>,
}

/// A signal that can be sent to a whole group.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum GroupSignal {
    /// Polite termination (SIGTERM).
    Term,
    /// Hard kill (SIGKILL).
    Kill,
}

impl Group {
    /// The group led by `child` (spawned after [`configure`]).
    pub(crate) fn of(child: &Child) -> Self {
        #[cfg(unix)]
        {
            Self {
                pgid: child
                    .id()
                    .and_then(|id| i32::try_from(id).ok())
                    .and_then(safe_pgid),
            }
        }
        #[cfg(not(unix))]
        {
            let _ = child;
            Self {}
        }
    }

    /// `true` when the group can be signalled (Unix, valid pgid).
    pub(crate) fn is_known(&self) -> bool {
        #[cfg(unix)]
        {
            self.pgid.is_some()
        }
        #[cfg(not(unix))]
        {
            false
        }
    }

    /// Sends `sig` to every process of the group. ESRCH (group already
    /// empty) is expected and ignored. No-op when the group is unknown.
    pub(crate) fn signal(&self, sig: GroupSignal) {
        #[cfg(unix)]
        if let Some(pgid) = self.pgid {
            use rustix::process::Signal;
            let s = match sig {
                GroupSignal::Term => Signal::TERM,
                GroupSignal::Kill => Signal::KILL,
            };
            let _ = rustix::process::kill_process_group(pgid, s);
        }
        #[cfg(not(unix))]
        {
            let _ = sig;
        }
    }

    /// `true` while some process of the group is alive.
    pub(crate) fn alive(&self) -> bool {
        #[cfg(unix)]
        {
            self.pgid
                .is_some_and(|p| rustix::process::test_kill_process_group(p).is_ok())
        }
        #[cfg(not(unix))]
        {
            false
        }
    }
}

/// Refuses process group ids that would hit init, everything, or our own group.
#[cfg(unix)]
fn safe_pgid(raw: i32) -> Option<rustix::process::Pid> {
    if raw <= 1 {
        return None;
    }
    let pid = rustix::process::Pid::from_raw(raw)?;
    if pid == rustix::process::getpgrp() {
        return None;
    }
    Some(pid)
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn unsafe_pgids_are_refused() {
        assert!(safe_pgid(0).is_none());
        assert!(safe_pgid(1).is_none());
        assert!(safe_pgid(-5).is_none());
        let own = rustix::process::getpgrp().as_raw_nonzero().get();
        assert!(safe_pgid(own).is_none());
    }
}
