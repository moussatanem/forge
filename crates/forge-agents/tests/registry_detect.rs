//! Registry and detection against a temp dir of fake executables on a custom
//! PATH. No real harness runs, no network.

#![cfg(unix)]
#![allow(clippy::expect_used, clippy::unwrap_used)] // test helpers panic on setup failure

use std::ffi::OsString;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use forge_agents::registry::{CLAUDE_AGENT_ACP, CODEX_ACP};
use forge_agents::{DetectConfig, Registry, ResolveOptions};
use forge_protocol::agent::{HarnessInfo, HarnessKind};

const PROBE: Duration = Duration::from_millis(500);

const GEMINI_HELP_LEGACY: &str = include_str!("fixtures/gemini-help-legacy.txt");

struct Bin {
    dir: tempfile::TempDir,
}

impl Bin {
    fn new() -> Self {
        Self {
            dir: tempfile::tempdir().unwrap(),
        }
    }

    fn path(&self) -> &Path {
        self.dir.path()
    }

    /// Writes an executable `#!/bin/sh` script.
    fn script(&self, name: &str, body: &str) -> PathBuf {
        let p = self.path().join(name);
        std::fs::write(&p, format!("#!/bin/sh\n{body}\n")).unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
        p
    }

    /// A script answering `--version` with `version`.
    fn versioned(&self, name: &str, version: &str) -> PathBuf {
        self.script(
            name,
            &format!("[ \"$1\" = --version ] && {{ echo '{version}'; exit 0; }}\nexit 2"),
        )
    }

    /// A script that starts a grandchild, records its pid and hangs.
    fn hanging(&self, name: &str) -> PathBuf {
        let pidfile = self.path().join(format!("{name}.pid"));
        self.script(
            name,
            &format!(
                "'{}' 30 &\necho $! > '{}'\nwait",
                sleep_bin().display(),
                pidfile.display()
            ),
        )
    }

    fn config(&self) -> DetectConfig {
        DetectConfig::new(self.path().as_os_str().to_owned()).with_probe_timeout(PROBE)
    }
}

/// `sleep` by absolute path: the test PATH holds only the fake executables.
fn sleep_bin() -> PathBuf {
    ["/bin/sleep", "/usr/bin/sleep"]
        .iter()
        .map(PathBuf::from)
        .find(|p| p.is_file())
        .expect("sleep binary")
}

fn info<'a>(list: &'a [HarnessInfo], id: &str) -> &'a HarnessInfo {
    list.iter()
        .find(|h| h.id == id)
        .unwrap_or_else(|| panic!("{id} not listed"))
}

fn pid_alive(pid: &str) -> bool {
    std::process::Command::new("kill")
        .args(["-0", pid])
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

fn os(v: &[&str]) -> Vec<OsString> {
    v.iter().map(OsString::from).collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn detects_fake_harnesses_and_plans_launches() {
    let bin = Bin::new();
    let claude = bin.versioned("claude", "2.1.337 (Claude Code)");
    bin.script(
        "gemini",
        &format!(
            "case \"$1\" in --version) echo 0.70.0;; --help) printf '%s' '{}';; *) exit 2;; esac",
            GEMINI_HELP_LEGACY.replace('\'', "'\\''")
        ),
    );
    bin.versioned("opencode", "2.4.5");
    bin.hanging("goose");
    bin.hanging("aider");
    bin.versioned("node", "v22.21.1");
    let npx = bin.script("npx", "exit 3");
    let demo = bin.script("forge-fake-agent", "exit 0");

    let reg = Registry::new(bin.config().with_demo_program(Some(demo.clone())));
    let started = Instant::now();
    let list = reg.list(false).await;
    let took = started.elapsed();
    // Two hanging probes run concurrently and are cut at the timeout.
    assert!(took < PROBE * 3, "detection took {took:?}");

    let ids: Vec<_> = list.iter().map(|h| h.id.as_str()).collect();
    assert!(!ids.contains(&"agy"), "hidden harness listed");
    assert_eq!(ids.len(), 11);

    let demo_info = info(&list, "demo");
    assert!(demo_info.available);
    assert_eq!(demo_info.kind, HarnessKind::Demo);

    let c = info(&list, "claude-cli");
    assert!(c.available);
    assert_eq!(c.version.as_deref(), Some("2.1.337"));
    assert_eq!(c.install_hint, None);

    let g = info(&list, "gemini");
    assert!(g.available);
    assert_eq!(g.version.as_deref(), Some("0.70.0"));

    assert_eq!(info(&list, "opencode").version.as_deref(), Some("2.4.5"));

    // Found but hung on --version: available, no version, group killed.
    let goose = info(&list, "goose");
    assert!(goose.available);
    assert_eq!(goose.version, None);
    for name in ["goose", "aider"] {
        let pid = std::fs::read_to_string(bin.path().join(format!("{name}.pid"))).unwrap();
        let pid = pid.trim();
        let deadline = Instant::now() + Duration::from_secs(3);
        while pid_alive(pid) && Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(!pid_alive(pid), "{name} grandchild {pid} survived");
    }

    let codex = info(&list, "codex-cli");
    assert!(!codex.available);
    assert_eq!(
        codex.missing_reason.as_deref(),
        Some("codex not found on PATH")
    );
    assert!(codex.install_hint.is_some());

    // Node adapters missing on PATH, Node 22 + npx present: via npx.
    for (id, pin) in [("claude-acp", CLAUDE_AGENT_ACP), ("codex-acp", CODEX_ACP)] {
        let h = info(&list, id);
        assert!(h.available, "{id}");
        assert_eq!(h.via_npx, Some(true), "{id}");
        assert_eq!(h.version.as_deref(), Some(pin.version));
        assert!(h.install_hint.as_deref().unwrap().contains(&pin.spec()));
    }
    assert!(info(&list, "custom").available);

    // --- launch plans ---
    let no_npx = ResolveOptions::default();
    let npx_ok = ResolveOptions {
        allow_npx: true,
        ..Default::default()
    };

    let r = reg.resolve("gemini", &no_npx).await.unwrap();
    assert_eq!(r.plan.args, os(&["--experimental-acp"]));
    assert_eq!(r.plan.program, bin.path().join("gemini"));
    assert!(r.adapter.capabilities().acp);

    let r = reg.resolve("opencode", &no_npx).await.unwrap();
    assert_eq!(r.plan.args, os(&["acp"]));
    let path_env = (OsString::from("PATH"), bin.path().as_os_str().to_owned());
    assert!(r.plan.env.contains(&path_env));

    let r = reg.resolve("demo", &no_npx).await.unwrap();
    assert_eq!(r.plan.program, demo);
    assert!(r.plan.args.is_empty());
    assert!(r.adapter.capabilities().usage && r.adapter.capabilities().cost);

    // demo-alt: the same binary with the alt persona, never a real harness.
    assert!(info(&list, "demo-alt").available);
    let r = reg.resolve("demo-alt", &no_npx).await.unwrap();
    assert_eq!(r.plan.program, demo);
    assert_eq!(r.plan.args, os(&["--persona", "alt"]));
    assert_eq!(r.plan.kind, HarnessKind::Demo);

    let e = reg.resolve("claude-acp", &no_npx).await.unwrap_err();
    assert!(e.reason.contains("allowNpx"), "{e}");
    assert!(e.install_hint.is_some());

    let r = reg.resolve("claude-acp", &npx_ok).await.unwrap();
    assert_eq!(r.plan.program, npx);
    assert_eq!(
        r.plan.args,
        os(&["-y", "@agentclientprotocol/claude-agent-acp@0.115.1"])
    );
    assert!(r.plan.via_npx);
    let r = reg.resolve("codex-acp", &npx_ok).await.unwrap();
    assert_eq!(
        r.plan.args,
        os(&["-y", "@agentclientprotocol/codex-acp@2.13.0"])
    );

    // PTY presets resolve to the PTY adapter.
    let r = reg.resolve("claude-cli", &no_npx).await.unwrap();
    assert_eq!(r.plan.program, claude);
    assert!(r.plan.args.is_empty());
    assert!(r.plan.capabilities.live_terminal);
    let caps = r.adapter.capabilities();
    assert!(caps.live_terminal && caps.cancel && !caps.acp);
    assert!(!caps.structured_updates && !caps.permissions);

    let custom = ResolveOptions {
        custom_command: Some(os(&["claude", "--model", "x"])),
        ..Default::default()
    };
    let r = reg.resolve("custom", &custom).await.unwrap();
    assert_eq!(r.plan.program, claude);
    assert_eq!(r.plan.args, os(&["--model", "x"]));
    assert!(r.adapter.capabilities().live_terminal);
    let e = reg.resolve("custom", &no_npx).await.unwrap_err();
    assert_eq!(e.reason, "no command given");
    for empty in [vec![], os(&[""]), os(&["", "--flag"])] {
        let opts = ResolveOptions {
            custom_command: Some(empty),
            ..Default::default()
        };
        let e = reg.resolve("custom", &opts).await.unwrap_err();
        assert_eq!(e.reason, "no command given");
    }
    let missing = ResolveOptions {
        custom_command: Some(os(&["no-such-tool"])),
        ..Default::default()
    };
    assert!(reg.plan("custom", &missing).await.is_err());

    let e = reg.plan("codex-cli", &no_npx).await.unwrap_err();
    assert_eq!(e.reason, "codex not found on PATH");
    assert!(reg.plan("agy", &no_npx).await.is_err(), "hidden");
    let e = reg.plan("nope", &no_npx).await.unwrap_err();
    assert_eq!(e.reason, "unknown harness");
}

#[tokio::test]
async fn adapter_on_path_wins_over_npx() {
    let bin = Bin::new();
    let adapter = bin.versioned("claude-agent-acp", "0.115.1");
    bin.versioned("node", "v22.1.0");
    bin.script("npx", "exit 3");
    let reg = Registry::new(bin.config());
    let list = reg.list(false).await;
    let h = info(&list, "claude-acp");
    assert!(h.available);
    assert_eq!(h.via_npx, None);
    let r = reg
        .resolve("claude-acp", &ResolveOptions::default())
        .await
        .unwrap();
    assert_eq!(r.plan.program, adapter);
    assert!(r.plan.args.is_empty());
    assert!(!r.plan.via_npx);
}

#[tokio::test]
async fn old_or_missing_node_blocks_npx() {
    let bin = Bin::new();
    bin.versioned("node", "v18.20.0");
    bin.script("npx", "exit 3");
    let reg = Registry::new(bin.config());
    let list = reg.list(false).await;
    let claude = info(&list, "claude-acp");
    assert!(!claude.available);
    let reason = claude.missing_reason.as_deref().unwrap();
    assert!(
        reason.contains("too old") && reason.contains("22"),
        "{reason}"
    );
    // codex-acp declares no Node minimum.
    assert_eq!(info(&list, "codex-acp").via_npx, Some(true));
    let opts = ResolveOptions {
        allow_npx: true,
        ..Default::default()
    };
    assert!(reg.resolve("claude-acp", &opts).await.is_err());

    let empty = Bin::new();
    let reg = Registry::new(empty.config());
    let list = reg.list(false).await;
    for id in ["claude-acp", "codex-acp"] {
        let h = info(&list, id);
        assert!(!h.available);
        assert!(
            h.missing_reason.as_deref().unwrap().contains("Node.js"),
            "{id}"
        );
    }
    let demo = info(&list, "demo");
    assert!(!demo.available, "no demo program configured");
    let e = reg.resolve("claude-acp", &opts).await.unwrap_err();
    assert!(e.reason.contains("Node.js"), "{e}");
}

#[tokio::test]
async fn gemini_defaults_to_acp_flag() {
    let bin = Bin::new();
    bin.script(
        "gemini",
        "case \"$1\" in --version) echo 0.72.1;; --help) echo '  --acp  Starts the agent in ACP mode';; esac",
    );
    let reg = Registry::new(bin.config());
    let r = reg
        .resolve("gemini", &ResolveOptions::default())
        .await
        .unwrap();
    assert_eq!(r.plan.args, os(&["--acp"]));
}

#[tokio::test]
async fn cache_and_refresh() {
    let bin = Bin::new();
    let counter = bin.path().join("count");
    bin.script(
        "opencode",
        &format!("echo x >> '{}'\necho 2.4.5", counter.display()),
    );
    let runs = || {
        std::fs::read_to_string(&counter)
            .map(|s| s.lines().count())
            .unwrap_or(0)
    };
    let reg = Registry::new(bin.config().with_ttl(Duration::from_millis(300)));
    reg.list(false).await;
    assert_eq!(runs(), 1);
    reg.list(false).await;
    let _ = reg.plan("opencode", &ResolveOptions::default()).await;
    assert_eq!(runs(), 1, "served from cache");
    reg.list(true).await;
    assert_eq!(runs(), 2, "refresh probes again");
    tokio::time::sleep(Duration::from_millis(400)).await;
    reg.list(false).await;
    assert_eq!(runs(), 3, "expired cache probes again");

    // A harness installed after detection is found on resolve (one
    // automatic refresh when the cache says unavailable).
    bin.versioned("goose", "1.20.0");
    let r = reg.resolve("goose", &ResolveOptions::default()).await;
    assert!(r.is_ok(), "{r:?}");
    assert_eq!(runs(), 3, "launching goose probes only goose");
}

#[tokio::test]
async fn launching_detects_only_the_requested_harness() {
    let bin = Bin::new();
    let log = bin.path().join("calls.log");
    for name in [
        "claude",
        "codex",
        "aider",
        "gemini",
        "opencode",
        "goose",
        "agy",
        "node",
        "npx",
        "claude-agent-acp",
        "codex-acp",
        "mytool",
    ] {
        bin.script(name, &format!("echo \"{name} $*\" >> '{}'", log.display()));
    }
    let calls = || std::fs::read_to_string(&log).unwrap_or_default();
    let demo = bin.script("forge-fake-agent", "exit 0");
    let reg = Registry::new(bin.config().with_demo_program(Some(demo)));
    let opts = ResolveOptions {
        custom_command: Some(vec![OsString::from("mytool"), OsString::from("--x")]),
        ..ResolveOptions::default()
    };
    // Demo, custom commands and plain binaries: a PATH lookup, no process.
    for id in [
        "demo",
        "demo-alt",
        "custom",
        "claude-cli",
        "codex-cli",
        "aider",
        "opencode",
        "goose",
        "claude-acp",
        "codex-acp",
    ] {
        let r = reg.plan(id, &opts).await;
        assert!(r.is_ok(), "{id}: {r:?}");
        assert_eq!(calls(), "", "{id} ran a process");
    }
    // Gemini needs `--help` for its ACP flag, and nothing else.
    reg.plan("gemini", &opts).await.unwrap();
    assert_eq!(calls(), "gemini --help\n");
}

#[tokio::test]
async fn unavailable_acp_harness_suggests_its_terminal_version() {
    let bin = Bin::new();
    let reg = Registry::new(bin.config());
    for (id, alt) in [("claude-acp", "claude-cli"), ("codex-acp", "codex-cli")] {
        let e = reg
            .resolve(id, &ResolveOptions::default())
            .await
            .unwrap_err();
        assert_eq!(e.alternative.as_deref(), Some(alt), "{id}");
        assert_eq!(Registry::alternative(id), Some(alt));
        let list = reg.list(false).await;
        assert_eq!(info(&list, id).alternative.as_deref(), Some(alt));
    }
    let e = reg
        .resolve("goose", &ResolveOptions::default())
        .await
        .unwrap_err();
    assert_eq!(e.alternative, None);
}

#[tokio::test]
async fn relative_custom_commands_are_refused() {
    let bin = Bin::new();
    bin.script("tool", "exit 0");
    let reg = Registry::new(bin.config());
    for cmd in ["./tool", "bin/tool", "../tool"] {
        let opts = ResolveOptions {
            custom_command: Some(vec![OsString::from(cmd)]),
            ..ResolveOptions::default()
        };
        let e = reg.plan("custom", &opts).await.unwrap_err();
        assert!(e.reason.contains("relative command path"), "{cmd}: {e}");
    }
    let opts = ResolveOptions {
        custom_command: Some(vec![OsString::from("tool"), OsString::from("-v")]),
        ..ResolveOptions::default()
    };
    let p = reg.plan("custom", &opts).await.unwrap();
    assert_eq!(p.program, bin.path().join("tool"));
    assert_eq!(p.args, os(&["-v"]));
}
