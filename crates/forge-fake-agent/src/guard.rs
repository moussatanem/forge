//! Path guard: the fake agent only touches files inside its canonical cwd.

use std::fmt;
use std::io;
use std::path::{Component, Path, PathBuf};

/// Why a path was refused.
#[derive(Debug)]
pub(crate) enum GuardError {
    /// The path contains `..` or is absolute and outside the root.
    Outside(PathBuf),
    /// The path could not be resolved (missing parent, I/O error).
    Io(io::Error),
}

impl fmt::Display for GuardError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            GuardError::Outside(p) => write!(f, "refusing path outside the cwd: {}", p.display()),
            GuardError::Io(e) => write!(f, "cannot resolve path: {e}"),
        }
    }
}

/// Canonicalizes a session root. On macOS this resolves `/var` to
/// `/private/var`, so later prefix checks compare like with like.
pub(crate) fn canonical_root(cwd: &Path) -> Result<PathBuf, GuardError> {
    if !cwd.is_absolute() {
        return Err(GuardError::Outside(cwd.to_path_buf()));
    }
    let root = cwd.canonicalize().map_err(GuardError::Io)?;
    if !root.is_dir() {
        return Err(GuardError::Io(io::Error::new(
            io::ErrorKind::NotADirectory,
            "cwd is not a directory",
        )));
    }
    Ok(root)
}

/// Resolves `rel` against the canonical `root` and returns an absolute path
/// whose parent is canonical and inside `root`.
///
/// Refuses `..` components, absolute paths outside the root and symlinks
/// that lead outside it. The file itself does not have to exist.
pub(crate) fn resolve_inside(root: &Path, rel: &str) -> Result<PathBuf, GuardError> {
    let p = Path::new(rel);
    if p.components().any(|c| matches!(c, Component::ParentDir)) {
        return Err(GuardError::Outside(p.to_path_buf()));
    }
    let joined = if p.is_absolute() {
        p.to_path_buf()
    } else {
        root.join(p)
    };
    let (Some(parent), Some(name)) = (joined.parent(), joined.file_name()) else {
        return Err(GuardError::Outside(joined));
    };
    let parent = parent.canonicalize().map_err(GuardError::Io)?;
    if !parent.starts_with(root) {
        return Err(GuardError::Outside(joined));
    }
    let candidate = parent.join(name);
    // An existing entry may be a symlink pointing elsewhere.
    match candidate.canonicalize() {
        Ok(real) if !real.starts_with(root) => Err(GuardError::Outside(candidate)),
        Ok(_) => Ok(candidate),
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            // A dangling symlink must not be followed by a later write.
            if candidate.symlink_metadata().is_ok() {
                Err(GuardError::Outside(candidate))
            } else {
                Ok(candidate)
            }
        }
        Err(e) => Err(GuardError::Io(e)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn root() -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap_or_else(|e| panic!("tempdir: {e}"));
        let r = canonical_root(dir.path()).unwrap_or_else(|e| panic!("root: {e}"));
        (dir, r)
    }

    #[test]
    fn plain_file_inside_is_ok() {
        let (_d, r) = root();
        let p = resolve_inside(&r, "DEMO.md").unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(p, r.join("DEMO.md"));
    }

    #[test]
    fn root_is_canonical() {
        // tempdir lives under /var on macOS, which is a symlink to /private/var.
        let (d, r) = root();
        assert_eq!(r, d.path().canonicalize().unwrap_or_default());
        // The non-canonical absolute form is still accepted.
        let abs = d.path().join("x.txt");
        let p = resolve_inside(&r, &abs.to_string_lossy()).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(p, r.join("x.txt"));
    }

    #[test]
    fn parent_dir_is_refused() {
        let (_d, r) = root();
        assert!(matches!(
            resolve_inside(&r, "../escape.txt"),
            Err(GuardError::Outside(_))
        ));
        assert!(matches!(
            resolve_inside(&r, "a/../../escape.txt"),
            Err(GuardError::Outside(_))
        ));
    }

    #[test]
    fn absolute_outside_is_refused() {
        let (_d, r) = root();
        let other = tempfile::tempdir().unwrap_or_else(|e| panic!("{e}"));
        let target = other.path().join("x");
        assert!(matches!(
            resolve_inside(&r, &target.to_string_lossy()),
            Err(GuardError::Outside(_))
        ));
    }

    #[cfg(unix)]
    #[test]
    fn symlink_out_is_refused() {
        let (_d, r) = root();
        let other = tempfile::tempdir().unwrap_or_else(|e| panic!("{e}"));
        std::os::unix::fs::symlink(other.path(), r.join("link")).unwrap_or_else(|e| panic!("{e}"));
        assert!(matches!(
            resolve_inside(&r, "link/x.txt"),
            Err(GuardError::Outside(_))
        ));
        std::os::unix::fs::symlink(other.path().join("f"), r.join("dangling"))
            .unwrap_or_else(|e| panic!("{e}"));
        assert!(matches!(
            resolve_inside(&r, "dangling"),
            Err(GuardError::Outside(_))
        ));
    }

    #[test]
    fn relative_root_is_refused() {
        assert!(canonical_root(Path::new("relative/dir")).is_err());
    }
}
