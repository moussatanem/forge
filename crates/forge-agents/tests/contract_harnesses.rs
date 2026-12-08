//! Opt-in contract tests against the real harnesses installed on this
//! machine (D-016). Skipped unless `FORGE_CONTRACT=1`. They only run
//! `--version` / `--help` (detection probes): no session, no model call, no
//! cost.
//!
//! ```sh
//! FORGE_CONTRACT=1 cargo test -p forge-agents --test contract_harnesses -- --nocapture
//! ```

#![allow(clippy::expect_used, clippy::unwrap_used)] // test helpers panic on setup failure

use forge_agents::{DetectConfig, Registry, ResolveOptions};
use forge_protocol::agent::HarnessKind;

fn enabled() -> bool {
    std::env::var_os("FORGE_CONTRACT").is_some_and(|v| v == "1")
}

#[tokio::test(flavor = "multi_thread")]
async fn installed_harnesses_report_versions() {
    if !enabled() {
        eprintln!("skipped: set FORGE_CONTRACT=1 to probe installed harnesses");
        return;
    }
    let reg = Registry::new(DetectConfig::from_process_env());
    let list = reg.list(true).await;
    let mut probed = 0;
    for h in &list {
        eprintln!(
            "{:<12} available={:<5} version={:<12} npx={:?} missing={:?}",
            h.id,
            h.available,
            h.version.as_deref().unwrap_or("-"),
            h.via_npx,
            h.missing_reason
        );
        let installed = h.available && h.via_npx.is_none();
        if installed && h.kind != HarnessKind::Demo && h.id != "custom" {
            probed += 1;
            assert!(
                h.version.as_deref().is_some_and(|v| !v.is_empty()),
                "{} is installed but reported no version",
                h.id
            );
            let plan = reg
                .plan(&h.id, &ResolveOptions::default())
                .await
                .expect("installed harness has a launch plan");
            assert!(plan.program.is_absolute());
        }
    }
    eprintln!("{probed} installed harness(es) probed");
}

/// PTY presets: the installed CLI starts an interactive session by default
/// (what the PTY adapter relies on). Only `--help` is run; never a session.
#[tokio::test(flavor = "multi_thread")]
async fn installed_pty_harnesses_answer_help() {
    if !enabled() {
        eprintln!("skipped: set FORGE_CONTRACT=1 to probe installed harnesses");
        return;
    }
    let reg = Registry::new(DetectConfig::from_process_env());
    for id in ["claude-cli", "codex-cli", "aider"] {
        let Ok(r) = reg.resolve(id, &ResolveOptions::default()).await else {
            eprintln!("{id:<12} not installed");
            continue;
        };
        assert!(r.adapter.capabilities().live_terminal, "{id}");
        let out = tokio::time::timeout(
            std::time::Duration::from_secs(20),
            tokio::process::Command::new(&r.plan.program)
                .arg("--help")
                .stdin(std::process::Stdio::null())
                .kill_on_drop(true)
                .output(),
        )
        .await
        .expect("--help in time")
        .expect("run --help");
        assert!(out.status.success(), "{id} --help failed");
        let help = String::from_utf8_lossy(&out.stdout).to_lowercase();
        assert!(help.contains("usage"), "{id} --help shows usage");
        eprintln!("{id:<12} --help ok ({} bytes)", help.len());
    }
}
