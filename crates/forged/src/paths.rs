//! Runtime and data directory layout.
//!
//! | | Linux | macOS |
//! |---|---|---|
//! | runtime (socket, token, lock) | `$XDG_RUNTIME_DIR/forge`, else `~/.local/share/forge/run` | `~/Library/Application Support/forge` |
//! | data (logs, UI state) | `~/.local/share/forge` | `~/Library/Application Support/forge` |
//!
//! `FORGE_RUNTIME_DIR` overrides the runtime dir; `FORGE_DATA_DIR` overrides the
//! data dir and otherwise defaults to `<runtime>/data` whenever
//! `FORGE_RUNTIME_DIR` is set (so tests never touch the user's real dirs).
//! If the default socket path would exceed the platform `sun_path` limit, the
//! runtime dir falls back to `<temp>/forge-run-<uid>`; an explicit
//! `FORGE_RUNTIME_DIR` that is too long is an error instead.
//!
//! The runtime dir holds the token and socket, so it is always made private
//! (0700, owned by us, not a symlink). A `FORGE_DATA_DIR` that already exists
//! belongs to the user and is never chmod-ed, only checked (see
//! [`prepare_dir`]); every other directory forged uses is made 0700.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

/// Socket file name.
pub(crate) const SOCKET_NAME: &str = "forged.sock";
/// Token file name.
pub(crate) const TOKEN_NAME: &str = "forged.token";
/// Single-instance lock file name.
pub(crate) const LOCK_NAME: &str = "forged.lock";
/// UI state file name (in the data dir).
pub(crate) const UI_STATE_NAME: &str = "ui-state.json";

/// `sun_path` capacity, including the trailing NUL.
#[cfg(target_os = "macos")]
const SUN_PATH_MAX: usize = 104;
#[cfg(not(target_os = "macos"))]
const SUN_PATH_MAX: usize = 108;

/// Path resolution errors.
#[derive(Debug, thiserror::Error)]
pub(crate) enum PathError {
    #[error("cannot determine the home directory")]
    NoHome,
    #[error("socket path {0:?} exceeds the {SUN_PATH_MAX}-byte unix socket limit")]
    SocketPathTooLong(PathBuf),
    #[error("unsupported platform: forged runs on Linux and macOS")]
    #[cfg_attr(any(target_os = "linux", target_os = "macos"), allow(dead_code))]
    Unsupported,
}

/// Resolved file locations.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Paths {
    pub(crate) runtime_dir: PathBuf,
    pub(crate) data_dir: PathBuf,
    pub(crate) socket: PathBuf,
    pub(crate) token: PathBuf,
    pub(crate) lock: PathBuf,
    pub(crate) ui_state: PathBuf,
    pub(crate) log_dir: PathBuf,
    /// Project store directory (`<data>/workspace`, D-045).
    pub(crate) workspace_dir: PathBuf,
    /// Root of the worktrees Forge creates (`<data>/worktrees`, D-041).
    pub(crate) worktrees_dir: PathBuf,
    /// Flight recorder root (`<data>/recorder`: run logs, shadow
    /// repositories, default exports).
    pub(crate) recorder_dir: PathBuf,
    /// Fork directories of runs recorded outside any project
    /// (`<data>/forks/<id>`).
    pub(crate) forks_dir: PathBuf,
    /// `data_dir` came from `FORGE_DATA_DIR`.
    pub(crate) data_dir_from_user: bool,
}

/// Inputs to path resolution (separated from the process environment for tests).
#[derive(Debug, Default, Clone)]
pub(crate) struct Inputs {
    pub(crate) forge_runtime_dir: Option<PathBuf>,
    pub(crate) forge_data_dir: Option<PathBuf>,
    /// Only consulted on Linux.
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    pub(crate) xdg_runtime_dir: Option<PathBuf>,
    /// Platform per-user data dir (`~/.local/share` / `~/Library/Application Support`).
    pub(crate) user_data_dir: Option<PathBuf>,
    pub(crate) temp_dir: PathBuf,
    /// Real user id (names the shared-temp fallback dir).
    pub(crate) uid: u32,
}

fn abs(v: Option<OsString>) -> Option<PathBuf> {
    v.map(PathBuf::from)
        .filter(|p| p.is_absolute() && !p.as_os_str().is_empty())
}

impl Inputs {
    /// Read the process environment.
    pub(crate) fn from_env() -> Self {
        let base = directories::BaseDirs::new();
        #[cfg(target_os = "macos")]
        let user_data_dir = base.as_ref().map(|b| b.data_dir().to_path_buf());
        #[cfg(not(target_os = "macos"))]
        let user_data_dir = base.as_ref().map(|b| b.data_local_dir().to_path_buf());
        Self {
            forge_runtime_dir: abs(std::env::var_os("FORGE_RUNTIME_DIR")),
            forge_data_dir: abs(std::env::var_os("FORGE_DATA_DIR")),
            xdg_runtime_dir: abs(std::env::var_os("XDG_RUNTIME_DIR")),
            user_data_dir,
            temp_dir: std::env::temp_dir(),
            uid: crate::sys::current_uid(),
        }
    }
}

fn fits_sun_path(socket: &Path) -> bool {
    socket.as_os_str().len() < SUN_PATH_MAX
}

impl Paths {
    /// Resolve all locations from `inputs`.
    pub(crate) fn resolve(inputs: &Inputs) -> Result<Self, PathError> {
        let user_forge = inputs.user_data_dir.as_ref().map(|d| d.join("forge"));

        let (runtime_dir, default_data) = if let Some(rt) = &inputs.forge_runtime_dir {
            (rt.clone(), Some(rt.join("data")))
        } else {
            (
                Self::platform_runtime_dir(inputs, user_forge.as_deref())?,
                user_forge.clone(),
            )
        };
        let data_dir = inputs
            .forge_data_dir
            .clone()
            .or(default_data)
            .ok_or(PathError::NoHome)?;

        let runtime_dir_from_user = inputs.forge_runtime_dir.is_some();
        let mut runtime_dir = runtime_dir;
        if !fits_sun_path(&runtime_dir.join(SOCKET_NAME)) {
            if runtime_dir_from_user {
                return Err(PathError::SocketPathTooLong(runtime_dir.join(SOCKET_NAME)));
            }
            // Per-user name: `<temp>` may be shared (`/tmp`) on Linux.
            runtime_dir = inputs.temp_dir.join(format!("forge-run-{}", inputs.uid));
        }
        let socket = runtime_dir.join(SOCKET_NAME);
        if !fits_sun_path(&socket) {
            return Err(PathError::SocketPathTooLong(socket));
        }

        Ok(Self {
            token: runtime_dir.join(TOKEN_NAME),
            lock: runtime_dir.join(LOCK_NAME),
            ui_state: data_dir.join(UI_STATE_NAME),
            log_dir: data_dir.join("logs"),
            workspace_dir: data_dir.join("workspace"),
            worktrees_dir: data_dir.join("worktrees"),
            recorder_dir: data_dir.join("recorder"),
            forks_dir: data_dir.join("forks"),
            socket,
            runtime_dir,
            data_dir,
            data_dir_from_user: inputs.forge_data_dir.is_some(),
        })
    }

    #[cfg(target_os = "linux")]
    fn platform_runtime_dir(
        inputs: &Inputs,
        user_forge: Option<&Path>,
    ) -> Result<PathBuf, PathError> {
        match &inputs.xdg_runtime_dir {
            Some(xdg) => Ok(xdg.join("forge")),
            None => user_forge.map(|d| d.join("run")).ok_or(PathError::NoHome),
        }
    }

    #[cfg(target_os = "macos")]
    fn platform_runtime_dir(
        _inputs: &Inputs,
        user_forge: Option<&Path>,
    ) -> Result<PathBuf, PathError> {
        user_forge.map(Path::to_path_buf).ok_or(PathError::NoHome)
    }

    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    fn platform_runtime_dir(
        _inputs: &Inputs,
        _user_forge: Option<&Path>,
    ) -> Result<PathBuf, PathError> {
        Err(PathError::Unsupported)
    }
}

fn permission_denied(dir: &Path, why: &str) -> std::io::Error {
    std::io::Error::new(
        std::io::ErrorKind::PermissionDenied,
        format!("{}: {why}", dir.display()),
    )
}

/// Check that `dir` is a real directory (not a symlink) owned by `uid`.
fn check_owned_dir(dir: &Path, uid: u32) -> std::io::Result<std::fs::Metadata> {
    use std::os::unix::fs::MetadataExt;
    let meta = std::fs::symlink_metadata(dir)?;
    if !meta.is_dir() {
        return Err(permission_denied(dir, "not a directory (or a symlink)"));
    }
    if meta.uid() != uid {
        return Err(permission_denied(
            dir,
            &format!("owned by uid {}, not {uid}", meta.uid()),
        ));
    }
    Ok(meta)
}

/// Create `dir` (and parents) and make the leaf private (0700).
///
/// The leaf must end up a real directory owned by us, so a directory or
/// symlink planted by another user (e.g. in a shared `/tmp`) makes this fail
/// instead of being used.
pub(crate) fn ensure_private_dir(dir: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)?;
    check_owned_dir(dir, crate::sys::current_uid())?;
    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))
}

/// Prepare a directory that may have been named by the user.
///
/// If `from_user` and it already exists, it is the user's directory: its mode
/// is left alone (no surprise chmod of e.g. a project dir). It holds no
/// secrets (logs, UI layout), but we still fail closed if it is not a real
/// directory owned by us or is world-writable, since then any local user could
/// swap the files we read back or plant symlinks for the ones we write.
/// Group-write is accepted: with the usual user-private groups (umask 002) the
/// group is the user alone. Anything else is created private via
/// [`ensure_private_dir`].
pub(crate) fn prepare_dir(dir: &Path, from_user: bool) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    if !(from_user && dir.exists()) {
        return ensure_private_dir(dir);
    }
    let meta = check_owned_dir(dir, crate::sys::current_uid())?;
    let mode = meta.permissions().mode();
    if mode & 0o002 != 0 {
        return Err(permission_denied(
            dir,
            &format!(
                "is world-writable (mode {:o}); run chmod o-w on it",
                mode & 0o777
            ),
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn inputs() -> Inputs {
        Inputs {
            forge_runtime_dir: None,
            forge_data_dir: None,
            xdg_runtime_dir: Some("/run/user/1000".into()),
            user_data_dir: Some("/home/u/.local/share".into()),
            temp_dir: "/tmp".into(),
            uid: 1000,
        }
    }

    #[test]
    fn override_puts_everything_under_runtime_dir() {
        let mut i = inputs();
        i.forge_runtime_dir = Some("/tmp/t1".into());
        let p = Paths::resolve(&i).unwrap();
        assert_eq!(p.socket, PathBuf::from("/tmp/t1/forged.sock"));
        assert_eq!(p.token, PathBuf::from("/tmp/t1/forged.token"));
        assert_eq!(p.data_dir, PathBuf::from("/tmp/t1/data"));
        assert_eq!(p.ui_state, PathBuf::from("/tmp/t1/data/ui-state.json"));
        i.forge_data_dir = Some("/tmp/d".into());
        assert_eq!(
            Paths::resolve(&i).unwrap().data_dir,
            PathBuf::from("/tmp/d")
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn linux_defaults() {
        let p = Paths::resolve(&inputs()).unwrap();
        assert_eq!(p.socket, PathBuf::from("/run/user/1000/forge/forged.sock"));
        assert_eq!(p.data_dir, PathBuf::from("/home/u/.local/share/forge"));
        let mut i = inputs();
        i.xdg_runtime_dir = None;
        let p = Paths::resolve(&i).unwrap();
        assert_eq!(
            p.runtime_dir,
            PathBuf::from("/home/u/.local/share/forge/run")
        );
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn macos_defaults() {
        let mut i = inputs();
        i.user_data_dir = Some("/Users/u/Library/Application Support".into());
        let p = Paths::resolve(&i).unwrap();
        assert_eq!(
            p.socket,
            PathBuf::from("/Users/u/Library/Application Support/forge/forged.sock")
        );
    }

    #[test]
    fn long_default_socket_path_falls_back_to_per_user_temp() {
        let mut i = inputs();
        i.xdg_runtime_dir = Some(PathBuf::from("/").join("x".repeat(120)));
        i.user_data_dir = Some(PathBuf::from("/").join("x".repeat(120)));
        let p = Paths::resolve(&i).unwrap();
        assert_eq!(p.runtime_dir, PathBuf::from("/tmp/forge-run-1000"));
        assert_eq!(p.socket, PathBuf::from("/tmp/forge-run-1000/forged.sock"));
        i.temp_dir = PathBuf::from("/").join("y".repeat(120));
        assert!(matches!(
            Paths::resolve(&i),
            Err(PathError::SocketPathTooLong(_))
        ));
    }

    #[test]
    fn long_explicit_runtime_dir_is_an_error() {
        let mut i = inputs();
        i.forge_runtime_dir = Some(PathBuf::from("/").join("x".repeat(120)));
        assert!(matches!(
            Paths::resolve(&i),
            Err(PathError::SocketPathTooLong(_))
        ));
        i.forge_runtime_dir = Some("/tmp/short".into());
        let p = Paths::resolve(&i).unwrap();
        assert_eq!(p.runtime_dir, PathBuf::from("/tmp/short"));
        assert!(!p.data_dir_from_user);
        i.forge_data_dir = Some("/tmp/d".into());
        assert!(Paths::resolve(&i).unwrap().data_dir_from_user);
    }

    #[test]
    fn user_dir_is_checked_not_chmodded() {
        use std::os::unix::fs::PermissionsExt;
        let t = tempfile::tempdir().unwrap();
        let d = t.path().join("mine");
        std::fs::create_dir(&d).unwrap();
        std::fs::set_permissions(&d, std::fs::Permissions::from_mode(0o775)).unwrap();
        prepare_dir(&d, true).unwrap();
        let mode = std::fs::metadata(&d).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o775, "user-supplied dir must not be chmod-ed");

        std::fs::set_permissions(&d, std::fs::Permissions::from_mode(0o777)).unwrap();
        let e = prepare_dir(&d, true).unwrap_err();
        assert_eq!(e.kind(), std::io::ErrorKind::PermissionDenied);

        // Not supplied by the user: forged owns it and makes it private.
        prepare_dir(&d, false).unwrap();
        let mode = std::fs::metadata(&d).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o700);

        // A missing user-supplied dir is created private.
        let n = t.path().join("new");
        prepare_dir(&n, true).unwrap();
        let mode = std::fs::metadata(&n).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o700);
    }

    #[test]
    fn symlinked_dir_is_refused() {
        let t = tempfile::tempdir().unwrap();
        let target = t.path().join("target");
        std::fs::create_dir(&target).unwrap();
        let link = t.path().join("link");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        let e = ensure_private_dir(&link).unwrap_err();
        assert_eq!(e.kind(), std::io::ErrorKind::PermissionDenied);
        let e = prepare_dir(&link, true).unwrap_err();
        assert_eq!(e.kind(), std::io::ErrorKind::PermissionDenied);
    }

    #[test]
    fn private_dir_mode() {
        use std::os::unix::fs::PermissionsExt;
        let t = tempfile::tempdir().unwrap();
        let d = t.path().join("a/b");
        ensure_private_dir(&d).unwrap();
        let mode = std::fs::metadata(&d).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o700);
    }
}
