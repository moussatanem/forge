//! The harness table and launch planning (D-012, D-017, D-038).
//!
//! Every harness the daemon can launch is one [`HarnessDef`] row: id, display
//! name, transport, how to find and start it. Vendor-specific launch details
//! (binary names, subcommands, flags, npm pins) live only in this table and
//! in [`crate::detect`]; callers work with harness ids.
//!
//! [`Registry`] combines the table with cached detection: `list` answers
//! `agent.harnesses`, `resolve` gives an adapter plus program, args and env
//! for `agent.create`.

use std::ffi::OsString;
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use forge_protocol::agent::{AgentId, Capabilities, HarnessInfo, HarnessKind};

use crate::acp::AcpAdapter;
use crate::adapter::{Adapter, LaunchSpec};
use crate::detect::{DetectConfig, Detection, Detector, NodeInfo, Snapshot};
use crate::pty::PtyAdapter;

/// An npm package launched through `npx`, pinned to an exact version.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NpmPin {
    /// Package name, e.g. `@agentclientprotocol/claude-agent-acp`.
    pub package: &'static str,
    /// Exact version; never a range or a dist-tag.
    pub version: &'static str,
    /// Executable the package installs (looked up on PATH first).
    pub bin: &'static str,
    /// Lowest Node.js major version the package declares (`engines.node`).
    pub min_node_major: Option<u32>,
}

impl NpmPin {
    /// `package@version`.
    pub fn spec(&self) -> String {
        format!("{}@{}", self.package, self.version)
    }

    /// Arguments for `npx`: `-y package@version`.
    pub fn npx_args(&self) -> Vec<OsString> {
        vec![OsString::from("-y"), OsString::from(self.spec())]
    }

    /// Global install command, for hints.
    pub fn install_command(&self) -> String {
        format!("npm install -g {}", self.spec())
    }

    /// `true` when `node` satisfies the package's Node.js requirement.
    pub fn node_ok(&self, node: &NodeInfo) -> bool {
        match (self.min_node_major, node.major) {
            (None, _) => true,
            (Some(min), Some(major)) => major >= min,
            (Some(_), None) => false,
        }
    }
}

/// Claude Code over ACP: <https://www.npmjs.com/package/@agentclientprotocol/claude-agent-acp>
/// (Apache-2.0, `engines.node >= 22`).
pub const CLAUDE_AGENT_ACP: NpmPin = NpmPin {
    package: "@agentclientprotocol/claude-agent-acp",
    version: "0.115.1",
    bin: "claude-agent-acp",
    min_node_major: Some(22),
};

/// Codex over ACP: <https://www.npmjs.com/package/@agentclientprotocol/codex-acp>
/// (Apache-2.0, no `engines` field).
pub const CODEX_ACP: NpmPin = NpmPin {
    package: "@agentclientprotocol/codex-acp",
    version: "2.13.0",
    bin: "codex-acp",
    min_node_major: None,
};

/// Gemini CLI flag for ACP mode in current builds.
pub const GEMINI_ACP_FLAG: &str = "--acp";
/// Gemini CLI flag for ACP mode in older builds (deprecated alias today).
pub const GEMINI_LEGACY_ACP_FLAG: &str = "--experimental-acp";

/// How a harness is found and started.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum LaunchDef {
    /// The built-in Demo agent (`forge-fake-agent`) with fixed arguments;
    /// its path comes from [`DetectConfig`]. Never resolves a real harness.
    Demo {
        /// Arguments (e.g. `--persona alt`).
        args: &'static [&'static str],
    },
    /// An executable on PATH with fixed arguments.
    Binary {
        /// Executable name looked up on PATH.
        program: &'static str,
        /// Arguments.
        args: &'static [&'static str],
    },
    /// A Node ACP adapter: its executable on PATH, else opt-in `npx` (D-038).
    NodeAdapter(NpmPin),
    /// Gemini CLI: `--acp`, or `--experimental-acp` when `--help` shows only
    /// that one.
    Gemini,
    /// A user-supplied command, run in a PTY.
    Custom,
}

impl LaunchDef {
    /// Executable name looked up on PATH, if fixed.
    pub fn program(&self) -> Option<&'static str> {
        match self {
            Self::Binary { program, .. } => Some(program),
            Self::NodeAdapter(pin) => Some(pin.bin),
            Self::Gemini => Some("gemini"),
            Self::Demo { .. } | Self::Custom => None,
        }
    }
}

/// One row of the harness table.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HarnessDef {
    /// Stable id ([`HarnessInfo::id`]).
    pub id: &'static str,
    /// Display name.
    pub name: &'static str,
    /// Transport.
    pub kind: HarnessKind,
    /// Not listed and not launchable (e.g. pending a terms review).
    pub hidden: bool,
    /// How to find and start it.
    pub launch: LaunchDef,
    /// Shown when it is missing.
    pub install_hint: Option<&'static str>,
    /// Id of another harness that can stand in for this one, suggested when
    /// this one is unavailable (e.g. the terminal version of an ACP harness).
    pub alternative: Option<&'static str>,
}

impl HarnessDef {
    /// Capabilities the adapter for this harness advertises. Telemetry
    /// (usage, cost, context window) is claimed only where it is known to be
    /// reported; everything else is optional and discovered at runtime.
    pub fn capabilities(&self) -> Capabilities {
        match self.kind {
            HarnessKind::Demo => Capabilities {
                usage: true,
                cost: true,
                context_window: true,
                ..AcpAdapter::base_capabilities()
            },
            HarnessKind::Acp => AcpAdapter::base_capabilities(),
            HarnessKind::Pty => PtyAdapter::base_capabilities(),
        }
    }
}

/// Id of the built-in Demo agent.
pub const DEMO: &str = "demo";
/// Id of the second built-in Demo agent: the same binary with
/// `--persona alt`, so tests and demos can tell two agents apart (fork).
pub const DEMO_ALT: &str = "demo-alt";
/// Id of the user-command PTY harness.
pub const CUSTOM: &str = "custom";

/// Every harness Forge knows, in display order.
pub const HARNESSES: &[HarnessDef] = &[
    HarnessDef {
        id: DEMO,
        name: "Demo agent",
        kind: HarnessKind::Demo,
        hidden: false,
        launch: LaunchDef::Demo { args: &[] },
        install_hint: None,
        alternative: None,
    },
    HarnessDef {
        id: DEMO_ALT,
        name: "Demo agent (alt)",
        kind: HarnessKind::Demo,
        hidden: false,
        launch: LaunchDef::Demo {
            args: &["--persona", "alt"],
        },
        install_hint: None,
        alternative: None,
    },
    HarnessDef {
        id: "claude-acp",
        name: "Claude Code (ACP)",
        kind: HarnessKind::Acp,
        hidden: false,
        launch: LaunchDef::NodeAdapter(CLAUDE_AGENT_ACP),
        install_hint: Some(
            "npm install -g @agentclientprotocol/claude-agent-acp@0.115.1 (needs Node.js 22+), \
             then log in with `claude`",
        ),
        alternative: Some("claude-cli"),
    },
    HarnessDef {
        id: "codex-acp",
        name: "Codex (ACP)",
        kind: HarnessKind::Acp,
        hidden: false,
        launch: LaunchDef::NodeAdapter(CODEX_ACP),
        install_hint: Some(
            "npm install -g @agentclientprotocol/codex-acp@2.13.0, then log in with `codex login`",
        ),
        alternative: Some("codex-cli"),
    },
    HarnessDef {
        id: "gemini",
        name: "Gemini CLI",
        kind: HarnessKind::Acp,
        hidden: false,
        launch: LaunchDef::Gemini,
        install_hint: Some("npm install -g @google/gemini-cli, then run `gemini` once to log in"),
        alternative: None,
    },
    HarnessDef {
        id: "opencode",
        name: "OpenCode",
        kind: HarnessKind::Acp,
        hidden: false,
        launch: LaunchDef::Binary {
            program: "opencode",
            args: &["acp"],
        },
        install_hint: Some("see https://opencode.ai, then `opencode auth login`"),
        alternative: None,
    },
    HarnessDef {
        id: "goose",
        name: "Goose",
        kind: HarnessKind::Acp,
        hidden: false,
        launch: LaunchDef::Binary {
            program: "goose",
            args: &["acp"],
        },
        install_hint: Some("see https://block.github.io/goose, then `goose configure`"),
        alternative: None,
    },
    HarnessDef {
        id: "agy",
        name: "Antigravity CLI",
        kind: HarnessKind::Acp,
        hidden: true,
        launch: LaunchDef::Binary {
            program: "agy",
            args: &["acp"],
        },
        install_hint: None,
        alternative: None,
    },
    HarnessDef {
        id: "claude-cli",
        name: "Claude Code (terminal)",
        kind: HarnessKind::Pty,
        hidden: false,
        launch: LaunchDef::Binary {
            program: "claude",
            args: &[],
        },
        install_hint: Some("see https://code.claude.com, then run `claude` once to log in"),
        alternative: None,
    },
    HarnessDef {
        id: "codex-cli",
        name: "Codex CLI (terminal)",
        kind: HarnessKind::Pty,
        hidden: false,
        launch: LaunchDef::Binary {
            program: "codex",
            args: &[],
        },
        install_hint: Some("npm install -g @openai/codex, then `codex login`"),
        alternative: None,
    },
    HarnessDef {
        id: "aider",
        name: "Aider",
        kind: HarnessKind::Pty,
        hidden: false,
        launch: LaunchDef::Binary {
            program: "aider",
            args: &[],
        },
        install_hint: Some("python -m pip install aider-install && aider-install"),
        alternative: None,
    },
    HarnessDef {
        id: CUSTOM,
        name: "Custom command",
        kind: HarnessKind::Pty,
        hidden: false,
        launch: LaunchDef::Custom,
        install_hint: None,
        alternative: None,
    },
];

/// The table row for `id`, hidden ones included.
pub fn find(id: &str) -> Option<&'static HarnessDef> {
    HARNESSES.iter().find(|h| h.id == id)
}

/// Picks the Gemini CLI ACP flag from its `--help` text: `--acp` when listed,
/// else `--experimental-acp` when that is the only one listed, else `--acp`.
pub fn gemini_acp_flag(help: &str) -> &'static str {
    let mut legacy = false;
    for tok in help.split_whitespace() {
        let tok = tok.trim_end_matches([',', ';']);
        let tok = tok.split('=').next().unwrap_or(tok);
        if tok == GEMINI_ACP_FLAG {
            return GEMINI_ACP_FLAG;
        }
        legacy |= tok == GEMINI_LEGACY_ACP_FLAG;
    }
    if legacy {
        GEMINI_LEGACY_ACP_FLAG
    } else {
        GEMINI_ACP_FLAG
    }
}

/// Why a harness cannot be launched. Maps to the protocol's
/// `HarnessUnavailable` error.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub struct HarnessUnavailable {
    /// Requested harness id.
    pub harness_id: String,
    /// Human-readable reason.
    pub reason: String,
    /// How to fix it, when known.
    pub install_hint: Option<String>,
    /// Id of a harness to suggest instead ([`HarnessDef::alternative`]).
    pub alternative: Option<String>,
}

impl fmt::Display for HarnessUnavailable {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "harness {}: {}", self.harness_id, self.reason)?;
        if let Some(h) = &self.install_hint {
            write!(f, " (install: {h})")?;
        }
        Ok(())
    }
}

impl HarnessUnavailable {
    fn new(id: &str, reason: impl Into<String>, hint: Option<String>) -> Self {
        Self {
            harness_id: id.to_owned(),
            reason: reason.into(),
            install_hint: hint,
            alternative: find(id).and_then(|d| d.alternative).map(str::to_owned),
        }
    }
}

/// Per-launch options from `agent.create`.
#[derive(Debug, Clone, Default)]
pub struct ResolveOptions {
    /// The user allowed a pinned `npx` launch for this agent (D-038).
    pub allow_npx: bool,
    /// Command line for the `custom` harness: program then arguments. The
    /// program must be an absolute path or a bare name looked up on PATH;
    /// relative paths such as `./run.sh` are refused (they would resolve
    /// against the daemon's working directory, not the agent's).
    pub custom_command: Option<Vec<OsString>>,
}

/// Everything needed to start one harness, without the adapter.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LaunchPlan {
    /// Harness id.
    pub harness_id: String,
    /// Transport.
    pub kind: HarnessKind,
    /// Absolute executable path.
    pub program: PathBuf,
    /// Arguments.
    pub args: Vec<OsString>,
    /// Extra environment on top of the daemon's (PATH used for detection).
    pub env: Vec<(OsString, OsString)>,
    /// What the adapter advertises.
    pub capabilities: Capabilities,
    /// Launched through `npx`.
    pub via_npx: bool,
    /// Working directory for the process when it must differ from the
    /// agent's (`npx` runs in a Forge-owned directory, see
    /// [`DetectConfig::npx_cwd`]). The agent's directory still reaches the
    /// harness as the ACP `session/new` cwd.
    pub process_cwd: Option<PathBuf>,
}

impl LaunchPlan {
    /// The [`LaunchSpec`] for one agent.
    pub fn launch_spec(
        &self,
        agent_id: AgentId,
        cwd: PathBuf,
        initial_prompt: Option<String>,
    ) -> LaunchSpec {
        LaunchSpec {
            agent_id,
            program: self.program.clone(),
            args: self.args.clone(),
            env: self.env.clone(),
            cwd,
            process_cwd: self.process_cwd.clone(),
            initial_prompt,
        }
    }
}

/// A launch plan with the adapter that runs it.
#[derive(Clone)]
pub struct ResolvedHarness {
    /// What to start.
    pub plan: LaunchPlan,
    /// Who starts it.
    pub adapter: Arc<dyn Adapter>,
}

impl fmt::Debug for ResolvedHarness {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ResolvedHarness")
            .field("plan", &self.plan)
            .finish_non_exhaustive()
    }
}

/// The harness table plus cached detection. One per daemon.
#[derive(Debug)]
pub struct Registry {
    detector: Detector,
}

impl Registry {
    /// A registry detecting harnesses with `config`.
    pub fn new(config: DetectConfig) -> Self {
        Self {
            detector: Detector::new(config),
        }
    }

    /// The detector (cache, PATH).
    pub fn detector(&self) -> &Detector {
        &self.detector
    }

    /// `agent.harnesses`: every visible harness with its availability.
    /// Detection is cached; `refresh` forces a new probe.
    pub async fn list(&self, refresh: bool) -> Vec<HarnessInfo> {
        self.detector.snapshot(refresh).await.infos()
    }

    /// Id of the harness to suggest when `id` is unavailable, if any.
    pub fn alternative(id: &str) -> Option<&'static str> {
        find(id).and_then(|d| d.alternative)
    }

    /// How to launch `id` (any transport).
    ///
    /// Uses the cached `list` detection when it is fresh and says the
    /// harness can start. Otherwise detects **only this harness** (see
    /// [`crate::detect::detect_for_launch`]): starting one agent never probes
    /// the others, and the Demo agent and custom commands run no process at
    /// all.
    pub async fn plan(
        &self,
        id: &str,
        opts: &ResolveOptions,
    ) -> Result<LaunchPlan, HarnessUnavailable> {
        let def = find(id)
            .filter(|d| !d.hidden)
            .ok_or_else(|| HarnessUnavailable::new(id, "unknown harness", None))?;
        if let Some(snap) = self.detector.cached().await
            && snap.get(id).is_some_and(|d| d.info.available)
        {
            return plan_from(def, &snap, opts);
        }
        // Not cached, or cached as missing (maybe installed since).
        let snap = self.detector.detect_for_launch(def).await;
        plan_from(def, &snap, opts)
    }

    /// `agent.create`: the launch plan plus the adapter that runs it.
    pub async fn resolve(
        &self,
        id: &str,
        opts: &ResolveOptions,
    ) -> Result<ResolvedHarness, HarnessUnavailable> {
        let plan = self.plan(id, opts).await?;
        let adapter: Arc<dyn Adapter> = match plan.kind {
            HarnessKind::Acp | HarnessKind::Demo => {
                Arc::new(AcpAdapter::with_capabilities(plan.capabilities))
            }
            HarnessKind::Pty => Arc::new(PtyAdapter::for_harness(id)),
        };
        Ok(ResolvedHarness { plan, adapter })
    }
}

/// Builds the launch plan for `def` from a detection snapshot.
pub fn plan_from(
    def: &HarnessDef,
    snap: &Snapshot,
    opts: &ResolveOptions,
) -> Result<LaunchPlan, HarnessUnavailable> {
    let id = def.id;
    let hint = def.install_hint.map(str::to_owned);
    let det = snap.get(id);
    let found = det.and_then(|d| d.program.clone());
    let plan = |program: PathBuf, args: Vec<OsString>, via_npx: bool| LaunchPlan {
        harness_id: id.to_owned(),
        kind: def.kind,
        program,
        args,
        env: snap.child_env(),
        capabilities: def.capabilities(),
        via_npx,
        process_cwd: None,
    };
    let missing = |d: Option<&Detection>| {
        d.and_then(|d| d.missing_reason.clone())
            .unwrap_or_else(|| "not found".to_owned())
    };
    match def.launch {
        LaunchDef::Demo { args } => {
            let program = found.ok_or_else(|| HarnessUnavailable::new(id, missing(det), None))?;
            Ok(plan(
                program,
                args.iter().map(OsString::from).collect(),
                false,
            ))
        }
        LaunchDef::Binary { args, .. } => {
            let program = found.ok_or_else(|| HarnessUnavailable::new(id, missing(det), hint))?;
            Ok(plan(
                program,
                args.iter().map(OsString::from).collect(),
                false,
            ))
        }
        LaunchDef::Gemini => {
            let program = found.ok_or_else(|| HarnessUnavailable::new(id, missing(det), hint))?;
            let flag = det.and_then(|d| d.acp_flag).unwrap_or(GEMINI_ACP_FLAG);
            Ok(plan(program, vec![OsString::from(flag)], false))
        }
        LaunchDef::NodeAdapter(pin) => {
            if let Some(program) = found {
                return Ok(plan(program, Vec::new(), false));
            }
            let npx = snap
                .node
                .as_ref()
                .filter(|n| pin.node_ok(n))
                .and_then(|n| n.npx.clone());
            match npx {
                Some(_) if !opts.allow_npx => Err(HarnessUnavailable::new(
                    id,
                    format!(
                        "{} is not installed; running it through npx ({}) needs allowNpx",
                        pin.bin,
                        pin.spec()
                    ),
                    hint,
                )),
                Some(npx) => {
                    let cwd = npx_cwd(snap.npx_cwd.as_deref()).map_err(|e| {
                        HarnessUnavailable::new(
                            id,
                            format!("cannot prepare the npx working directory: {e}"),
                            hint.clone(),
                        )
                    })?;
                    Ok(LaunchPlan {
                        process_cwd: Some(cwd),
                        ..plan(npx, pin.npx_args(), true)
                    })
                }
                None => Err(HarnessUnavailable::new(id, missing(det), hint)),
            }
        }
        LaunchDef::Custom => {
            let cmd = opts
                .custom_command
                .as_deref()
                .filter(|c| c.first().is_some_and(|p| !p.is_empty()))
                .ok_or_else(|| HarnessUnavailable::new(id, "no command given", None))?;
            let first = Path::new(&cmd[0]);
            if !first.is_absolute() && first.components().count() > 1 {
                return Err(HarnessUnavailable::new(
                    id,
                    format!(
                        "relative command path {}: use an absolute path or a command name on PATH",
                        first.display()
                    ),
                    None,
                ));
            }
            let program = snap.which(first).ok_or_else(|| {
                HarnessUnavailable::new(
                    id,
                    format!("command not found: {}", cmd[0].to_string_lossy()),
                    None,
                )
            })?;
            Ok(plan(program, cmd[1..].to_vec(), false))
        }
    }
}

/// `package.json` written into the `npx` working directory. It makes that
/// directory npm's project root, so npm does not walk up into parent
/// directories looking for one.
const NPX_PACKAGE_JSON: &str = "{\"name\": \"forge-npx\", \"private\": true}\n";

/// The working directory for an `npx` launch: the configured Forge-owned
/// directory (created, with a `package.json`, if needed), else the user's
/// home directory. Never the agent's worktree: npm would read the repo's
/// `package.json`, `.npmrc` and `node_modules/.bin`, which are repo-supplied
/// and untrusted (D-015). `-y` already answers npx's install question, so
/// `npm_config_yes` is not set, and no `--prefix` is passed.
fn npx_cwd(configured: Option<&Path>) -> std::io::Result<PathBuf> {
    if let Some(dir) = configured {
        std::fs::create_dir_all(dir)?;
        let manifest = dir.join("package.json");
        if !manifest.exists() {
            std::fs::write(&manifest, NPX_PACKAGE_JSON)?;
        }
        return Ok(dir.to_path_buf());
    }
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .filter(|h| h.is_absolute() && h.is_dir())
        .unwrap_or_else(|| PathBuf::from("/"));
    Ok(home)
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::*;

    #[test]
    fn ids_are_unique_and_well_formed() {
        let mut seen = HashSet::new();
        for h in HARNESSES {
            assert!(seen.insert(h.id), "duplicate id {}", h.id);
            assert!(
                h.id.chars()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-'),
                "bad id {}",
                h.id
            );
            assert!(!h.name.is_empty());
        }
    }

    #[test]
    fn expected_harnesses_are_present() {
        let visible: Vec<_> = HARNESSES
            .iter()
            .filter(|h| !h.hidden)
            .map(|h| h.id)
            .collect();
        assert_eq!(
            visible,
            [
                "demo",
                "demo-alt",
                "claude-acp",
                "codex-acp",
                "gemini",
                "opencode",
                "goose",
                "claude-cli",
                "codex-cli",
                "aider",
                "custom"
            ]
        );
        assert_eq!(HARNESSES[0].id, DEMO, "Demo agent is listed first");
    }

    #[test]
    fn demo_alt_is_the_demo_binary_with_the_alt_persona() {
        assert_eq!(
            find(DEMO).map(|h| h.launch),
            Some(LaunchDef::Demo { args: &[] })
        );
        let alt = find(DEMO_ALT);
        assert_eq!(alt.map(|h| h.kind), Some(HarnessKind::Demo));
        assert_eq!(
            alt.map(|h| h.launch),
            Some(LaunchDef::Demo {
                args: &["--persona", "alt"]
            })
        );
        assert_eq!(alt.and_then(|h| h.launch.program()), None);
    }

    #[test]
    fn agy_is_hidden() {
        let agy = find("agy").map(|h| h.hidden);
        assert_eq!(agy, Some(true));
    }

    #[test]
    fn kinds_match_launch_and_capabilities() {
        for h in HARNESSES {
            let caps = h.capabilities();
            match h.kind {
                HarnessKind::Demo => {
                    assert!(matches!(h.launch, LaunchDef::Demo { .. }));
                    assert!(caps.acp && caps.usage && caps.cost);
                }
                HarnessKind::Acp => {
                    assert!(matches!(
                        h.launch,
                        LaunchDef::Binary { .. } | LaunchDef::NodeAdapter(_) | LaunchDef::Gemini
                    ));
                    assert!(caps.acp && caps.permissions && caps.structured_updates);
                    assert!(!caps.live_terminal);
                    // Telemetry is never assumed for real harnesses.
                    assert!(
                        !caps.usage && !caps.cost && !caps.context_window,
                        "{}",
                        h.id
                    );
                }
                HarnessKind::Pty => {
                    assert!(matches!(
                        h.launch,
                        LaunchDef::Binary { .. } | LaunchDef::Custom
                    ));
                    assert!(caps.live_terminal && !caps.acp && !caps.structured_updates);
                    assert!(!caps.usage && !caps.cost && !caps.context_window);
                }
            }
        }
    }

    #[test]
    fn native_acp_subcommands() {
        for id in ["opencode", "goose", "agy"] {
            let def = find(id).map(|h| h.launch);
            assert!(
                matches!(def, Some(LaunchDef::Binary { args: ["acp"], .. })),
                "{id}"
            );
        }
        for id in ["claude-cli", "codex-cli", "aider"] {
            let def = find(id).map(|h| h.launch);
            assert!(
                matches!(def, Some(LaunchDef::Binary { args: [], .. })),
                "{id}"
            );
        }
    }

    fn is_exact_semver(v: &str) -> bool {
        let parts: Vec<_> = v.split('.').collect();
        parts.len() == 3
            && parts
                .iter()
                .all(|p| !p.is_empty() && p.chars().all(|c| c.is_ascii_digit()))
    }

    #[test]
    fn npm_pins_are_exact() {
        for h in HARNESSES {
            if let LaunchDef::NodeAdapter(pin) = h.launch {
                assert!(is_exact_semver(pin.version), "{}: {}", h.id, pin.version);
                assert!(pin.package.starts_with("@agentclientprotocol/"));
                let hint = h.install_hint.unwrap_or_default();
                assert!(hint.contains(&pin.spec()), "hint for {} uses the pin", h.id);
            }
        }
    }

    #[test]
    fn npx_command_uses_exact_pins() {
        assert_eq!(
            CLAUDE_AGENT_ACP.npx_args(),
            ["-y", "@agentclientprotocol/claude-agent-acp@0.115.1"]
        );
        assert_eq!(
            CODEX_ACP.npx_args(),
            ["-y", "@agentclientprotocol/codex-acp@2.13.0"]
        );
        assert_eq!(
            CODEX_ACP.install_command(),
            "npm install -g @agentclientprotocol/codex-acp@2.13.0"
        );
    }

    #[test]
    fn node_requirement() {
        let node = |major| NodeInfo {
            program: PathBuf::from("/x/node"),
            version: String::new(),
            major,
            npx: None,
        };
        assert!(CLAUDE_AGENT_ACP.node_ok(&node(Some(22))));
        assert!(CLAUDE_AGENT_ACP.node_ok(&node(Some(24))));
        assert!(!CLAUDE_AGENT_ACP.node_ok(&node(Some(20))));
        assert!(!CLAUDE_AGENT_ACP.node_ok(&node(None)));
        assert!(CODEX_ACP.node_ok(&node(None)));
    }

    const GEMINI_HELP_CURRENT: &str = include_str!("../tests/fixtures/gemini-help-0.72.1.txt");
    const GEMINI_HELP_LEGACY: &str = include_str!("../tests/fixtures/gemini-help-legacy.txt");

    #[test]
    fn gemini_flag_from_help() {
        assert_eq!(gemini_acp_flag(GEMINI_HELP_CURRENT), "--acp");
        assert_eq!(gemini_acp_flag(GEMINI_HELP_LEGACY), "--experimental-acp");
        assert_eq!(gemini_acp_flag(""), "--acp");
        assert_eq!(
            gemini_acp_flag("  --experimental-acp=true"),
            "--experimental-acp"
        );
        // `--acp` mentioned only inside the deprecation text still counts as
        // listed: the current build accepts it.
        assert_eq!(
            gemini_acp_flag("--experimental-acp  deprecated, use --acp instead"),
            "--acp"
        );
    }
}
