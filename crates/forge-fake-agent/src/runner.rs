//! Plays a scenario script against a [`Peer`] (the ACP client side).

use std::future::Future;
use std::path::Path;
use std::time::Duration;

use agent_client_protocol::v1::schema::{
    ContentBlock, ContentChunk, Cost, Diff, PermissionOption, PermissionOptionKind, Plan,
    PlanEntry, PlanEntryPriority, RequestPermissionOutcome, RequestPermissionRequest,
    SessionUpdate, StopReason, TextContent, ToolCall, ToolCallContent, ToolCallLocation,
    ToolCallStatus, ToolCallUpdate, ToolCallUpdateFields, UsageUpdate,
};
use tokio_util::sync::CancellationToken;

use crate::guard;
use crate::scenario::Step;

/// Option ids the fake agent offers on every permission request.
pub(crate) const OPT_ALLOW_ONCE: &str = "allow-once";
pub(crate) const OPT_ALLOW_ALWAYS: &str = "allow-always";
pub(crate) const OPT_REJECT_ONCE: &str = "reject-once";

/// The client as seen by the runner.
pub(crate) trait Peer: Send + Sync {
    /// Sends one `session/update`.
    fn update(&self, update: SessionUpdate) -> Result<(), agent_client_protocol::Error>;
    /// Sends `session/request_permission` and waits for the outcome.
    fn ask(
        &self,
        req: RequestPermissionRequest,
    ) -> impl Future<Output = Result<RequestPermissionOutcome, agent_client_protocol::Error>> + Send;
}

/// Per-turn settings.
#[derive(Debug, Clone)]
pub(crate) struct TurnEnv {
    /// ACP session id.
    pub(crate) session_id: String,
    /// Canonical session cwd.
    pub(crate) root: std::path::PathBuf,
    /// Delay multiplier; 0 means instant.
    pub(crate) speed: f64,
}

/// How a turn ended.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum TurnEnd {
    /// Respond to `session/prompt` with this stop reason.
    Stop(StopReason),
    /// Exit the process with this code after printing the message.
    Crash { code: i32, message: &'static str },
}

fn text(s: impl Into<String>) -> ContentBlock {
    ContentBlock::Text(TextContent::new(s.into()))
}

async fn pause(ms: u64, speed: f64, cancel: &CancellationToken) -> bool {
    if speed <= 0.0 || ms == 0 {
        return !cancel.is_cancelled();
    }
    let d = Duration::from_secs_f64(ms as f64 * speed / 1000.0);
    tokio::select! {
        () = tokio::time::sleep(d) => true,
        () = cancel.cancelled() => false,
    }
}

/// Plays `steps`. Returns how the turn ended.
pub(crate) async fn run_turn<P: Peer>(
    peer: &P,
    env: &TurnEnv,
    steps: Vec<Step>,
    cancel: &CancellationToken,
) -> Result<TurnEnd, agent_client_protocol::Error> {
    // Explicit stack instead of recursion: `Ask` pushes its chosen branch.
    let mut queue: std::collections::VecDeque<Step> = steps.into();
    while let Some(step) = queue.pop_front() {
        if cancel.is_cancelled() {
            return Ok(TurnEnd::Stop(StopReason::Cancelled));
        }
        match step {
            Step::Pause(ms) => {
                if !pause(ms, env.speed, cancel).await {
                    return Ok(TurnEnd::Stop(StopReason::Cancelled));
                }
            }
            Step::Floor(ms) => {
                tokio::select! {
                    () = tokio::time::sleep(Duration::from_millis(ms)) => {}
                    () = cancel.cancelled() => return Ok(TurnEnd::Stop(StopReason::Cancelled)),
                }
            }
            Step::Plan(items) => {
                let entries = items
                    .into_iter()
                    .map(|i| PlanEntry::new(i.content, PlanEntryPriority::Medium, i.status))
                    .collect();
                peer.update(SessionUpdate::Plan(Plan::new(entries)))?;
            }
            Step::Chunk(s) => {
                peer.update(SessionUpdate::AgentMessageChunk(ContentChunk::new(text(s))))?;
            }
            Step::Thought(s) => {
                peer.update(SessionUpdate::AgentThoughtChunk(ContentChunk::new(text(s))))?;
            }
            Step::ToolStart {
                id,
                title,
                kind,
                locations,
            } => {
                let locs = locations
                    .iter()
                    .map(|rel| ToolCallLocation::new(env.root.join(rel)))
                    .collect();
                peer.update(SessionUpdate::ToolCall(
                    ToolCall::new(id, title)
                        .kind(kind)
                        .status(ToolCallStatus::InProgress)
                        .locations(locs),
                ))?;
            }
            Step::ToolDone {
                id,
                status,
                text: t,
            } => {
                let mut fields = ToolCallUpdateFields::new().status(status);
                if let Some(t) = t {
                    fields = fields.content(vec![ToolCallContent::from(text(t))]);
                }
                peer.update(SessionUpdate::ToolCallUpdate(ToolCallUpdate::new(
                    id, fields,
                )))?;
            }
            Step::ReadFile { id, rel } => {
                let (status, msg) = read_file(&env.root, rel).await;
                peer.update(SessionUpdate::ToolCallUpdate(ToolCallUpdate::new(
                    id,
                    ToolCallUpdateFields::new()
                        .status(status)
                        .content(vec![ToolCallContent::from(text(msg))]),
                )))?;
            }
            Step::WriteFile { id, rel, content } => {
                let fields = match write_file(&env.root, rel, &content).await {
                    // A new file: the diff has no old text.
                    Ok(path) => ToolCallUpdateFields::new()
                        .status(ToolCallStatus::Completed)
                        .content(vec![ToolCallContent::Diff(Diff::new(path, content))]),
                    Err(msg) => ToolCallUpdateFields::new()
                        .status(ToolCallStatus::Failed)
                        .content(vec![ToolCallContent::from(text(msg))]),
                };
                peer.update(SessionUpdate::ToolCallUpdate(ToolCallUpdate::new(
                    id, fields,
                )))?;
            }
            Step::LongWrite {
                id,
                rel,
                content,
                log_rel,
                log_line,
            } => {
                let fields = match long_write(&env.root, &rel, &content, &log_rel, &log_line).await
                {
                    Ok(diffs) => ToolCallUpdateFields::new()
                        .status(ToolCallStatus::Completed)
                        .content(
                            diffs
                                .into_iter()
                                .map(ToolCallContent::Diff)
                                .collect::<Vec<_>>(),
                        ),
                    Err(msg) => ToolCallUpdateFields::new()
                        .status(ToolCallStatus::Failed)
                        .content(vec![ToolCallContent::from(text(msg))]),
                };
                peer.update(SessionUpdate::ToolCallUpdate(ToolCallUpdate::new(
                    id, fields,
                )))?;
            }
            Step::Ask {
                id,
                title,
                kind,
                command,
                on_allow,
                on_reject,
            } => {
                let raw = serde_json::json!({ "command": command });
                peer.update(SessionUpdate::ToolCall(
                    ToolCall::new(id, title.clone())
                        .kind(kind)
                        .status(ToolCallStatus::Pending)
                        .raw_input(raw.clone()),
                ))?;
                let req = RequestPermissionRequest::new(
                    env.session_id.clone(),
                    ToolCallUpdate::new(
                        id,
                        ToolCallUpdateFields::new()
                            .title(title)
                            .kind(kind)
                            .status(ToolCallStatus::Pending)
                            .raw_input(raw),
                    ),
                    vec![
                        PermissionOption::new(
                            OPT_ALLOW_ONCE,
                            "Allow once",
                            PermissionOptionKind::AllowOnce,
                        ),
                        PermissionOption::new(
                            OPT_ALLOW_ALWAYS,
                            "Always allow",
                            PermissionOptionKind::AllowAlways,
                        ),
                        PermissionOption::new(
                            OPT_REJECT_ONCE,
                            "Reject",
                            PermissionOptionKind::RejectOnce,
                        ),
                    ],
                );
                let outcome = tokio::select! {
                    r = peer.ask(req) => r?,
                    () = cancel.cancelled() => RequestPermissionOutcome::Cancelled,
                };
                let branch = match outcome {
                    RequestPermissionOutcome::Selected(sel) => {
                        let id = sel.option_id.0.as_ref();
                        if id == OPT_ALLOW_ONCE || id == OPT_ALLOW_ALWAYS {
                            on_allow
                        } else {
                            on_reject
                        }
                    }
                    // Cancelled, or an outcome this schema version does not know.
                    _ => return Ok(TurnEnd::Stop(StopReason::Cancelled)),
                };
                for s in branch.into_iter().rev() {
                    queue.push_front(s);
                }
            }
            Step::Usage { used, size } => {
                peer.update(SessionUpdate::UsageUpdate(
                    UsageUpdate::new(used, size).cost(Cost::new(0.0, "USD")),
                ))?;
            }
            Step::WaitForCancel { max_ms } => {
                tokio::select! {
                    () = tokio::time::sleep(Duration::from_millis(max_ms)) => {}
                    () = cancel.cancelled() => return Ok(TurnEnd::Stop(StopReason::Cancelled)),
                }
            }
            Step::Crash { code, message } => return Ok(TurnEnd::Crash { code, message }),
        }
    }
    Ok(TurnEnd::Stop(StopReason::EndTurn))
}

async fn read_file(root: &Path, rel: &str) -> (ToolCallStatus, String) {
    let path = match guard::resolve_inside(root, rel) {
        Ok(p) => p,
        Err(e) => return (ToolCallStatus::Failed, e.to_string()),
    };
    match tokio::fs::read(&path).await {
        Ok(bytes) => (
            ToolCallStatus::Completed,
            format!("Read {rel}: {} bytes.", bytes.len()),
        ),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => (
            ToolCallStatus::Completed,
            format!("{rel} does not exist; nothing to read."),
        ),
        Err(e) => (ToolCallStatus::Failed, format!("cannot read {rel}: {e}")),
    }
}

/// One long-scenario edit: makes the parent directory of `rel` (inside the
/// root), creates `rel` with `content` (never overwriting), then appends
/// `log_line` and a newline to `log_rel`. Returns the diffs of both files.
/// When `rel` cannot be created the log is left untouched.
async fn long_write(
    root: &Path,
    rel: &str,
    content: &str,
    log_rel: &str,
    log_line: &str,
) -> Result<Vec<Diff>, String> {
    use tokio::io::AsyncWriteExt;
    for dir in [rel, log_rel]
        .iter()
        .filter_map(|r| r.rsplit_once('/').map(|(d, _)| d))
    {
        let path = guard::resolve_inside(root, dir).map_err(|e| e.to_string())?;
        match tokio::fs::create_dir(&path).await {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists && path.is_dir() => {}
            Err(e) => return Err(format!("cannot create {dir}: {e}")),
        }
    }
    let file = write_file(root, rel, content).await?;
    let log = guard::resolve_inside(root, log_rel).map_err(|e| e.to_string())?;
    let old = match tokio::fs::read_to_string(&log).await {
        Ok(t) => Some(t),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => return Err(format!("cannot read {log_rel}: {e}")),
    };
    let mut f = tokio::fs::OpenOptions::new()
        .append(true)
        .create(true)
        .open(&log)
        .await
        .map_err(|e| format!("cannot open {log_rel}: {e}"))?;
    let line = format!("{log_line}\n");
    f.write_all(line.as_bytes())
        .await
        .map_err(|e| format!("cannot write {log_rel}: {e}"))?;
    f.flush()
        .await
        .map_err(|e| format!("cannot write {log_rel}: {e}"))?;
    let new = format!("{}{line}", old.as_deref().unwrap_or(""));
    Ok(vec![
        Diff::new(file, content.to_owned()),
        Diff::new(log, new).old_text(old),
    ])
}

/// Creates `rel` inside `root` with `content` and returns its path. Never
/// overwrites: the file is opened with `create_new` (`O_EXCL`, which also
/// refuses a symlink in its place), so an existing file, the user's or an
/// earlier run's, is left exactly as it is and the write fails.
async fn write_file(root: &Path, rel: &str, content: &str) -> Result<std::path::PathBuf, String> {
    use tokio::io::AsyncWriteExt;
    let path = guard::resolve_inside(root, rel).map_err(|e| e.to_string())?;
    let mut file = match tokio::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&path)
        .await
    {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
            return Err(format!(
                "{rel} already exists; the Demo agent never overwrites files, left it unchanged"
            ));
        }
        Err(e) => return Err(format!("cannot create {rel}: {e}")),
    };
    file.write_all(content.as_bytes())
        .await
        .map_err(|e| format!("cannot write {rel}: {e}"))?;
    file.flush()
        .await
        .map_err(|e| format!("cannot write {rel}: {e}"))?;
    Ok(path)
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use agent_client_protocol::v1::schema::SelectedPermissionOutcome;

    use super::*;
    use crate::scenario::{DEMO_CONTENT, DEMO_FILE, Scenario, TurnCtx, script};

    /// Records updates; answers permission requests with a fixed option.
    struct Recorder {
        updates: Mutex<Vec<SessionUpdate>>,
        answer: Option<&'static str>,
        asked: Mutex<Vec<RequestPermissionRequest>>,
    }

    impl Recorder {
        fn new(answer: Option<&'static str>) -> Self {
            Self {
                updates: Mutex::new(Vec::new()),
                answer,
                asked: Mutex::new(Vec::new()),
            }
        }
        fn kinds(&self) -> Vec<&'static str> {
            self.updates
                .lock()
                .unwrap()
                .iter()
                .map(|u| match u {
                    SessionUpdate::Plan(_) => "plan",
                    SessionUpdate::AgentMessageChunk(_) => "chunk",
                    SessionUpdate::AgentThoughtChunk(_) => "thought",
                    SessionUpdate::ToolCall(_) => "tool",
                    SessionUpdate::ToolCallUpdate(_) => "tool-update",
                    SessionUpdate::UsageUpdate(_) => "usage",
                    _ => "other",
                })
                .collect()
        }
    }

    impl Peer for Recorder {
        fn update(&self, update: SessionUpdate) -> Result<(), agent_client_protocol::Error> {
            self.updates.lock().unwrap().push(update);
            Ok(())
        }
        async fn ask(
            &self,
            req: RequestPermissionRequest,
        ) -> Result<RequestPermissionOutcome, agent_client_protocol::Error> {
            self.asked.lock().unwrap().push(req);
            Ok(match self.answer {
                Some(id) => RequestPermissionOutcome::Selected(SelectedPermissionOutcome::new(id)),
                None => RequestPermissionOutcome::Cancelled,
            })
        }
    }

    fn env(root: &Path) -> TurnEnv {
        TurnEnv {
            session_id: "s1".to_owned(),
            root: root.to_path_buf(),
            speed: 0.0,
        }
    }

    fn ctx() -> TurnCtx<'static> {
        TurnCtx {
            turn: 1,
            prompt: "go",
            history: &[],
            persona: crate::scenario::Persona::Default,
            long_next: 1,
        }
    }

    #[tokio::test]
    async fn demo_allow_writes_file_and_ends_turn() {
        let dir = tempfile::tempdir().unwrap();
        let root = crate::guard::canonical_root(dir.path()).unwrap();
        let peer = Recorder::new(Some(OPT_ALLOW_ONCE));
        let end = run_turn(
            &peer,
            &env(&root),
            script(Scenario::Demo, ctx()),
            &CancellationToken::new(),
        )
        .await
        .unwrap();
        assert_eq!(end, TurnEnd::Stop(StopReason::EndTurn));
        assert_eq!(
            std::fs::read_to_string(root.join(DEMO_FILE)).unwrap(),
            DEMO_CONTENT
        );
        assert_eq!(
            peer.kinds(),
            [
                "plan",
                "thought",
                "chunk",
                "chunk",
                "chunk",
                "tool",
                "tool-update",
                "plan",
                "tool",
                "tool-update",
                "plan",
                "tool",
                "tool-update",
                "chunk",
                "plan",
                "usage"
            ]
        );
        // The edit update carries a diff with an absolute path and no old text.
        let updates = peer.updates.lock().unwrap();
        let diff = updates.iter().find_map(|u| match u {
            SessionUpdate::ToolCallUpdate(t) => t.fields.content.as_ref().and_then(|c| {
                c.iter().find_map(|c| match c {
                    ToolCallContent::Diff(d) => Some(d.clone()),
                    _ => None,
                })
            }),
            _ => None,
        });
        let diff = diff.unwrap();
        assert_eq!(diff.path, root.join(DEMO_FILE));
        assert_eq!(diff.old_text, None);
        let asked = peer.asked.lock().unwrap();
        assert_eq!(asked.len(), 1);
        assert_eq!(asked[0].options.len(), 3);
    }

    #[tokio::test]
    async fn demo_reject_reports_failure() {
        let dir = tempfile::tempdir().unwrap();
        let root = crate::guard::canonical_root(dir.path()).unwrap();
        let peer = Recorder::new(Some(OPT_REJECT_ONCE));
        let end = run_turn(
            &peer,
            &env(&root),
            script(Scenario::Demo, ctx()),
            &CancellationToken::new(),
        )
        .await
        .unwrap();
        assert_eq!(end, TurnEnd::Stop(StopReason::EndTurn));
        let updates = peer.updates.lock().unwrap();
        assert!(updates.iter().any(|u| matches!(
            u,
            SessionUpdate::ToolCallUpdate(t)
                if t.tool_call_id.0.as_ref() == "exec-1"
                    && t.fields.status == Some(ToolCallStatus::Failed)
        )));
    }

    #[tokio::test]
    async fn cancelled_permission_cancels_turn() {
        let dir = tempfile::tempdir().unwrap();
        let root = crate::guard::canonical_root(dir.path()).unwrap();
        let peer = Recorder::new(None);
        let end = run_turn(
            &peer,
            &env(&root),
            script(Scenario::Permission, ctx()),
            &CancellationToken::new(),
        )
        .await
        .unwrap();
        assert_eq!(end, TurnEnd::Stop(StopReason::Cancelled));
    }

    #[tokio::test]
    async fn cancel_token_stops_wait() {
        let dir = tempfile::tempdir().unwrap();
        let root = crate::guard::canonical_root(dir.path()).unwrap();
        let peer = Recorder::new(None);
        let cancel = CancellationToken::new();
        let c2 = cancel.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(50)).await;
            c2.cancel();
        });
        let end = tokio::time::timeout(
            Duration::from_secs(10),
            run_turn(&peer, &env(&root), script(Scenario::Cancel, ctx()), &cancel),
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(end, TurnEnd::Stop(StopReason::Cancelled));
    }

    #[tokio::test]
    async fn error_scenario_crashes() {
        let dir = tempfile::tempdir().unwrap();
        let root = crate::guard::canonical_root(dir.path()).unwrap();
        let peer = Recorder::new(None);
        let end = run_turn(
            &peer,
            &env(&root),
            script(Scenario::Error, ctx()),
            &CancellationToken::new(),
        )
        .await
        .unwrap();
        assert!(matches!(end, TurnEnd::Crash { code: 3, .. }));
    }

    #[tokio::test]
    async fn write_outside_cwd_fails_without_writing() {
        let dir = tempfile::tempdir().unwrap();
        let root = crate::guard::canonical_root(dir.path()).unwrap();
        let peer = Recorder::new(None);
        let steps = vec![Step::WriteFile {
            id: "w",
            rel: "../escape.txt",
            content: "x".to_owned(),
        }];
        run_turn(&peer, &env(&root), steps, &CancellationToken::new())
            .await
            .unwrap();
        assert!(!dir.path().parent().unwrap().join("escape.txt").exists());
        let updates = peer.updates.lock().unwrap();
        assert!(matches!(
            &updates[0],
            SessionUpdate::ToolCallUpdate(t) if t.fields.status == Some(ToolCallStatus::Failed)
        ));
    }

    #[tokio::test]
    async fn existing_demo_file_is_never_overwritten() {
        let dir = tempfile::tempdir().unwrap();
        let root = crate::guard::canonical_root(dir.path()).unwrap();
        std::fs::write(root.join(DEMO_FILE), "the user's notes\n").unwrap();
        let peer = Recorder::new(Some(OPT_ALLOW_ONCE));
        let end = run_turn(
            &peer,
            &env(&root),
            script(Scenario::Demo, ctx()),
            &CancellationToken::new(),
        )
        .await
        .unwrap();
        // The turn goes on; only the edit fails.
        assert_eq!(end, TurnEnd::Stop(StopReason::EndTurn));
        assert_eq!(
            std::fs::read_to_string(root.join(DEMO_FILE)).unwrap(),
            "the user's notes\n"
        );
        let updates = peer.updates.lock().unwrap();
        assert!(updates.iter().any(|u| matches!(u,
            SessionUpdate::ToolCallUpdate(t) if t.tool_call_id.0.as_ref() == "edit-1"
                && t.fields.status == Some(ToolCallStatus::Failed))));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn symlink_in_place_of_the_demo_file_is_not_followed() {
        let dir = tempfile::tempdir().unwrap();
        let root = crate::guard::canonical_root(dir.path()).unwrap();
        let target = root.join("target.txt");
        std::os::unix::fs::symlink(&target, root.join("link.md")).unwrap();
        let peer = Recorder::new(None);
        let steps = vec![Step::WriteFile {
            id: "w",
            rel: "link.md",
            content: "x".to_owned(),
        }];
        run_turn(&peer, &env(&root), steps, &CancellationToken::new())
            .await
            .unwrap();
        assert!(!target.exists());
    }

    fn long_ctx(prompt: &'static str, long_next: u32, alt: bool) -> TurnCtx<'static> {
        TurnCtx {
            prompt,
            long_next,
            persona: if alt {
                crate::scenario::Persona::Alt
            } else {
                crate::scenario::Persona::Default
            },
            turn: 2,
            ..ctx()
        }
    }

    #[tokio::test]
    async fn long_writes_files_log_and_diffs_with_a_floor_per_step() {
        let dir = tempfile::tempdir().unwrap();
        let root = crate::guard::canonical_root(dir.path()).unwrap();
        let peer = Recorder::new(None);
        let started = std::time::Instant::now();
        let end = run_turn(
            &peer,
            &env(&root),
            script(Scenario::Long, long_ctx("#long steps=3", 1, false)),
            &CancellationToken::new(),
        )
        .await
        .unwrap();
        // Speed 0, yet every step waits the fixed floor.
        assert!(started.elapsed() >= Duration::from_millis(3 * 200));
        assert_eq!(end, TurnEnd::Stop(StopReason::EndTurn));
        for n in 1..=3 {
            assert!(root.join(format!("forge-long/step-{n:02}.txt")).is_file());
        }
        assert_eq!(
            std::fs::read_to_string(root.join("forge-long/log.md")).unwrap(),
            "step 01: forge-long/step-01.txt\nstep 02: forge-long/step-02.txt\n\
             step 03: forge-long/step-03.txt\n"
        );
        assert_eq!(
            peer.kinds(),
            ["thought", "tool", "tool-update", "chunk"].repeat(3)
        );
        // The second edit reports two diffs: the new step file, and the log
        // with its previous text.
        let updates = peer.updates.lock().unwrap();
        let diffs: Vec<Diff> = updates
            .iter()
            .filter_map(|u| match u {
                SessionUpdate::ToolCallUpdate(t) if t.tool_call_id.0.as_ref() == "long-02" => {
                    t.fields.content.clone()
                }
                _ => None,
            })
            .flatten()
            .filter_map(|c| match c {
                ToolCallContent::Diff(d) => Some(d),
                _ => None,
            })
            .collect();
        assert_eq!(diffs.len(), 2);
        assert_eq!(diffs[0].path, root.join("forge-long/step-02.txt"));
        assert_eq!(diffs[0].old_text, None);
        assert_eq!(diffs[1].path, root.join("forge-long/log.md"));
        assert_eq!(
            diffs[1].old_text.as_deref(),
            Some("step 01: forge-long/step-01.txt\n")
        );
        assert!(
            diffs[1]
                .new_text
                .ends_with("step 02: forge-long/step-02.txt\n")
        );
    }

    #[tokio::test]
    async fn long_alt_continues_numbering_and_prefixes_log() {
        let dir = tempfile::tempdir().unwrap();
        let root = crate::guard::canonical_root(dir.path()).unwrap();
        std::fs::create_dir(root.join("forge-long")).unwrap();
        std::fs::write(root.join("forge-long/step-08.txt"), "x").unwrap();
        std::fs::write(root.join("forge-long/log.md"), "step 08\n").unwrap();
        let next = crate::scenario::long_next_index(
            std::fs::read_dir(root.join("forge-long"))
                .unwrap()
                .map(|e| e.unwrap().file_name().to_string_lossy().into_owned()),
        );
        assert_eq!(next, 9);
        let peer = Recorder::new(None);
        run_turn(
            &peer,
            &env(&root),
            script(Scenario::Long, long_ctx("#long steps=2", next, true)),
            &CancellationToken::new(),
        )
        .await
        .unwrap();
        assert!(root.join("forge-long/alt-09.txt").is_file());
        assert!(root.join("forge-long/alt-10.txt").is_file());
        assert_eq!(
            std::fs::read_to_string(root.join("forge-long/log.md")).unwrap(),
            "step 08\nalt: step 09: forge-long/alt-09.txt\nalt: step 10: forge-long/alt-10.txt\n"
        );
    }

    #[tokio::test]
    async fn long_write_never_overwrites_and_stays_inside() {
        let dir = tempfile::tempdir().unwrap();
        let root = crate::guard::canonical_root(dir.path()).unwrap();
        std::fs::create_dir(root.join("forge-long")).unwrap();
        std::fs::write(root.join("forge-long/step-01.txt"), "mine").unwrap();
        let peer = Recorder::new(None);
        let steps = vec![
            Step::LongWrite {
                id: "a".to_owned(),
                rel: "forge-long/step-01.txt".to_owned(),
                content: "x".to_owned(),
                log_rel: "forge-long/log.md".to_owned(),
                log_line: "l".to_owned(),
            },
            Step::LongWrite {
                id: "b".to_owned(),
                rel: "../escape/step-01.txt".to_owned(),
                content: "x".to_owned(),
                log_rel: "forge-long/log.md".to_owned(),
                log_line: "l".to_owned(),
            },
        ];
        run_turn(&peer, &env(&root), steps, &CancellationToken::new())
            .await
            .unwrap();
        assert_eq!(
            std::fs::read_to_string(root.join("forge-long/step-01.txt")).unwrap(),
            "mine"
        );
        // A failed edit leaves the log alone.
        assert!(!root.join("forge-long/log.md").exists());
        assert!(!dir.path().parent().unwrap().join("escape").exists());
        let updates = peer.updates.lock().unwrap();
        assert_eq!(updates.len(), 2);
        assert!(updates.iter().all(|u| matches!(u,
            SessionUpdate::ToolCallUpdate(t) if t.fields.status == Some(ToolCallStatus::Failed))));
    }

    #[tokio::test]
    async fn floor_is_cancellable() {
        let cancel = CancellationToken::new();
        cancel.cancel();
        let dir = tempfile::tempdir().unwrap();
        let peer = Recorder::new(None);
        let end = run_turn(&peer, &env(dir.path()), vec![Step::Floor(60_000)], &cancel)
            .await
            .unwrap();
        assert_eq!(end, TurnEnd::Stop(StopReason::Cancelled));
    }
}
