//! Primers: context handed to a new agent before its first turn (fork
//! context, D-062), without Forge ever typing into a terminal (D-040).
//!
//! Each adapter says how a primer can reach its harness
//! ([`crate::Adapter::primer_delivery`]): as the launch's initial prompt
//! (ACP sends it as the first `session/prompt`; terminal harnesses with a
//! prompt argument get it on their command line), or, when neither is
//! possible, as a file in the agent's directory ([`PRIMER_FILE`], written
//! with [`write_primer_file`]) that the user points the agent at.

use std::io;
use std::path::{Path, PathBuf};

/// File name of the primer fallback, relative to the agent's directory.
pub const PRIMER_FILE: &str = "forge-fork-context.md";

/// How a primer reaches a new agent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PrimerDelivery {
    /// Pass it as [`crate::LaunchSpec::initial_prompt`]; the adapter delivers
    /// it over its protocol or as a command-line argument. Nothing is typed.
    InitialPrompt,
    /// The harness cannot take it non-interactively: write it to this file
    /// (relative to the agent's directory, see [`write_primer_file`]) and
    /// launch **without** an initial prompt. Never typed into the terminal.
    File(&'static str),
}

/// Writes `text` to [`PRIMER_FILE`] in `dir` and returns its path.
///
/// `dir` must be an absolute, existing directory. An existing regular file
/// of that name is replaced (the name is Forge's); a symlink or anything
/// else in its place is refused, so the write cannot land outside `dir`.
pub fn write_primer_file(dir: &Path, text: &str) -> io::Result<PathBuf> {
    if !dir.is_absolute() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("primer directory must be absolute: {}", dir.display()),
        ));
    }
    if !dir.is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!("primer directory does not exist: {}", dir.display()),
        ));
    }
    let path = dir.join(PRIMER_FILE);
    match std::fs::symlink_metadata(&path) {
        Ok(m) if !m.file_type().is_file() => {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                format!("{} exists and is not a regular file", path.display()),
            ));
        }
        Ok(_) => std::fs::remove_file(&path)?,
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(e),
    }
    // `create_new` refuses anything that appeared in the meantime,
    // including a symlink (O_EXCL does not follow it).
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&path)?;
    io::Write::write_all(&mut f, text.as_bytes())?;
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn writes_and_replaces_regular_file() {
        let dir = tempfile::tempdir().unwrap();
        let p = write_primer_file(dir.path(), "one").unwrap();
        assert_eq!(p, dir.path().join(PRIMER_FILE));
        write_primer_file(dir.path(), "two").unwrap();
        assert_eq!(std::fs::read_to_string(&p).unwrap(), "two");
    }

    #[test]
    fn refuses_relative_or_missing_dir() {
        assert!(write_primer_file(Path::new("rel"), "x").is_err());
        let dir = tempfile::tempdir().unwrap();
        assert!(write_primer_file(&dir.path().join("missing"), "x").is_err());
    }

    #[cfg(unix)]
    #[test]
    fn refuses_symlink_in_place() {
        let dir = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let target = outside.path().join("t.md");
        std::os::unix::fs::symlink(&target, dir.path().join(PRIMER_FILE)).unwrap();
        assert!(write_primer_file(dir.path(), "x").is_err());
        assert!(!target.exists());
    }
}
