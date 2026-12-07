//! Spike D: run a command (default: an interactive `$SHELL`) with writes confined to one directory.
//!
//! ```text
//! cargo run -p forge-policy --example sandbox_shell -- <writable-dir> [program [args...]]
//! ```
//!
//! A private temp dir is created inside a fresh system temp directory and exported as `TMPDIR`.
//! Everything outside `<writable-dir>`, that temp dir and a few terminal device nodes is
//! read-only for the child. If the sandbox cannot be applied, nothing runs (exit code 2).

use std::process::ExitCode;

use forge_policy::sandbox::{FsWriteScope, detect_landlock, sandboxed_command};

fn main() -> ExitCode {
    match run() {
        Ok(code) => code,
        Err(e) => {
            eprintln!("sandbox_shell: {e}");
            ExitCode::from(2)
        }
    }
}

fn run() -> Result<ExitCode, Box<dyn std::error::Error>> {
    let mut args = std::env::args_os().skip(1);
    let Some(dir) = args.next() else {
        return Err("usage: sandbox_shell <writable-dir> [program [args...]]".into());
    };
    let program = args
        .next()
        .or_else(|| std::env::var_os("SHELL"))
        .unwrap_or_else(|| "/bin/sh".into());

    let tmp_root = tempfile::Builder::new()
        .prefix("forge-sandbox-tmp-")
        .tempdir()?;

    eprintln!("landlock: {}", detect_landlock());
    let scope = FsWriteScope::new()
        .allow_write(&dir)
        .private_tmp(tmp_root.path());
    let (mut cmd, report) = sandboxed_command(&scope, &program)?;
    eprintln!("sandbox: {report:?}");

    cmd.args(args).current_dir(&dir);
    let status = cmd.status()?;
    Ok(match status.code() {
        Some(c) => ExitCode::from(u8::try_from(c).unwrap_or(1)),
        None => ExitCode::from(1),
    })
}
