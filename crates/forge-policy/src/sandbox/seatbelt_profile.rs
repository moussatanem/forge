//! Seatbelt (SBPL) profile generation for macOS.
//!
//! Platform-independent on purpose, so the generated text is unit-tested on every CI runner; only
//! launching it (`sandbox-exec`) is macOS-specific.
//!
//! User-supplied paths never appear in the profile text. They are passed as `-D` parameters and
//! referenced with `(param "...")`, which rules out SBPL injection through crafted directory names.

use std::fmt::Write as _;
use std::path::PathBuf;

use super::ResolvedScope;

/// Prefix of the `-D` parameters that carry the writable directories.
pub const SEATBELT_PARAM_PREFIX: &str = "FORGE_WRITE_";

/// Device nodes writable inside the macOS sandbox (literal paths). `/dev/dtracehelper` is opened
/// for writing by dyld/libdtrace in many runtimes (node included); denying it only produces noise.
const MACOS_WRITABLE_DEVICE_LITERALS: &[&str] = &[
    "/dev/null",
    "/dev/zero",
    "/dev/tty",
    "/dev/ptmx",
    "/dev/dtracehelper",
];

/// Device nodes matched by regex: PTY slaves and `/dev/fd/N` (dups of already-open fds).
const MACOS_WRITABLE_DEVICE_REGEXES: &[&str] = &["^/dev/ttys[0-9]+$", "^/dev/fd/[0-9]+$"];

/// A generated profile plus the `-D` parameters it references.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SeatbeltProfile {
    /// SBPL source for `sandbox-exec -p`.
    pub sbpl: String,
    /// `(name, path)` pairs for `sandbox-exec -D name=path`.
    pub params: Vec<(String, PathBuf)>,
}

/// Generates the write-scope profile: allow everything, then deny all file writes, then re-allow
/// writes under the scope and to the device list. In SBPL the last matching rule wins.
pub fn seatbelt_profile(writable_dirs: &[PathBuf]) -> SeatbeltProfile {
    let mut sbpl = String::from(
        "(version 1)\n\
         (allow default)\n\
         (deny file-write*)\n",
    );
    let mut params = Vec::with_capacity(writable_dirs.len());
    for (i, dir) in writable_dirs.iter().enumerate() {
        let name = format!("{SEATBELT_PARAM_PREFIX}{i}");
        // `write!` to a String cannot fail.
        let _ = writeln!(sbpl, "(allow file-write* (subpath (param \"{name}\")))");
        params.push((name, dir.clone()));
    }
    sbpl.push_str("(allow file-write*");
    for lit in MACOS_WRITABLE_DEVICE_LITERALS {
        let _ = write!(sbpl, "\n    (literal \"{lit}\")");
    }
    for re in MACOS_WRITABLE_DEVICE_REGEXES {
        let _ = write!(sbpl, "\n    (regex #\"{re}\")");
    }
    sbpl.push_str(")\n");
    SeatbeltProfile { sbpl, params }
}

impl ResolvedScope {
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    pub(crate) fn seatbelt_profile(&self) -> SeatbeltProfile {
        seatbelt_profile(&self.writable_dirs)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn profile_denies_writes_then_reallows_scope() {
        let p = seatbelt_profile(&[PathBuf::from("/a b/\"x\")"), PathBuf::from("/c")]);
        let deny = p.sbpl.find("(deny file-write*)");
        let allow0 = p
            .sbpl
            .find("(allow file-write* (subpath (param \"FORGE_WRITE_0\")))");
        let allow1 = p
            .sbpl
            .find("(allow file-write* (subpath (param \"FORGE_WRITE_1\")))");
        assert!(p.sbpl.starts_with("(version 1)\n(allow default)\n"));
        assert!(deny.is_some() && allow0.is_some() && allow1.is_some());
        assert!(deny < allow0 && allow0 < allow1, "deny must precede allows");
        assert_eq!(
            p.params,
            vec![
                ("FORGE_WRITE_0".to_owned(), PathBuf::from("/a b/\"x\")")),
                ("FORGE_WRITE_1".to_owned(), PathBuf::from("/c")),
            ]
        );
    }

    #[test]
    fn user_paths_never_reach_profile_text() {
        let evil = PathBuf::from("/x\")) (allow file-write* (subpath \"/");
        let p = seatbelt_profile(std::slice::from_ref(&evil));
        assert!(!p.sbpl.contains("/x"));
        assert_eq!(p.params[0].1, evil);
    }

    #[test]
    fn profile_allows_device_nodes_and_parens_balance() {
        let p = seatbelt_profile(&[]);
        for d in MACOS_WRITABLE_DEVICE_LITERALS {
            assert!(p.sbpl.contains(&format!("(literal \"{d}\")")));
        }
        assert!(!p.sbpl.contains("subpath"), "empty scope = read-only");
        let open = p.sbpl.matches('(').count();
        let close = p.sbpl.matches(')').count();
        assert_eq!(open, close);
    }
}
