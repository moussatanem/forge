//! Append-only JSONL run logs (D-050, D-057).
//!
//! One file per run at `<root>/runs/<run>.jsonl`, one [`Record`] per line:
//! `run` (header, first line), `step`, `snap` (a snapshot taken for some
//! steps), `gc` (snapshots pruned) and `end` (final run info). Every record
//! is written with a single `write` on an append-mode file (no user-space
//! buffer, so it reaches the OS at once); the file is fsynced when the run is
//! created and when it ends. A torn last line (crash mid-write) is ignored
//! on load and cut off before anything is appended again.
//!
//! [`RunLog`] keeps every run's [`RunInfo`] in an index, active runs fully in
//! memory, and the last [`Limits::ended_run_cache`] ended runs that were
//! read in an LRU. Once a run's log reaches [`Limits::max_run_log_bytes`],
//! further steps are written summary-only (text cut to
//! [`Limits::list_text_bytes`], `truncated` set).
//!
//! `RunLog` is synchronous (small appends on local files). The async
//! recorder facade owns it behind a lock and calls it from a blocking
//! context (`spawn_blocking` or a dedicated task).
//!
//! Files are created 0600 and directories 0700 on Unix (Linux and macOS).

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use forge_protocol::agent::AgentId;
use forge_protocol::recorder::{
    Attribution, RunId, RunInfo, RunStatus, SnapshotInfo, SnapshotState, StepDetail, StepInfo,
    StepKind,
};
use serde::{Deserialize, Serialize};

use crate::error::{RecorderError, Result};
use crate::limits::Limits;
use crate::text::cap_step_text;

/// Version written in each `run` record.
pub const LOG_FORMAT_VERSION: u32 = 1;
/// Directory (under the recorder root) holding the run logs.
pub const RUNS_DIR: &str = "runs";
/// How much of a log's end is read to find its `end` record at startup.
const TAIL_BYTES: u64 = 64 * 1024;

/// One line of a run log.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "t", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum Record {
    /// Header: the run as it started.
    Run {
        /// [`LOG_FORMAT_VERSION`].
        v: u32,
        /// The run.
        run: RunInfo,
    },
    /// A completed step (a step with a seq already logged replaces it).
    Step {
        /// The step.
        step: StepInfo,
    },
    /// A snapshot attributed to `seqs` (`exact` for one, `merged` for
    /// several).
    Snap {
        /// Steps covered.
        seqs: Vec<u32>,
        /// The snapshot.
        snapshot: SnapshotInfo,
        /// Paths it changed (relative), filled into covered steps that have
        /// none (single-step snapshots and `fileChange` steps).
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        paths: Vec<String>,
    },
    /// Snapshots pruned by GC (all taken ones when `seqs` is empty).
    Gc {
        /// Steps whose snapshot was pruned.
        #[serde(default)]
        seqs: Vec<u32>,
    },
    /// The run ended.
    End {
        /// End time.
        at: f64,
        /// Final run info.
        run: RunInfo,
    },
}

/// A run held in memory.
#[derive(Debug)]
struct LoadedRun {
    info: RunInfo,
    steps: Vec<StepInfo>,
    bytes: u64,
    file: Option<File>,
}

impl LoadedRun {
    fn new(info: RunInfo) -> Self {
        LoadedRun {
            info,
            steps: Vec::new(),
            bytes: 0,
            file: None,
        }
    }

    fn find(&self, seq: u32) -> std::result::Result<usize, usize> {
        self.steps.binary_search_by_key(&seq, |s| s.seq)
    }

    fn apply(&mut self, rec: Record) {
        match rec {
            Record::Run { run, .. } => self.info = run,
            Record::Step { step } => {
                if let StepDetail::Rewind { to_seq, .. } = step.detail {
                    self.info.head_seq = Some(to_seq);
                }
                match self.find(step.seq) {
                    Ok(i) => self.steps[i] = step,
                    Err(i) => self.steps.insert(i, step),
                }
                self.info.step_count = u32::try_from(self.steps.len()).unwrap_or(u32::MAX);
            }
            Record::Snap {
                seqs,
                snapshot,
                paths,
            } => {
                let taken = snapshot.state == SnapshotState::Taken;
                let attribution = taken.then_some(if seqs.len() > 1 {
                    Attribution::Merged
                } else {
                    Attribution::Exact
                });
                let covered = (seqs.len() > 1).then(|| seqs.clone());
                for &seq in &seqs {
                    let Ok(i) = self.find(seq) else { continue };
                    let s = &mut self.steps[i];
                    s.snapshot = Some(snapshot.clone());
                    s.attribution = attribution;
                    s.covered_seqs = covered.clone();
                    if s.paths.is_empty() && (seqs.len() == 1 || s.kind == StepKind::FileChange) {
                        s.paths = paths.clone();
                    }
                }
                if matches!(
                    snapshot.state,
                    SnapshotState::Taken | SnapshotState::Unchanged
                ) && let Some(&max) = seqs.iter().max()
                {
                    self.info.head_seq = Some(max);
                }
            }
            Record::Gc { seqs } => {
                for s in &mut self.steps {
                    if !seqs.is_empty() && !seqs.contains(&s.seq) {
                        continue;
                    }
                    if let Some(snap) = &mut s.snapshot
                        && snap.state == SnapshotState::Taken
                    {
                        snap.state = SnapshotState::Gced;
                        snap.commit = None;
                    }
                }
            }
            Record::End { run, .. } => {
                self.info = run;
                self.info.step_count = u32::try_from(self.steps.len()).unwrap_or(u32::MAX);
            }
        }
    }
}

/// Whether `id` is safe as a file name stem.
pub fn valid_run_id(id: &RunId) -> bool {
    let s = id.0.as_str();
    !s.is_empty()
        && s.len() <= 64
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

#[cfg(unix)]
fn create_private_dir(path: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(path)?;
    fs::set_permissions(path, fs::Permissions::from_mode(0o700))
}

#[cfg(not(unix))]
fn create_private_dir(path: &Path) -> std::io::Result<()> {
    fs::create_dir_all(path)
}

fn open_options() -> OpenOptions {
    let mut o = OpenOptions::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        o.mode(0o600);
    }
    o
}

fn encode(rec: &Record) -> Result<Vec<u8>> {
    let mut line = serde_json::to_vec(rec)?;
    line.push(b'\n');
    Ok(line)
}

/// Reads a whole log. Returns the run and the length of its well-formed
/// prefix (a torn last line is not part of it).
fn load_file(path: &Path) -> Result<(LoadedRun, u64)> {
    let bytes = fs::read(path)?;
    let corrupt = |msg: &str| RecorderError::Corrupt {
        path: path.display().to_string(),
        msg: msg.to_owned(),
    };
    let mut run: Option<LoadedRun> = None;
    let mut valid = 0usize;
    let mut start = 0usize;
    let mut line_no = 0usize;
    while let Some(off) = bytes[start..].iter().position(|&b| b == b'\n') {
        let end = start + off;
        let line = &bytes[start..end];
        line_no += 1;
        start = end + 1;
        valid = start;
        if line.iter().all(u8::is_ascii_whitespace) {
            continue;
        }
        let rec: Record = match serde_json::from_slice(line) {
            Ok(r) => r,
            Err(e) => {
                tracing::warn!(path = %path.display(), line = line_no, error = %e, "skipping unreadable run log line");
                continue;
            }
        };
        match (&mut run, rec) {
            (None, Record::Run { run: info, .. }) => run = Some(LoadedRun::new(info)),
            (None, _) => return Err(corrupt("first record is not a run header")),
            (Some(r), rec) => r.apply(rec),
        }
    }
    if start < bytes.len() {
        tracing::warn!(path = %path.display(), bytes = bytes.len() - start, "ignoring torn last line of run log");
    }
    let mut run = run.ok_or_else(|| corrupt("no run header"))?;
    run.bytes = valid as u64;
    Ok((run, valid as u64))
}

/// Reads the header and, when the log ends with one, the `end` record.
fn read_head_tail(path: &Path) -> Result<(RunInfo, Option<RunInfo>)> {
    let mut f = File::open(path)?;
    let len = f.metadata()?.len();
    let mut head = Vec::new();
    let mut buf = [0u8; 8192];
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        head.extend_from_slice(&buf[..n]);
        if head.contains(&b'\n') || head.len() > 1 << 20 {
            break;
        }
    }
    let line_end = head
        .iter()
        .position(|&b| b == b'\n')
        .ok_or_else(|| RecorderError::Corrupt {
            path: path.display().to_string(),
            msg: "no complete header line".into(),
        })?;
    let info = match serde_json::from_slice(&head[..line_end])? {
        Record::Run { run, .. } => run,
        _ => {
            return Err(RecorderError::Corrupt {
                path: path.display().to_string(),
                msg: "first record is not a run header".into(),
            });
        }
    };
    let from = len.saturating_sub(TAIL_BYTES);
    f.seek(SeekFrom::Start(from))?;
    let mut tail = Vec::new();
    f.read_to_end(&mut tail)?;
    let end = match tail.strip_suffix(b"\n") {
        Some(body) => {
            let last = body
                .iter()
                .rposition(|&b| b == b'\n')
                .map_or(body, |p| &body[p + 1..]);
            match serde_json::from_slice::<Record>(last) {
                Ok(Record::End { run, .. }) => Some(run),
                _ => None,
            }
        }
        None => None,
    };
    Ok((info, end))
}

/// The run logs under a recorder root. See the module docs.
#[derive(Debug)]
pub struct RunLog {
    dir: PathBuf,
    limits: Limits,
    index: BTreeMap<RunId, RunInfo>,
    active: HashMap<RunId, LoadedRun>,
    ended: VecDeque<(RunId, LoadedRun)>,
}

impl RunLog {
    /// Opens (creating) `<root>/runs`, indexes every log, and ends runs left
    /// active by a previous daemon (their agents are gone): a torn last line
    /// is cut off and an `end` record appended.
    pub fn open(root: &Path, limits: Limits) -> Result<Self> {
        create_private_dir(root)?;
        let dir = root.join(RUNS_DIR);
        create_private_dir(&dir)?;
        let mut log = RunLog {
            dir,
            limits,
            index: BTreeMap::new(),
            active: HashMap::new(),
            ended: VecDeque::new(),
        };
        let mut paths: Vec<PathBuf> = fs::read_dir(&log.dir)?
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| p.extension().is_some_and(|x| x == "jsonl"))
            .collect();
        paths.sort();
        for path in paths {
            let Some(id) = path
                .file_stem()
                .and_then(|s| s.to_str())
                .map(RunId::from)
                .filter(valid_run_id)
            else {
                continue;
            };
            match log.index_file(&path) {
                Ok(info) if info.id == id => {
                    log.index.insert(id, info);
                }
                Ok(info) => {
                    tracing::warn!(path = %path.display(), run = %info.id, "run log name does not match its run id; skipped");
                }
                Err(e) => {
                    tracing::warn!(path = %path.display(), error = %e, "unreadable run log skipped");
                }
            }
        }
        Ok(log)
    }

    fn index_file(&self, path: &Path) -> Result<RunInfo> {
        if let (_, Some(end)) = read_head_tail(path)? {
            return Ok(end);
        }
        let (mut run, valid) = load_file(path)?;
        if run.info.status == RunStatus::Ended {
            return Ok(run.info);
        }
        // Left active by a previous daemon: end it now.
        let at = run
            .steps
            .last()
            .map(|s| s.end_at.unwrap_or(s.at))
            .unwrap_or(run.info.started_at);
        let mut info = run.info.clone();
        info.status = RunStatus::Ended;
        info.ended_at = Some(at);
        let rec = Record::End {
            at,
            run: info.clone(),
        };
        let f = OpenOptions::new().write(true).open(path)?;
        f.set_len(valid)?;
        drop(f);
        let mut f = open_options().append(true).open(path)?;
        f.write_all(&encode(&rec)?)?;
        f.sync_all()?;
        run.apply(rec);
        tracing::info!(run = %info.id, "ended run left active by a previous daemon");
        Ok(run.info)
    }

    /// Limits in use.
    pub fn limits(&self) -> &Limits {
        &self.limits
    }

    /// Path of a run's log.
    pub fn path(&self, run: &RunId) -> PathBuf {
        self.dir.join(format!("{}.jsonl", run.0))
    }

    /// Starts a run: writes its header (fsynced). Its status must be
    /// `active`.
    pub fn create_run(&mut self, info: RunInfo) -> Result<()> {
        if !valid_run_id(&info.id) {
            return Err(RecorderError::RunNotFound(info.id));
        }
        if self.index.contains_key(&info.id) {
            return Err(RecorderError::RunExists(info.id));
        }
        let path = self.path(&info.id);
        let mut file = match open_options().append(true).create_new(true).open(&path) {
            Ok(f) => f,
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                return Err(RecorderError::RunExists(info.id));
            }
            Err(e) => return Err(e.into()),
        };
        let line = encode(&Record::Run {
            v: LOG_FORMAT_VERSION,
            run: info.clone(),
        })?;
        file.write_all(&line)?;
        file.sync_all()?;
        let mut run = LoadedRun::new(info.clone());
        run.bytes = line.len() as u64;
        run.file = Some(file);
        self.index.insert(info.id.clone(), info.clone());
        self.active.insert(info.id, run);
        Ok(())
    }

    fn active_mut(&mut self, run: &RunId) -> Result<&mut LoadedRun> {
        if !self.active.contains_key(run) {
            return Err(if self.index.contains_key(run) {
                RecorderError::RunEnded(run.clone())
            } else {
                RecorderError::RunNotFound(run.clone())
            });
        }
        self.active
            .get_mut(run)
            .ok_or_else(|| RecorderError::RunNotFound(run.clone()))
    }

    fn write_active(&mut self, run: &RunId, rec: Record) -> Result<()> {
        let line = encode(&rec)?;
        let r = self.active_mut(run)?;
        let f = r
            .file
            .as_mut()
            .ok_or_else(|| RecorderError::RunEnded(run.clone()))?;
        f.write_all(&line)?;
        r.bytes += line.len() as u64;
        r.apply(rec);
        let info = r.info.clone();
        self.index.insert(run.clone(), info);
        Ok(())
    }

    /// Appends a completed step to an active run; returns it as stored
    /// (summary-only once the log is over its size cap).
    pub fn append_step(&mut self, run: &RunId, mut step: StepInfo) -> Result<StepInfo> {
        let over = self.active_mut(run)?.bytes >= self.limits.max_run_log_bytes;
        if over {
            cap_step_text(&mut step, self.limits.list_text_bytes);
            step.truncated = Some(true);
        }
        self.write_active(run, Record::Step { step: step.clone() })?;
        Ok(step)
    }

    /// Appends a step to a run, active or ended (e.g. a `rewind` step on a
    /// run whose agent has exited). Its seq must be past the run's last.
    pub fn append_step_any(&mut self, run: &RunId, step: StepInfo) -> Result<StepInfo> {
        if self.active.contains_key(run) {
            return self.append_step(run, step);
        }
        if !self.index.contains_key(run) {
            return Err(RecorderError::RunNotFound(run.clone()));
        }
        let mut step = step;
        cap_step_text(&mut step, self.limits.max_step_text_bytes);
        let rec = Record::Step { step: step.clone() };
        let line = encode(&rec)?;
        // Load first so the cached copy includes everything before it.
        self.loaded(run)?;
        let mut f = open_options().append(true).open(self.path(run))?;
        f.write_all(&line)?;
        f.sync_data()?;
        if let Some((_, r)) = self.ended.iter_mut().find(|(id, _)| id == run) {
            r.bytes += line.len() as u64;
            r.apply(rec);
            let info = r.info.clone();
            self.index.insert(run.clone(), info);
        }
        Ok(step)
    }

    /// Records a snapshot for `seqs` of an active run (the seam for the
    /// shadow-git snapshotter): sets each step's `snapshot`, `attribution`
    /// (`exact` / `merged` for taken snapshots) and `coveredSeqs`, fills
    /// empty `paths` from `paths`, and moves the run's `headSeq`. Returns
    /// the updated steps.
    pub fn record_snapshot(
        &mut self,
        run: &RunId,
        seqs: &[u32],
        snapshot: SnapshotInfo,
        paths: Vec<String>,
    ) -> Result<Vec<StepInfo>> {
        {
            let r = self.active_mut(run)?;
            if let Some(&seq) = seqs.iter().find(|&&s| r.find(s).is_err()) {
                return Err(RecorderError::StepNotFound {
                    run: run.clone(),
                    seq,
                });
            }
        }
        let mut seqs = seqs.to_vec();
        seqs.sort_unstable();
        seqs.dedup();
        self.write_active(
            run,
            Record::Snap {
                seqs: seqs.clone(),
                snapshot,
                paths,
            },
        )?;
        let r = self.active_mut(run)?;
        Ok(seqs
            .iter()
            .filter_map(|&s| r.find(s).ok().map(|i| r.steps[i].clone()))
            .collect())
    }

    /// Marks snapshots of a run (active or ended) as pruned by GC (all
    /// taken ones when `seqs` is empty).
    pub fn record_gc(&mut self, run: &RunId, seqs: &[u32]) -> Result<()> {
        let rec = Record::Gc {
            seqs: seqs.to_vec(),
        };
        if self.active.contains_key(run) {
            return self.write_active(run, rec);
        }
        if !self.index.contains_key(run) {
            return Err(RecorderError::RunNotFound(run.clone()));
        }
        let mut f = open_options().append(true).open(self.path(run))?;
        f.write_all(&encode(&rec)?)?;
        f.sync_data()?;
        if let Some((_, r)) = self.ended.iter_mut().find(|(id, _)| id == run) {
            r.apply(rec);
        }
        Ok(())
    }

    /// Ends an active run (fsynced) and moves it to the ended-run cache.
    pub fn end_run(&mut self, run: &RunId, at: f64) -> Result<RunInfo> {
        let mut info = self.active_mut(run)?.info.clone();
        info.status = RunStatus::Ended;
        info.ended_at = Some(at);
        self.write_active(
            run,
            Record::End {
                at,
                run: info.clone(),
            },
        )?;
        if let Some(mut r) = self.active.remove(run) {
            if let Some(f) = r.file.take() {
                f.sync_all()?;
            }
            info = r.info.clone();
            self.cache_ended(run.clone(), r);
        }
        Ok(info)
    }

    fn cache_ended(&mut self, id: RunId, r: LoadedRun) {
        self.ended.retain(|(i, _)| *i != id);
        self.ended.push_back((id, r));
        let cap = self.limits.ended_run_cache.max(1);
        while self.ended.len() > cap {
            self.ended.pop_front();
        }
    }

    fn loaded(&mut self, run: &RunId) -> Result<&LoadedRun> {
        if self.active.contains_key(run) {
            return self
                .active
                .get(run)
                .ok_or_else(|| RecorderError::RunNotFound(run.clone()));
        }
        if let Some(pos) = self.ended.iter().position(|(id, _)| id == run) {
            if let Some(e) = self.ended.remove(pos) {
                self.ended.push_back(e);
            }
        } else {
            if !self.index.contains_key(run) {
                return Err(RecorderError::RunNotFound(run.clone()));
            }
            let (r, _) = load_file(&self.path(run))?;
            self.cache_ended(run.clone(), r);
        }
        self.ended
            .back()
            .map(|(_, r)| r)
            .ok_or_else(|| RecorderError::RunNotFound(run.clone()))
    }

    /// Whether the run is active.
    pub fn is_active(&self, run: &RunId) -> bool {
        self.active.contains_key(run)
    }

    /// Ended runs currently loaded, least recently used first.
    pub fn cached_ended(&self) -> Vec<RunId> {
        self.ended.iter().map(|(id, _)| id.clone()).collect()
    }

    /// A run's info.
    pub fn run(&self, run: &RunId) -> Option<&RunInfo> {
        self.index.get(run)
    }

    /// All runs, oldest first, optionally only one agent's or those recorded
    /// in `dir` (the run's dir or its worktree path).
    pub fn runs(&self, agent: Option<&AgentId>, dir: Option<&str>) -> Vec<RunInfo> {
        let mut v: Vec<RunInfo> = self
            .index
            .values()
            .filter(|r| agent.is_none_or(|a| r.agent_id == *a))
            .filter(|r| {
                dir.is_none_or(|d| r.dir == d || r.worktree.as_ref().is_some_and(|w| w.path == d))
            })
            .cloned()
            .collect();
        v.sort_by(|a, b| a.started_at.total_cmp(&b.started_at).then(a.id.cmp(&b.id)));
        v
    }

    /// Every step of a run (loading an ended run lazily), by seq.
    pub fn steps(&mut self, run: &RunId) -> Result<&[StepInfo]> {
        Ok(&self.loaded(run)?.steps)
    }

    /// One step, in full.
    pub fn step(&mut self, run: &RunId, seq: u32) -> Result<StepInfo> {
        let r = self.loaded(run)?;
        r.find(seq)
            .map(|i| r.steps[i].clone())
            .map_err(|_| RecorderError::StepNotFound {
                run: run.clone(),
                seq,
            })
    }

    /// A page of steps with `seq > since`, optionally of some kinds only,
    /// text cut to [`Limits::list_text_bytes`]. Returns the page and whether
    /// more follow.
    pub fn list_steps(
        &mut self,
        run: &RunId,
        since: Option<u32>,
        limit: usize,
        kinds: Option<&[StepKind]>,
    ) -> Result<(Vec<StepInfo>, bool)> {
        let max = self.limits.list_text_bytes;
        let r = self.loaded(run)?;
        let since = since.unwrap_or(0);
        let mut it = r
            .steps
            .iter()
            .filter(|s| s.seq > since)
            .filter(|s| kinds.is_none_or(|k| k.contains(&s.kind)));
        let mut page = Vec::new();
        for s in it.by_ref().take(limit) {
            let mut s = s.clone();
            cap_step_text(&mut s, max);
            page.push(s);
        }
        let more = it.next().is_some();
        Ok((page, more))
    }

    /// Size of a run's log in bytes.
    pub fn log_bytes(&self, run: &RunId) -> Result<u64> {
        Ok(fs::metadata(self.path(run))?.len())
    }

    /// Deletes an ended run's log (GC). Returns the bytes freed.
    pub fn delete_run(&mut self, run: &RunId) -> Result<u64> {
        if self.active.contains_key(run) {
            return Err(RecorderError::RunActive(run.clone()));
        }
        if self.index.remove(run).is_none() {
            return Err(RecorderError::RunNotFound(run.clone()));
        }
        self.ended.retain(|(id, _)| id != run);
        let path = self.path(run);
        let bytes = fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
        match fs::remove_file(&path) {
            Ok(()) => Ok(bytes),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(0),
            Err(e) => Err(e.into()),
        }
    }
}

#[cfg(test)]
#[path = "log_tests.rs"]
mod tests;
