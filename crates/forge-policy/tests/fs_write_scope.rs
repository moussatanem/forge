//! Spike D integration tests: shell, git and node inside the filesystem write-scope sandbox.
//!
//! Layout (all under the system temp dir, never the user's files):
//!
//! ```text
//! $TMP/forge-sbx-<rand>/        root (itself NOT writable)
//!   work/                       write scope "A"
//!   tmp/                        private TMPDIR (writable)
//! $TMP/forge-sbx-out-<rand>/    "B": outside the scope, must stay unwritable
//! ```
//!
//! Runs on Linux (Landlock) and macOS (Seatbelt). On other OSes the API must refuse.

#![cfg(any(target_os = "linux", target_os = "macos"))]

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use forge_policy::sandbox::{FsWriteScope, SandboxBackend, SandboxError, sandboxed_command};

type TestResult = Result<(), Box<dyn std::error::Error>>;

struct Fixture {
    _root: tempfile::TempDir,
    _outside: tempfile::TempDir,
    work: PathBuf,
    tmp: PathBuf,
    root: PathBuf,
    outside: PathBuf,
}

impl Fixture {
    fn new() -> Result<Self, Box<dyn std::error::Error>> {
        let root = tempfile::Builder::new().prefix("forge-sbx-").tempdir()?;
        let outside = tempfile::Builder::new()
            .prefix("forge-sbx-out-")
            .tempdir()?;
        let work = root.path().join("work");
        let tmp = root.path().join("tmp");
        std::fs::create_dir(&work)?;
        std::fs::create_dir(&tmp)?;
        Ok(Self {
            root: root.path().to_path_buf(),
            outside: outside.path().to_path_buf(),
            _root: root,
            _outside: outside,
            work,
            tmp,
        })
    }

    fn scope(&self) -> FsWriteScope {
        FsWriteScope::new()
            .allow_write(&self.work)
            .private_tmp(&self.tmp)
    }

    /// Runs `program args` sandboxed, in `work`, with a deterministic git environment
    /// (no system/global config, so the user's signing hooks etc. are never involved).
    fn run(&self, program: &str, args: &[&str]) -> Result<Output, Box<dyn std::error::Error>> {
        let (mut cmd, report) = sandboxed_command(&self.scope(), program)?;
        assert_backend(&report.backend);
        cmd.args(args)
            .current_dir(&self.work)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_TERMINAL_PROMPT", "0");
        Ok(cmd.output()?)
    }

    fn sh(&self, script: &str) -> Result<Output, Box<dyn std::error::Error>> {
        self.run("/bin/sh", &["-c", script])
    }
}

fn assert_backend(backend: &SandboxBackend) {
    #[cfg(target_os = "linux")]
    assert!(
        matches!(backend, SandboxBackend::Landlock { handled_abi, .. } if *handled_abi >= 3),
        "{backend:?}"
    );
    #[cfg(target_os = "macos")]
    assert_eq!(*backend, SandboxBackend::Seatbelt);
}

fn ok(out: &Output) -> bool {
    if !out.status.success() {
        eprintln!(
            "status={:?}\nstdout={}\nstderr={}",
            out.status,
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
    }
    out.status.success()
}

fn sh_quote(p: &Path) -> String {
    format!("'{}'", p.display().to_string().replace('\'', r"'\''"))
}

fn on_path(bin: &str) -> bool {
    Command::new(bin)
        .arg("--version")
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

/// Env var CI sets to turn "sandbox unavailable" from a loud skip into a test failure.
const REQUIRE_ENV: &str = "FORGE_REQUIRE_SANDBOX";

/// Decides what to do with the result of probing the sandbox: `Ok(None)` = run the test,
/// `Ok(Some(reason))` = skip, `Err(msg)` = fail. Only "backend unavailable" errors may skip, and only when
/// the sandbox is not required; any other error is a real failure.
fn sandbox_gate(probe: Result<(), SandboxError>, required: bool) -> Result<Option<String>, String> {
    match probe {
        Ok(()) => Ok(None),
        Err(
            e @ (SandboxError::LandlockUnavailable(_)
            | SandboxError::LandlockAbiTooOld { .. }
            | SandboxError::SeatbeltUnavailable(_)),
        ) => {
            if required {
                Err(format!(
                    "{REQUIRE_ENV}=1 but the OS sandbox is unavailable: {e}"
                ))
            } else {
                Ok(Some(e.to_string()))
            }
        }
        Err(e) => Err(format!("unexpected sandbox error: {e}")),
    }
}

/// Probes the real backend once per test.
fn sandbox_available() -> bool {
    let required = std::env::var(REQUIRE_ENV).as_deref() == Ok("1");
    let probe = sandboxed_command(&FsWriteScope::new(), "/bin/sh").map(|_| ());
    match sandbox_gate(probe, required) {
        Ok(None) => true,
        Ok(Some(reason)) => {
            eprintln!(
                "\n************************************************************\n\
                 SKIP: OS sandbox unavailable ({reason}).\n\
                 The sandbox was NOT tested. Set {REQUIRE_ENV}=1 to fail instead.\n\
                 ************************************************************\n"
            );
            false
        }
        Err(msg) => panic!("{msg}"),
    }
}

/// Returns early (skip) from a `TestResult` test when the sandbox is unavailable and not required.
macro_rules! require_sandbox {
    () => {
        if !sandbox_available() {
            return Ok(());
        }
    };
}

#[test]
fn gate_skips_only_when_not_required() {
    use forge_policy::sandbox::LandlockSupport;
    let unavailable = || {
        Err(SandboxError::LandlockUnavailable(
            LandlockSupport::NotEnabled,
        ))
    };
    assert_eq!(sandbox_gate(Ok(()), false), Ok(None));
    assert_eq!(sandbox_gate(Ok(()), true), Ok(None));
    assert!(matches!(sandbox_gate(unavailable(), false), Ok(Some(_))));
    assert!(sandbox_gate(unavailable(), true).is_err());
    let old = Err(SandboxError::LandlockAbiTooOld {
        found: 1,
        required: 3,
    });
    assert!(sandbox_gate(old, true).is_err());
    let mac = Err(SandboxError::SeatbeltUnavailable(
        "/usr/bin/sandbox-exec".into(),
    ));
    assert!(matches!(sandbox_gate(mac, false), Ok(Some(_))));
    // Anything else is a real failure even when not required.
    let other = Err(SandboxError::Landlock("boom".into()));
    assert!(sandbox_gate(other, false).is_err());
}

#[test]
fn reports_sandbox_backend() -> TestResult {
    // Printed with `--nocapture` so CI logs record the kernel's Landlock ABI.
    eprintln!(
        "landlock support: {}",
        forge_policy::sandbox::detect_landlock()
    );
    require_sandbox!();
    let (_, report) = sandboxed_command(&FsWriteScope::new(), "/bin/sh")?;
    eprintln!("backend: {:?}", report.backend);
    assert_backend(&report.backend);
    Ok(())
}

#[test]
fn shell_writes_inside_scope() -> TestResult {
    require_sandbox!();
    let fx = Fixture::new()?;
    let f = fx.work.join("f");
    let out = fx.sh(&format!("echo hi > {}", sh_quote(&f)))?;
    assert!(ok(&out));
    assert_eq!(std::fs::read_to_string(&f)?, "hi\n");
    Ok(())
}

#[test]
fn shell_cannot_write_outside_scope() -> TestResult {
    require_sandbox!();
    let fx = Fixture::new()?;
    for target in [
        fx.outside.join("f"),           // another temp dir
        fx.root.join("sibling"),        // parent of the scope
        fx.work.join("..").join("esc"), // `..` escape
    ] {
        let out = fx.sh(&format!("echo hi > {}", sh_quote(&target)))?;
        assert!(!out.status.success(), "write to {target:?} succeeded");
        let err = String::from_utf8_lossy(&out.stderr).to_lowercase();
        assert!(
            err.contains("permission denied") || err.contains("operation not permitted"),
            "unexpected stderr for {target:?}: {err}"
        );
        assert!(!target.exists(), "{target:?} was created");
    }
    Ok(())
}

#[test]
fn cannot_modify_existing_file_outside_scope() -> TestResult {
    require_sandbox!();
    let fx = Fixture::new()?;
    let victim = fx.outside.join("victim");
    std::fs::write(&victim, b"keep")?;
    let q = sh_quote(&victim);
    for script in [
        format!("echo x >> {q}"),
        format!(": > {q}"), // O_TRUNC
        format!("rm -f {q}"),
        format!("mv {q} {}", sh_quote(&fx.work.join("stolen"))),
        format!("ln -s /etc/passwd {}", sh_quote(&fx.outside.join("ln"))),
        format!("mkdir {}", sh_quote(&fx.outside.join("d"))),
    ] {
        let _ = fx.sh(&script)?;
        assert_eq!(std::fs::read(&victim)?, b"keep", "after `{script}`");
    }
    assert!(!fx.outside.join("ln").exists());
    assert!(!fx.outside.join("d").exists());
    assert!(!fx.work.join("stolen").exists());
    Ok(())
}

#[test]
fn private_tmp_and_dev_null_work() -> TestResult {
    require_sandbox!();
    let fx = Fixture::new()?;
    // The template is explicit on purpose: BSD `mktemp` on macOS ignores `TMPDIR` when called
    // without one (see `bare_mktemp_follows_platform_temp_rules`).
    let out = fx.sh(r#"set -e
        echo discard > /dev/null
        t=$(mktemp "${TMPDIR:?}/forge.XXXXXX")
        echo tmp > "$t"
        case "$t" in "$TMPDIR"*) ;; *) echo "mktemp ignored TMPDIR: $t" >&2; exit 3;; esac
        cat <<EOF > heredoc.txt
here
EOF"#)?;
    assert!(ok(&out));
    assert_eq!(
        std::fs::read_to_string(fx.work.join("heredoc.txt"))?,
        "here\n"
    );
    let entries: Vec<_> = std::fs::read_dir(&fx.tmp)?.collect::<Result<_, _>>()?;
    assert_eq!(
        entries.len(),
        1,
        "temp file must land in the private TMPDIR"
    );
    Ok(())
}

/// GNU `mktemp` (Linux) honours `TMPDIR`, so a bare call lands in the private temp dir.
///
/// BSD `mktemp` (macOS) builds its path from `confstr(_CS_DARWIN_USER_TEMP_DIR)` and only falls
/// back to `TMPDIR` when that is unavailable, so a bare call targets the shared per-user temp dir
/// (`/var/folders/.../T`). That dir is outside the scope and must stay unwritable.
#[test]
fn bare_mktemp_follows_platform_temp_rules() -> TestResult {
    require_sandbox!();
    let fx = Fixture::new()?;
    let out = fx.sh(r#"t=$(mktemp) || exit 7
        case "$t" in "$TMPDIR"*) echo private ;; *) echo shared; rm -f "$t" ;; esac"#)?;
    #[cfg(target_os = "linux")]
    {
        assert!(ok(&out));
        assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "private");
    }
    #[cfg(target_os = "macos")]
    assert_eq!(
        out.status.code(),
        Some(7),
        "mktemp in the shared user temp dir must be denied: stdout={} stderr={}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    Ok(())
}

#[test]
fn git_init_add_commit_inside_scope() -> TestResult {
    require_sandbox!();
    if !on_path("git") {
        eprintln!("SKIP: git not on PATH");
        return Ok(());
    }
    let fx = Fixture::new()?;
    let out = fx.sh("set -e
        git init -q .
        echo content > file.txt
        git add file.txt
        git -c user.name=t -c user.email=t@example.invalid commit -q -m init
        git log --oneline | grep -q init
        git status --porcelain")?;
    assert!(ok(&out));
    assert!(fx.work.join(".git").join("HEAD").exists());
    assert!(String::from_utf8_lossy(&out.stdout).trim().is_empty());
    Ok(())
}

#[test]
fn git_cannot_init_outside_scope() -> TestResult {
    require_sandbox!();
    if !on_path("git") {
        eprintln!("SKIP: git not on PATH");
        return Ok(());
    }
    let fx = Fixture::new()?;
    let target = fx.outside.join("repo");
    let out = fx.run("git", &["init", "-q", &target.to_string_lossy()])?;
    assert!(!out.status.success());
    assert!(!target.join(".git").exists());
    Ok(())
}

#[test]
fn node_writes_inside_scope_only() -> TestResult {
    require_sandbox!();
    if !on_path("node") {
        eprintln!("SKIP: node not on PATH");
        return Ok(());
    }
    let fx = Fixture::new()?;
    let inside = fx.work.join("n.txt");
    let outside = fx.outside.join("n.txt");
    let js = |p: &Path| {
        format!(
            "require('fs').writeFileSync({:?}, 'ok')",
            p.to_string_lossy()
        )
    };

    let out = fx.run("node", &["-e", &js(&inside)])?;
    assert!(ok(&out));
    assert_eq!(std::fs::read_to_string(&inside)?, "ok");

    let out = fx.run("node", &["-e", &js(&outside)])?;
    assert!(!out.status.success());
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(
        err.contains("EACCES") || err.contains("EPERM"),
        "unexpected node error: {err}"
    );
    assert!(!outside.exists());
    Ok(())
}

#[test]
fn read_only_scope_blocks_all_writes() -> TestResult {
    require_sandbox!();
    let fx = Fixture::new()?;
    let (mut cmd, _) = sandboxed_command(&FsWriteScope::new(), "/bin/sh")?;
    let target = fx.work.join("ro");
    let out = cmd
        .args(["-c", &format!("echo x > {}", sh_quote(&target))])
        .output()?;
    assert!(!out.status.success());
    assert!(!target.exists());
    Ok(())
}

#[test]
fn sandbox_is_inherited_by_grandchildren() -> TestResult {
    require_sandbox!();
    let fx = Fixture::new()?;
    let target = fx.outside.join("gc");
    let out = fx.sh(&format!("sh -c 'sh -c \"echo x > {}\"'", target.display()))?;
    assert!(!out.status.success());
    assert!(!target.exists());
    Ok(())
}

#[test]
fn command_can_be_spawned_twice() -> TestResult {
    require_sandbox!();
    let fx = Fixture::new()?;
    let (mut cmd, _) = sandboxed_command(&fx.scope(), "/bin/sh")?;
    cmd.current_dir(&fx.work).args(["-c", "echo x >> twice"]);
    assert!(cmd.status()?.success());
    assert!(cmd.status()?.success());
    assert_eq!(std::fs::read_to_string(fx.work.join("twice"))?, "x\nx\n");
    Ok(())
}

#[cfg(target_os = "linux")]
#[test]
fn landlock_restriction_does_not_leak_into_parent() -> TestResult {
    require_sandbox!();
    // The ruleset is applied after fork; the test process must still write anywhere it could.
    let fx = Fixture::new()?;
    let (mut cmd, _) = sandboxed_command(&fx.scope(), "/bin/true")?;
    assert!(cmd.status()?.success());
    std::fs::write(fx.outside.join("parent-ok"), b"1")?;
    Ok(())
}
