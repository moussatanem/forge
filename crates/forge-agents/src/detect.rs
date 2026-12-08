//! Harness detection: which harnesses are installed, their versions, and
//! whether Node.js is there for pinned `npx` launches.
//!
//! Lookups use `which::which_in` against an explicit PATH value (the daemon's
//! own PATH for now, a login-shell PATH later); relative PATH entries are
//! ignored. The only processes run are `<harness> --version`,
//! `gemini --help` and `node --version`; each gets a timeout, runs in its own
//! process group and is killed with its whole group when it overruns.
//!
//! Two kinds of pass:
//! - [`detect_all`] (for `agent.harnesses`): every visible harness and Node,
//!   probes run concurrently; results are cached by [`Detector`].
//! - [`detect_for_launch`] (for `agent.create`): only the requested harness,
//!   and only what launching it needs: a PATH lookup, `gemini --help` for the
//!   Gemini ACP flag, and `node --version` only when a Node adapter is not on
//!   PATH and `npx` is the fallback. The Demo agent and custom commands run
//!   nothing at all.

use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::{Duration, Instant};

use forge_protocol::agent::HarnessInfo;
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::process::Command;
use tokio::sync::Mutex;
use tokio::task::JoinSet;

use crate::procgroup::{self, Group, GroupSignal};
use crate::registry::{self, HARNESSES, HarnessDef, LaunchDef};

/// Default time a probe may take.
pub const PROBE_TIMEOUT: Duration = Duration::from_secs(3);
/// Default cache lifetime.
pub const CACHE_TTL: Duration = Duration::from_secs(60);
/// Most bytes kept from a probe's stdout or stderr.
const PROBE_OUTPUT_MAX: u64 = 64 * 1024;
/// Longest version string reported.
const VERSION_MAX: usize = 80;

/// What and how to detect.
#[derive(Debug, Clone)]
pub struct DetectConfig {
    /// PATH value used for lookups and passed to probes and launches.
    pub path: OsString,
    /// Demo agent executable (`forge-fake-agent`), located by the caller.
    pub demo_program: Option<PathBuf>,
    /// Demo agent version shown in the list.
    pub demo_version: String,
    /// Time limit per probe.
    pub probe_timeout: Duration,
    /// Cache lifetime.
    pub ttl: Duration,
    /// Working directory for pinned `npx` launches: a directory Forge owns,
    /// never the agent's worktree, so a repo-local `node_modules/.bin`,
    /// `package.json` or `.npmrc` cannot change what `npx` runs (D-015).
    /// `None` falls back to the user's home directory.
    pub npx_cwd: Option<PathBuf>,
}

impl DetectConfig {
    /// Defaults (3 s probes, 60 s cache) for `path`.
    pub fn new(path: impl Into<OsString>) -> Self {
        Self {
            path: path.into(),
            demo_program: None,
            demo_version: env!("CARGO_PKG_VERSION").to_owned(),
            probe_timeout: PROBE_TIMEOUT,
            ttl: CACHE_TTL,
            npx_cwd: None,
        }
    }

    /// Defaults with the current process's PATH.
    pub fn from_process_env() -> Self {
        Self::new(std::env::var_os("PATH").unwrap_or_default())
    }

    /// Sets the Demo agent executable.
    #[must_use]
    pub fn with_demo_program(mut self, program: Option<PathBuf>) -> Self {
        self.demo_program = program;
        self
    }

    /// Sets the probe timeout.
    #[must_use]
    pub fn with_probe_timeout(mut self, timeout: Duration) -> Self {
        self.probe_timeout = timeout;
        self
    }

    /// Sets the cache lifetime.
    #[must_use]
    pub fn with_ttl(mut self, ttl: Duration) -> Self {
        self.ttl = ttl;
        self
    }

    /// Sets the working directory for `npx` launches (see
    /// [`DetectConfig::npx_cwd`]); created on first use.
    #[must_use]
    pub fn with_npx_cwd(mut self, dir: Option<PathBuf>) -> Self {
        self.npx_cwd = dir;
        self
    }
}

/// Node.js as seen on the detection PATH.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NodeInfo {
    /// `node` executable.
    pub program: PathBuf,
    /// `node --version` output, e.g. `v22.21.1` (empty if the probe failed).
    pub version: String,
    /// Major version, when parsed.
    pub major: Option<u32>,
    /// `npx` executable, if present.
    pub npx: Option<PathBuf>,
}

/// Detection result for one harness.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Detection {
    /// Harness id.
    pub id: &'static str,
    /// Executable found on PATH (or the Demo agent path).
    pub program: Option<PathBuf>,
    /// Version reported by `--version`.
    pub version: Option<String>,
    /// Gemini CLI: ACP flag chosen from `--help`.
    pub acp_flag: Option<&'static str>,
    /// Why it cannot be launched, when it cannot.
    pub missing_reason: Option<String>,
    /// Wire description.
    pub info: HarnessInfo,
}

/// One detection pass over every visible harness.
#[derive(Debug, Clone)]
pub struct Snapshot {
    /// When it was taken.
    pub taken_at: Instant,
    /// PATH it was taken with.
    pub path: OsString,
    /// Node.js, when found.
    pub node: Option<NodeInfo>,
    /// Per-harness results, in table order. A [`detect_for_launch`] pass
    /// holds only the requested harness.
    pub entries: Vec<Detection>,
    /// Working directory for `npx` launches ([`DetectConfig::npx_cwd`]).
    pub npx_cwd: Option<PathBuf>,
}

impl Snapshot {
    /// The result for `id`.
    pub fn get(&self, id: &str) -> Option<&Detection> {
        self.entries.iter().find(|d| d.id == id)
    }

    /// Wire descriptions, in table order.
    pub fn infos(&self) -> Vec<HarnessInfo> {
        self.entries.iter().map(|d| d.info.clone()).collect()
    }

    /// Environment for launched harnesses: the detection PATH, so what was
    /// detected is what runs (and `#!/usr/bin/env node` scripts find node).
    pub fn child_env(&self) -> Vec<(OsString, OsString)> {
        if self.path.is_empty() {
            Vec::new()
        } else {
            vec![(OsString::from("PATH"), self.path.clone())]
        }
    }

    /// Resolves `program`: an absolute path is taken as it is (if
    /// executable), a bare name is looked up on PATH. Relative paths with a
    /// separator (`./foo`, `bin/foo`) are refused: they would resolve against
    /// the daemon's working directory, not the agent's.
    pub fn which(&self, program: &Path) -> Option<PathBuf> {
        which_in(program.as_os_str(), &self.path)
    }
}

/// Detection with a result cache. Concurrent callers share one pass.
#[derive(Debug)]
pub struct Detector {
    config: DetectConfig,
    cache: Mutex<Option<Arc<Snapshot>>>,
}

impl Detector {
    /// A detector with an empty cache.
    pub fn new(config: DetectConfig) -> Self {
        Self {
            config,
            cache: Mutex::new(None),
        }
    }

    /// The configuration.
    pub fn config(&self) -> &DetectConfig {
        &self.config
    }

    /// The cached full snapshot if there is one younger than the TTL. Never
    /// probes.
    pub async fn cached(&self) -> Option<Arc<Snapshot>> {
        let cache = self.cache.lock().await;
        cache
            .as_ref()
            .filter(|s| s.taken_at.elapsed() < self.config.ttl)
            .cloned()
    }

    /// Detects only `def`, for launching it (see [`detect_for_launch`]).
    /// Not cached.
    pub async fn detect_for_launch(&self, def: &'static HarnessDef) -> Snapshot {
        detect_for_launch(&self.config, def).await
    }

    /// The cached snapshot, or a new one when the cache is empty, older than
    /// the TTL, or `refresh` is set.
    pub async fn snapshot(&self, refresh: bool) -> Arc<Snapshot> {
        let mut cache = self.cache.lock().await;
        if !refresh
            && let Some(s) = cache.as_ref()
            && s.taken_at.elapsed() < self.config.ttl
        {
            return s.clone();
        }
        let snap = Arc::new(detect_all(&self.config).await);
        *cache = Some(snap.clone());
        snap
    }
}

fn which_in(program: &OsStr, path: &OsStr) -> Option<PathBuf> {
    let p = Path::new(program);
    if program.is_empty() {
        return None;
    }
    let bare = p.components().count() == 1 && p.parent() == Some(Path::new(""));
    if !p.is_absolute() && !bare {
        return None;
    }
    // Relative PATH entries (`.`, `bin`) would resolve against the daemon's
    // cwd; drop them. The cwd given to `which` is then never used.
    let abs_path =
        std::env::join_paths(std::env::split_paths(path).filter(|d| d.is_absolute())).ok()?;
    which::which_in(program, Some(abs_path), Path::new("/")).ok()
}

/// Runs one detection pass.
pub async fn detect_all(config: &DetectConfig) -> Snapshot {
    let path = config.path.clone();
    let timeout = config.probe_timeout;

    let mut tasks = JoinSet::new();
    let node_path = path.clone();
    let node_task = tokio::spawn(detect_node(node_path, timeout));
    for (idx, def) in HARNESSES.iter().enumerate().filter(|(_, d)| !d.hidden) {
        let path = path.clone();
        let demo = config.demo_program.clone();
        let demo_version = config.demo_version.clone();
        tasks.spawn(async move {
            (
                idx,
                detect_one(def, &path, demo, demo_version, timeout, true).await,
            )
        });
    }
    let mut results: Vec<(usize, Partial)> = Vec::new();
    while let Some(r) = tasks.join_next().await {
        match r {
            Ok(v) => results.push(v),
            Err(e) => tracing::warn!(error = %e, "harness detection task failed"),
        }
    }
    results.sort_by_key(|(i, _)| *i);
    let node = node_task.await.ok().flatten();

    let entries = results
        .into_iter()
        .map(|(idx, p)| finish(&HARNESSES[idx], p, node.as_ref()))
        .collect();
    Snapshot {
        taken_at: Instant::now(),
        path,
        node,
        entries,
        npx_cwd: config.npx_cwd.clone(),
    }
}

/// Detects only `def`, with the fewest processes that launching it needs:
/// none for the Demo agent, custom commands and plain binaries (a PATH
/// lookup), `gemini --help` for Gemini CLI, and `node --version` only for a
/// Node adapter missing from PATH. No `--version` probes: the version is not
/// needed to launch.
pub async fn detect_for_launch(config: &DetectConfig, def: &'static HarnessDef) -> Snapshot {
    let path = config.path.clone();
    let partial = detect_one(
        def,
        &path,
        config.demo_program.clone(),
        config.demo_version.clone(),
        config.probe_timeout,
        false,
    )
    .await;
    let node = match def.launch {
        LaunchDef::NodeAdapter(_) if partial.program.is_none() => {
            detect_node(path.clone(), config.probe_timeout).await
        }
        _ => None,
    };
    let entry = finish(def, partial, node.as_ref());
    Snapshot {
        taken_at: Instant::now(),
        path,
        node,
        entries: vec![entry],
        npx_cwd: config.npx_cwd.clone(),
    }
}

/// Probe results before Node is known.
#[derive(Debug, Default)]
struct Partial {
    program: Option<PathBuf>,
    version: Option<String>,
    acp_flag: Option<&'static str>,
}

async fn detect_one(
    def: &'static HarnessDef,
    path: &OsStr,
    demo: Option<PathBuf>,
    demo_version: String,
    timeout: Duration,
    with_version: bool,
) -> Partial {
    match def.launch {
        LaunchDef::Demo { .. } => {
            let program = demo.filter(|p| p.is_file());
            Partial {
                version: program.as_ref().map(|_| demo_version),
                program,
                acp_flag: None,
            }
        }
        LaunchDef::Custom => Partial::default(),
        LaunchDef::Binary { .. } | LaunchDef::NodeAdapter(_) | LaunchDef::Gemini => {
            let Some(name) = def.launch.program() else {
                return Partial::default();
            };
            let Some(program) = which_in(OsStr::new(name), path) else {
                return Partial::default();
            };
            if def.launch == LaunchDef::Gemini {
                let version = async {
                    if with_version {
                        version_of(probe(&program, &["--version"], path, timeout).await)
                    } else {
                        None
                    }
                };
                let (version, help) =
                    tokio::join!(version, probe(&program, &["--help"], path, timeout));
                let flag = help.ok().map(|h| registry::gemini_acp_flag(&h.combined()));
                Partial {
                    version,
                    program: Some(program),
                    acp_flag: Some(flag.unwrap_or(registry::GEMINI_ACP_FLAG)),
                }
            } else if !with_version {
                Partial {
                    version: None,
                    program: Some(program),
                    acp_flag: None,
                }
            } else {
                let version = probe(&program, &["--version"], path, timeout).await;
                if let Err(e) = &version {
                    tracing::debug!(harness = def.id, error = %e, "version probe failed");
                }
                Partial {
                    version: version_of(version),
                    program: Some(program),
                    acp_flag: None,
                }
            }
        }
    }
}

async fn detect_node(path: OsString, timeout: Duration) -> Option<NodeInfo> {
    let program = which_in(OsStr::new("node"), &path)?;
    let npx = which_in(OsStr::new("npx"), &path);
    let version = probe(&program, &["--version"], &path, timeout)
        .await
        .ok()
        .map(|o| o.stdout.trim().to_owned())
        .unwrap_or_default();
    let major = parse_node_major(&version);
    Some(NodeInfo {
        program,
        version,
        major,
        npx,
    })
}

/// `v22.21.1` -> 22.
pub fn parse_node_major(version: &str) -> Option<u32> {
    let v = version.trim();
    let v = v.strip_prefix('v').unwrap_or(v);
    v.split('.').next()?.parse().ok()
}

fn finish(def: &'static HarnessDef, p: Partial, node: Option<&NodeInfo>) -> Detection {
    let hint = def.install_hint.map(str::to_owned);
    let mut via_npx = None;
    let mut version = p.version;
    let missing_reason = match (&def.launch, &p.program) {
        (LaunchDef::Custom, _) | (_, Some(_)) => None,
        (LaunchDef::Demo { .. }, None) => {
            Some("Demo agent binary (forge-fake-agent) not found".to_owned())
        }
        (LaunchDef::NodeAdapter(pin), None) => match node {
            Some(n) if pin.node_ok(n) && n.npx.is_some() => {
                via_npx = Some(true);
                version = Some(pin.version.to_owned());
                None
            }
            Some(n) if pin.node_ok(n) => Some(format!(
                "{} not found on PATH, and npx was not found next to Node.js",
                pin.bin
            )),
            Some(n) => Some(format!(
                "{} not found on PATH, and Node.js {} is too old for npx (needs {}+)",
                pin.bin,
                if n.version.is_empty() {
                    "(unknown)"
                } else {
                    &n.version
                },
                pin.min_node_major.unwrap_or_default()
            )),
            None => Some(format!(
                "{} not found on PATH, and Node.js (for npx) was not found",
                pin.bin
            )),
        },
        (launch, None) => Some(format!(
            "{} not found on PATH",
            launch.program().unwrap_or(def.id)
        )),
    };
    let available = missing_reason.is_none();
    let info = HarnessInfo {
        id: def.id.to_owned(),
        name: def.name.to_owned(),
        kind: def.kind,
        available,
        version: version.clone(),
        missing_reason: missing_reason.clone(),
        install_hint: if available && via_npx.is_none() {
            None
        } else {
            hint
        },
        via_npx,
        alternative: def.alternative.map(str::to_owned),
    };
    Detection {
        id: def.id,
        program: p.program,
        version,
        acp_flag: p.acp_flag,
        missing_reason,
        info,
    }
}

/// The version from a successful `--version` probe.
fn version_of(probe: Result<ProbeOutput, ProbeError>) -> Option<String> {
    probe
        .ok()
        .filter(|o| o.success)
        .and_then(|o| parse_version(&o.combined()))
}

/// Extracts a version from `--version` output: the first token on the first
/// non-empty line that looks like a version (`2.1.3`, `v0.72.1`), else that
/// line, shortened.
pub fn parse_version(output: &str) -> Option<String> {
    let line = output.lines().map(str::trim).find(|l| !l.is_empty())?;
    for tok in line.split_whitespace() {
        let tok = tok.trim_matches(|c: char| matches!(c, '(' | ')' | ',' | ';' | '"' | '\''));
        let bare = tok.strip_prefix('v').unwrap_or(tok);
        if bare.starts_with(|c: char| c.is_ascii_digit()) && bare.contains('.') {
            return Some(bare.chars().take(VERSION_MAX).collect());
        }
    }
    Some(line.chars().take(VERSION_MAX).collect())
}

/// Output of a finished probe.
#[derive(Debug, Clone, Default)]
pub struct ProbeOutput {
    /// Exit was successful.
    pub success: bool,
    /// Stdout (lossy UTF-8, capped).
    pub stdout: String,
    /// Stderr (lossy UTF-8, capped).
    pub stderr: String,
}

impl ProbeOutput {
    /// Stdout, or stderr when stdout is blank (some CLIs print there).
    pub fn combined(&self) -> String {
        if self.stdout.trim().is_empty() {
            self.stderr.clone()
        } else {
            self.stdout.clone()
        }
    }
}

/// Why a probe gave no output.
#[derive(Debug, thiserror::Error)]
pub enum ProbeError {
    /// Could not start it.
    #[error("cannot run: {0}")]
    Spawn(#[source] std::io::Error),
    /// It exceeded the timeout and was killed.
    #[error("timed out after {0:?}")]
    Timeout(Duration),
    /// Waiting for it failed.
    #[error("wait failed: {0}")]
    Wait(#[source] std::io::Error),
}

/// Runs `program args` with stdin closed, its own process group, `PATH` set
/// to `path`, and a time limit. On timeout the whole group is killed.
pub async fn probe(
    program: &Path,
    args: &[&str],
    path: &OsStr,
    timeout: Duration,
) -> Result<ProbeOutput, ProbeError> {
    let mut cmd = Command::new(program);
    cmd.args(args)
        .env("PATH", path)
        .env("NO_COLOR", "1")
        .env("TERM", "dumb")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    procgroup::configure(&mut cmd);
    let mut child = spawn_retrying(&mut cmd).await?;
    let group = Group::of(&child);
    let stdout = child.stdout.take();
    let stderr = child.stderr.take();

    let run = async {
        let (out, err, status) = tokio::join!(read_capped(stdout), read_capped(stderr), async {
            child.wait().await
        });
        (out, err, status)
    };
    let result = tokio::time::timeout(timeout, run).await;
    // Sweep anything the probe left behind (daemons, hung grandchildren).
    if group.alive() {
        group.signal(GroupSignal::Kill);
    }
    match result {
        Ok((stdout, stderr, status)) => {
            let status = status.map_err(ProbeError::Wait)?;
            Ok(ProbeOutput {
                success: status.success(),
                stdout,
                stderr,
            })
        }
        Err(_) => {
            let _ = child.start_kill();
            // Reap; bounded so a stuck kill never wedges detection.
            let _ = tokio::time::timeout(Duration::from_secs(1), child.wait()).await;
            Err(ProbeError::Timeout(timeout))
        }
    }
}

/// Spawns, retrying briefly on ETXTBSY (a script just written by another
/// thread can still be open for writing in a forked child).
async fn spawn_retrying(cmd: &mut Command) -> Result<tokio::process::Child, ProbeError> {
    let mut tries = 0;
    loop {
        match cmd.spawn() {
            Ok(c) => return Ok(c),
            Err(e) if e.kind() == std::io::ErrorKind::ExecutableFileBusy && tries < 5 => {
                tries += 1;
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            Err(e) => return Err(ProbeError::Spawn(e)),
        }
    }
}

async fn read_capped<R: AsyncRead + Unpin>(r: Option<R>) -> String {
    let Some(r) = r else {
        return String::new();
    };
    let mut buf = Vec::new();
    let mut r = r.take(PROBE_OUTPUT_MAX);
    let _ = r.read_to_end(&mut buf).await;
    String::from_utf8_lossy(&buf).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions_are_extracted() {
        assert_eq!(
            parse_version("2.1.337 (Claude Code)\n").as_deref(),
            Some("2.1.337")
        );
        assert_eq!(
            parse_version("codex-cli 0.174.0").as_deref(),
            Some("0.174.0")
        );
        assert_eq!(parse_version("\n  v0.72.1\n").as_deref(), Some("0.72.1"));
        assert_eq!(parse_version("aider 0.86.0").as_deref(), Some("0.86.0"));
        assert_eq!(parse_version("goose (1.20.0)").as_deref(), Some("1.20.0"));
        assert_eq!(parse_version("dev build").as_deref(), Some("dev build"));
        assert_eq!(parse_version("  \n "), None);
        let long = "x".repeat(500);
        assert_eq!(parse_version(&long).map(|v| v.len()), Some(VERSION_MAX));
    }

    #[test]
    fn node_major() {
        assert_eq!(parse_node_major("v22.21.1"), Some(22));
        assert_eq!(parse_node_major("18.0.0\n"), Some(18));
        assert_eq!(parse_node_major(""), None);
        assert_eq!(parse_node_major("garbage"), None);
    }
}
