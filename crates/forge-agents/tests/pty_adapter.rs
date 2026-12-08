//! End-to-end tests of the generic PTY adapter. Two hosts stand in for
//! `forged`: one runs real processes on a PTY through `forge-pty`, one is a
//! scripted fake fed by the test. No real harness runs; every process runs
//! in a fresh temp dir.

#![cfg(unix)]
#![allow(clippy::expect_used, clippy::unwrap_used)] // test helpers panic on setup failure

use std::ffi::OsString;
use std::io::{Read, Write};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use forge_agents::status::AgentStatus;
use forge_agents::{
    Adapter, AgentCommand, AgentError, AgentEvent, AgentHandle, ExitInfo, LaunchSpec, PresetId,
    PtyAdapter, PtyControl, PtyExit, PtyHost, PtyTap, PtyTiming, SpawnSpec,
};
use forge_protocol::agent::{AgentId, AgentUpdate};
use forge_protocol::session::SessionId;
use tokio::sync::{broadcast, mpsc, oneshot};

const STEP: Duration = Duration::from_secs(10);

/// Fast heuristics so tests finish quickly.
fn timing() -> PtyTiming {
    PtyTiming {
        busy_window: Duration::from_millis(300),
        idle_after: Duration::from_millis(700),
        debounce: Duration::from_millis(100),
        tick: Duration::from_millis(20),
        activity_every: Duration::from_millis(100),
        submit_delay: Duration::from_millis(10),
        stop_wait: Duration::from_secs(5),
        exit_wait: Duration::from_secs(5),
    }
}

// ---------------------------------------------------------------- hosts --

/// Writes and closes seen by a host.
#[derive(Default)]
struct Log {
    writes: Mutex<Vec<u8>>,
    closed: Mutex<bool>,
}

impl Log {
    fn written(&self) -> Vec<u8> {
        self.writes.lock().unwrap().clone()
    }
}

/// A [`PtyHost`] running real processes on a PTY via `forge-pty`.
#[derive(Default)]
struct RealHost {
    log: Arc<Log>,
    control: Mutex<Option<Arc<RealControl>>>,
}

struct RealControl {
    log: Arc<Log>,
    writer: Mutex<Box<dyn Write + Send>>,
    killer: Mutex<forge_pty::PtyKiller>,
}

impl PtyControl for RealControl {
    fn write(&self, data: &[u8]) -> Result<(), AgentError> {
        self.log.writes.lock().unwrap().extend_from_slice(data);
        let mut w = self.writer.lock().unwrap();
        w.write_all(data)
            .and_then(|()| w.flush())
            .map_err(|e| AgentError::Pty(e.to_string()))
    }

    fn close(&self) -> Result<(), AgentError> {
        *self.log.closed.lock().unwrap() = true;
        self.killer
            .lock()
            .unwrap()
            .kill()
            .map_err(|e| AgentError::Pty(e.to_string()))
    }
}

impl RealHost {
    /// Types into the session as the user would in the live terminal.
    fn user_types(&self, data: &[u8]) {
        let c = self.control.lock().unwrap().clone().expect("spawned");
        let mut w = c.writer.lock().unwrap();
        w.write_all(data).unwrap();
        w.flush().unwrap();
    }
}

impl PtyHost for RealHost {
    fn spawn(&self, spec: SpawnSpec, _owner: AgentId) -> Result<PtyTap, AgentError> {
        let mut ps = forge_pty::SpawnSpec::new(spec.program.into_os_string());
        ps.args = spec.args;
        ps.env = spec.env;
        ps.cwd = Some(spec.cwd);
        let spawned = forge_pty::spawn(&ps).map_err(|e| AgentError::Pty(e.to_string()))?;
        let forge_pty::SpawnedPty {
            control: pty_control,
            mut reader,
            writer,
            mut child,
        } = spawned;
        let (tx, rx) = broadcast::channel::<Arc<[u8]>>(256);
        let (exit_tx, exit_rx) = oneshot::channel();
        let control = Arc::new(RealControl {
            log: self.log.clone(),
            writer: Mutex::new(writer),
            killer: Mutex::new(child.killer()),
        });
        *self.control.lock().unwrap() = Some(control.clone());
        std::thread::spawn(move || {
            let _keep_master = pty_control;
            let mut buf = [0u8; 4096];
            loop {
                match reader.read(&mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        let _ = tx.send(Arc::from(&buf[..n]));
                    }
                }
            }
            // Dropping `tx` closes the tap: the session is over.
            drop(tx);
            if let Ok(x) = child.wait() {
                let _ = exit_tx.send(match x.signal {
                    Some(name) => PtyExit {
                        code: None,
                        signal: Some(signal_number(&name)),
                    },
                    None => PtyExit {
                        code: Some(i32::try_from(x.code).unwrap_or(i32::MAX)),
                        signal: None,
                    },
                });
            }
        });
        Ok(PtyTap {
            session_id: SessionId("real-session".to_owned()),
            output: rx,
            control,
            exit: exit_rx,
        })
    }
}

/// `forge-pty` reports signal names; tests only need a few numbers.
fn signal_number(name: &str) -> i32 {
    match name {
        "Hangup" | "SIGHUP" => 1,
        "Interrupt" | "SIGINT" => 2,
        "Killed" | "SIGKILL" => 9,
        "Terminated" | "SIGTERM" => 15,
        _ => -1,
    }
}

/// The scripted session's output sender; `None` once the session ended.
type SharedTx = Arc<Mutex<Option<broadcast::Sender<Arc<[u8]>>>>>;
/// The scripted session's exit status sender.
type SharedExit = Arc<Mutex<Option<oneshot::Sender<PtyExit>>>>;

/// A scripted [`PtyHost`]: the test pushes output and reads the writes.
#[derive(Default)]
struct ScriptHost {
    log: Arc<Log>,
    tx: SharedTx,
    exit: SharedExit,
    /// Arguments of the last spawn.
    args: Mutex<Vec<OsString>>,
}

struct ScriptControl {
    log: Arc<Log>,
    tx: SharedTx,
    exit: SharedExit,
}

impl PtyControl for ScriptControl {
    fn write(&self, data: &[u8]) -> Result<(), AgentError> {
        self.log.writes.lock().unwrap().extend_from_slice(data);
        Ok(())
    }

    fn close(&self) -> Result<(), AgentError> {
        *self.log.closed.lock().unwrap() = true;
        // The session ends like a hung-up process: tap closed, SIGHUP.
        self.tx.lock().unwrap().take();
        if let Some(e) = self.exit.lock().unwrap().take() {
            let _ = e.send(PtyExit {
                code: None,
                signal: Some(1),
            });
        }
        Ok(())
    }
}

impl ScriptHost {
    fn output(&self, data: &[u8]) {
        if let Some(tx) = self.tx.lock().unwrap().as_ref() {
            let _ = tx.send(Arc::from(data));
        }
    }

    /// The program exits on its own with `status`.
    fn exit(&self, status: PtyExit) {
        self.tx.lock().unwrap().take();
        if let Some(e) = self.exit.lock().unwrap().take() {
            let _ = e.send(status);
        }
    }
}

impl PtyHost for ScriptHost {
    fn spawn(&self, spec: SpawnSpec, _owner: AgentId) -> Result<PtyTap, AgentError> {
        *self.args.lock().unwrap() = spec.args;
        let (tx, rx) = broadcast::channel(256);
        *self.tx.lock().unwrap() = Some(tx);
        let (exit_tx, exit_rx) = oneshot::channel();
        *self.exit.lock().unwrap() = Some(exit_tx);
        Ok(PtyTap {
            session_id: SessionId("script-session".to_owned()),
            output: rx,
            control: Arc::new(ScriptControl {
                log: self.log.clone(),
                tx: self.tx.clone(),
                exit: self.exit.clone(),
            }),
            exit: exit_rx,
        })
    }
}

// --------------------------------------------------------------- driver --

struct Running {
    handle: AgentHandle,
    events: mpsc::Receiver<AgentEvent>,
    seen: Vec<AgentEvent>,
    _dir: tempfile::TempDir,
}

fn launch(host: Arc<dyn PtyHost>, preset: PresetId, program: &str, args: &[&str]) -> Running {
    launch_with(host, preset, program, args, None, 1024)
}

fn launch_with(
    host: Arc<dyn PtyHost>,
    preset: PresetId,
    program: &str,
    args: &[&str],
    initial_prompt: Option<&str>,
    event_queue: usize,
) -> Running {
    let dir = tempfile::tempdir().unwrap();
    let (tx, rx) = mpsc::channel(event_queue);
    let spec = LaunchSpec {
        agent_id: AgentId::from("pty-agent"),
        program: PathBuf::from(program),
        args: args.iter().map(OsString::from).collect(),
        env: vec![],
        cwd: dir.path().to_path_buf(),
        process_cwd: None,
        initial_prompt: initial_prompt.map(str::to_owned),
    };
    let handle = PtyAdapter::new(preset)
        .with_timing(timing())
        .launch(spec, host, tx)
        .expect("launch");
    Running {
        handle,
        events: rx,
        seen: Vec::new(),
        _dir: dir,
    }
}

impl Running {
    async fn wait_for(&mut self, what: &str, pred: impl Fn(&AgentEvent) -> bool) -> AgentEvent {
        let deadline = tokio::time::Instant::now() + STEP;
        loop {
            let ev = tokio::time::timeout_at(deadline, self.events.recv())
                .await
                .unwrap_or_else(|_| panic!("timed out waiting for {what}; seen {:#?}", self.seen))
                .unwrap_or_else(|| {
                    panic!("events closed waiting for {what}; seen {:#?}", self.seen)
                });
            self.seen.push(ev.clone());
            if pred(&ev) {
                return ev;
            }
        }
    }

    async fn wait_status(&mut self, s: AgentStatus) {
        self.wait_for(
            &format!("{s:?}"),
            |e| matches!(e, AgentEvent::Status(x, _) if *x == s),
        )
        .await;
    }

    async fn send(&self, c: AgentCommand) {
        self.handle.cmd.send(c).await.unwrap();
    }

    async fn exited(&mut self) -> ExitInfo {
        match self
            .wait_for("Exited", |e| matches!(e, AgentEvent::Exited(_)))
            .await
        {
            AgentEvent::Exited(i) => i,
            _ => unreachable!(),
        }
    }

    fn statuses(&self) -> Vec<AgentStatus> {
        self.seen
            .iter()
            .filter_map(|e| match e {
                AgentEvent::Status(s, _) => Some(*s),
                _ => None,
            })
            .collect()
    }

    fn assert_only_user_messages(&self) {
        for e in &self.seen {
            assert!(
                !matches!(e, AgentEvent::Update(u) if !matches!(u, AgentUpdate::UserMessage { .. })),
                "PTY output must stay in the terminal: {e:?}"
            );
        }
    }
}

// ---------------------------------------------------------------- tests --

#[test]
fn capabilities() {
    let c = PtyAdapter::new(PresetId::Generic).capabilities();
    assert!(c.live_terminal && c.cancel);
    assert!(!c.structured_updates && !c.permissions && !c.acp);
    assert!(!c.usage && !c.cost && !c.context_window);
}

#[tokio::test(flavor = "multi_thread")]
async fn relative_cwd_is_rejected() {
    let (tx, _rx) = mpsc::channel(8);
    let spec = LaunchSpec {
        agent_id: AgentId::from("a"),
        program: PathBuf::from("/bin/sh"),
        args: vec![],
        env: vec![],
        cwd: PathBuf::from("relative"),
        process_cwd: None,
        initial_prompt: None,
    };
    let e = PtyAdapter::new(PresetId::Generic)
        .launch(spec, Arc::new(ScriptHost::default()), tx)
        .unwrap_err();
    assert!(matches!(e, AgentError::InvalidSpec(_)), "{e}");
}

#[tokio::test(flavor = "multi_thread")]
async fn scripted_sh_yes_no_prompt_round_trip() {
    let host = Arc::new(RealHost::default());
    let script = "echo preparing; for f in a b c; do echo \"  removing build/$f.o\"; done; \
                  printf 'Remove 3 files? (y/n) '; read ans; echo \"answer=$ans\"; \
                  echo 'removed 3 files'; exec sleep 30";
    let mut a = launch(host.clone(), PresetId::Generic, "/bin/sh", &["-c", script]);
    assert_eq!(
        a.handle.session_id,
        Some(SessionId("real-session".to_owned()))
    );

    let ev = a
        .wait_for("attention", |e| {
            matches!(e, AgentEvent::AttentionRequested { .. })
        })
        .await;
    let AgentEvent::AttentionRequested { title, excerpt } = ev else {
        unreachable!()
    };
    assert_eq!(title, "Remove 3 files? (y/n)");
    assert!(excerpt.contains("removing build/c.o"), "{excerpt}");
    a.wait_status(AgentStatus::WaitingApproval).await;
    // The adapter never answers by itself.
    assert!(host.log.written().is_empty(), "{:?}", host.log.written());

    // The user answers in the terminal.
    host.user_types(b"y\r");
    a.wait_for("cleared", |e| matches!(e, AgentEvent::AttentionCleared))
        .await;
    a.wait_status(AgentStatus::Idle).await;
    let statuses = a.statuses();
    let appr = statuses
        .iter()
        .position(|s| *s == AgentStatus::WaitingApproval)
        .unwrap();
    assert!(
        !statuses[..appr].contains(&AgentStatus::Idle),
        "no transient Idle before the prompt: {statuses:?}"
    );

    a.send(AgentCommand::Stop { force: false }).await;
    let info = a.exited().await;
    assert!(info.stopped, "{info:?}");
    assert_eq!(info.error, None, "a stop is never an error");
    assert!(*host.log.closed.lock().unwrap());
    assert!(host.log.written().is_empty(), "stop writes nothing");
    assert!(a.statuses().ends_with(&[AgentStatus::Done]));
    a.assert_only_user_messages();
}

#[tokio::test(flavor = "multi_thread")]
async fn real_process_exiting_by_itself() {
    let host = Arc::new(RealHost::default());
    let mut a = launch(
        host,
        PresetId::Generic,
        "/bin/sh",
        &["-c", "echo hello from the agent; sleep 0.2"],
    );
    let info = a.exited().await;
    assert!(!info.stopped);
    assert_eq!(info.error, None);
    assert_eq!(info.code, Some(0));
    assert_eq!(a.statuses().last(), Some(&AgentStatus::Done));
}

#[tokio::test(flavor = "multi_thread")]
async fn real_process_failing_is_an_error() {
    let host = Arc::new(RealHost::default());
    let mut a = launch(
        host,
        PresetId::Generic,
        "/bin/sh",
        &["-c", "echo something broke; exit 3"],
    );
    let info = a.exited().await;
    assert!(!info.stopped);
    assert_eq!(info.code, Some(3));
    assert_eq!(info.error.as_deref(), Some("exited with code 3"));
    assert!(
        a.seen.iter().any(|e| matches!(e,
            AgentEvent::Status(AgentStatus::Error, Some(t)) if t == "exited with code 3")),
        "{:#?}",
        a.seen
    );
    assert!(!a.statuses().contains(&AgentStatus::Done));
}

#[tokio::test(flavor = "multi_thread")]
async fn killed_by_a_signal_is_an_error() {
    let host = Arc::new(ScriptHost::default());
    let mut a = launch(host.clone(), PresetId::Generic, "/bin/fake", &[]);
    host.output(b"> ");
    a.wait_status(AgentStatus::Idle).await;
    host.exit(PtyExit {
        code: None,
        signal: Some(9),
    });
    let info = a.exited().await;
    assert_eq!(info.signal, Some(9));
    assert_eq!(info.error.as_deref(), Some("exited with signal 9"));
    assert_eq!(a.statuses().last(), Some(&AgentStatus::Error));
}

#[tokio::test(flavor = "multi_thread")]
async fn unknown_exit_status_is_clean() {
    let host = Arc::new(ScriptHost::default());
    let mut a = launch(host.clone(), PresetId::Generic, "/bin/fake", &[]);
    // Output closes and the exit sender is dropped without a status.
    host.tx.lock().unwrap().take();
    host.exit.lock().unwrap().take();
    let info = a.exited().await;
    assert_eq!((info.code, info.signal, info.error), (None, None, None));
    assert_eq!(a.statuses().last(), Some(&AgentStatus::Done));
}

#[tokio::test(flavor = "multi_thread")]
async fn prompt_is_typed_and_echoed() {
    let host = Arc::new(ScriptHost::default());
    let mut a = launch(host.clone(), PresetId::Generic, "/bin/fake", &[]);
    host.output(b"welcome to the fake agent\r\n> ");
    a.wait_status(AgentStatus::Idle).await;

    a.send(AgentCommand::Prompt("fix the build".to_owned()))
        .await;
    let ev = a
        .wait_for("user message", |e| matches!(e, AgentEvent::Update(_)))
        .await;
    assert_eq!(
        ev,
        AgentEvent::Update(AgentUpdate::UserMessage {
            text: "fix the build".to_owned()
        })
    );
    a.wait_status(AgentStatus::Working).await;
    assert_eq!(host.log.written(), b"fix the build\r");

    // Output while working, then silence: activity text, then Idle.
    host.output(b"\x1b[32mreading src/main.rs\x1b[0m\r\nediting src/lib.rs, line 42 of 300\r\n");
    a.wait_for("activity", |e| {
        matches!(e, AgentEvent::Status(_, Some(t)) if t == "editing src/lib.rs, line 42 of 300")
    })
    .await;
    a.wait_status(AgentStatus::Idle).await;
    a.assert_only_user_messages();

    a.send(AgentCommand::Stop { force: true }).await;
    assert!(a.exited().await.stopped);
}

#[tokio::test(flavor = "multi_thread")]
async fn multi_line_prompt_uses_bracketed_paste_when_enabled() {
    let host = Arc::new(ScriptHost::default());
    let mut a = launch(host.clone(), PresetId::Generic, "/bin/fake", &[]);
    host.output(b"\x1b[?2004hready\r\n> ");
    a.wait_status(AgentStatus::Idle).await;
    a.send(AgentCommand::Prompt("line one\nline two".to_owned()))
        .await;
    a.wait_status(AgentStatus::Working).await;
    assert_eq!(
        host.log.written(),
        b"\x1b[200~line one\nline two\x1b[201~\r"
    );
    a.send(AgentCommand::Stop { force: false }).await;
    a.exited().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn cancel_sends_ctrl_c() {
    let host = Arc::new(ScriptHost::default());
    let mut a = launch(host.clone(), PresetId::Generic, "/bin/fake", &[]);
    host.output(b"> ");
    a.wait_status(AgentStatus::Idle).await;
    a.send(AgentCommand::Cancel).await;
    a.send(AgentCommand::Stop { force: false }).await;
    let info = a.exited().await;
    assert!(info.stopped);
    assert_eq!(host.log.written(), b"\x03");
}

#[tokio::test(flavor = "multi_thread")]
async fn cancel_sequence_follows_the_preset() {
    for (preset, want) in [
        (PresetId::ClaudeCli, &b"\x1b"[..]),
        (PresetId::CodexCli, b"\x1b"),
        (PresetId::Aider, b"\x03"),
        (PresetId::Generic, b"\x03"),
    ] {
        let host = Arc::new(ScriptHost::default());
        let mut a = launch(host.clone(), preset, "/bin/fake", &[]);
        host.output(b"> ");
        a.wait_status(AgentStatus::Idle).await;
        a.send(AgentCommand::Cancel).await;
        a.send(AgentCommand::Stop { force: false }).await;
        let info = a.exited().await;
        // Stopped by us: the SIGHUP exit is not an error.
        assert!(info.stopped && info.error.is_none(), "{info:?}");
        assert_eq!(a.statuses().last(), Some(&AgentStatus::Done));
        assert_eq!(host.log.written(), want, "{preset:?}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn claude_like_dialog_raises_attention() {
    const DIALOG: &[u8] = include_bytes!("fixtures/pty/claude-approval.ansi");
    let host = Arc::new(ScriptHost::default());
    let mut a = launch(host.clone(), PresetId::ClaudeCli, "/bin/fake", &[]);
    host.output(DIALOG);
    let ev = a
        .wait_for("attention", |e| {
            matches!(e, AgentEvent::AttentionRequested { .. })
        })
        .await;
    assert!(
        matches!(&ev, AgentEvent::AttentionRequested { title, .. } if title == "Do you want to proceed?"),
        "{ev:?}"
    );
    a.wait_status(AgentStatus::WaitingApproval).await;

    // The program exits while the prompt is shown: attention is withdrawn
    // before the exit.
    host.exit(PtyExit {
        code: Some(0),
        signal: None,
    });
    let info = a.exited().await;
    assert!(!info.stopped);
    let cleared = a
        .seen
        .iter()
        .position(|e| matches!(e, AgentEvent::AttentionCleared))
        .expect("attention cleared");
    assert_eq!(cleared, a.seen.len() - 3, "{:#?}", a.seen); // Cleared, Status(Done), Exited
    assert!(host.log.written().is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn prompt_while_starting_is_sent_once_ready() {
    let host = Arc::new(ScriptHost::default());
    let mut a = launch(host.clone(), PresetId::Generic, "/bin/fake", &[]);
    a.send(AgentCommand::Prompt("hello".to_owned())).await;
    // Still starting: nothing typed yet.
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(host.log.written().is_empty());
    host.output(b"ready\r\n> ");
    a.wait_status(AgentStatus::Working).await;
    assert_eq!(host.log.written(), b"hello\r");
    a.send(AgentCommand::Stop { force: false }).await;
    a.exited().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn dropping_the_handle_stops_the_agent() {
    let host = Arc::new(ScriptHost::default());
    let Running {
        handle, mut events, ..
    } = launch(host.clone(), PresetId::Generic, "/bin/fake", &[]);
    drop(handle);
    let deadline = tokio::time::Instant::now() + STEP;
    loop {
        let ev = tokio::time::timeout_at(deadline, events.recv())
            .await
            .expect("exit in time")
            .expect("events open");
        if let AgentEvent::Exited(info) = ev {
            assert!(info.stopped);
            break;
        }
    }
    assert!(*host.log.closed.lock().unwrap());
}

// ------------------------------------------------------- first prompt --

fn attention_titles(a: &Running) -> Vec<String> {
    a.seen
        .iter()
        .filter_map(|e| match e {
            AgentEvent::AttentionRequested { title, .. } => Some(title.clone()),
            _ => None,
        })
        .collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn first_prompt_is_typed_after_output_and_quiet() {
    let host = Arc::new(ScriptHost::default());
    let mut a = launch_with(
        host.clone(),
        PresetId::Generic,
        "/bin/fake",
        &[],
        Some("fix the build"),
        1024,
    );
    host.output(b"welcome\r\n> ");
    a.wait_status(AgentStatus::Working).await;
    assert_eq!(host.log.written(), b"fix the build\r");
    assert!(host.args.lock().unwrap().is_empty(), "not an argument");
    assert!(attention_titles(&a).is_empty());
    a.send(AgentCommand::Stop { force: true }).await;
    a.exited().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn first_prompt_is_dropped_when_the_terminal_shows_nothing() {
    let host = Arc::new(ScriptHost::default());
    let mut a = launch_with(
        host.clone(),
        PresetId::CodexCli,
        "/bin/fake",
        &[],
        Some("fix the build"),
        1024,
    );
    let ev = a
        .wait_for("attention", |e| {
            matches!(e, AgentEvent::AttentionRequested { .. })
        })
        .await;
    let AgentEvent::AttentionRequested { title, excerpt } = ev else {
        unreachable!()
    };
    assert_eq!(title, "Prompt not sent");
    assert!(excerpt.contains("fix the build"), "{excerpt}");
    assert_eq!(a.statuses().last(), Some(&AgentStatus::Idle));
    // Output later on does not resurrect it.
    host.output(b"> ");
    tokio::time::sleep(Duration::from_millis(1200)).await;
    assert!(host.log.written().is_empty(), "{:?}", host.log.written());
    a.send(AgentCommand::Stop { force: true }).await;
    a.exited().await;
    assert!(
        a.seen
            .iter()
            .any(|e| matches!(e, AgentEvent::AttentionCleared)),
        "cleared at exit"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn first_prompt_is_never_typed_into_a_dialog() {
    for (preset, screen) in [
        (
            PresetId::Generic,
            &b"setting up\r\nOverwrite config? (y/n) "[..],
        ),
        (PresetId::Aider, b"Add file to the chat? (Y)es/(N)o [Yes]: "),
        (
            PresetId::ClaudeCli,
            include_bytes!("fixtures/pty/claude-approval.ansi"),
        ),
    ] {
        let host = Arc::new(ScriptHost::default());
        // One word: Claude Code would not get it as an argument either.
        let mut a = launch_with(host.clone(), preset, "/bin/fake", &[], Some("y"), 1024);
        host.output(screen);
        a.wait_status(AgentStatus::WaitingApproval).await;
        let titles = attention_titles(&a);
        assert_eq!(titles.len(), 1, "{preset:?}: one item, {titles:?}");
        assert!(titles[0].starts_with("Prompt not sent: "), "{titles:?}");
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert!(host.log.written().is_empty(), "{preset:?}");
        assert!(host.args.lock().unwrap().is_empty(), "{preset:?}");
        a.send(AgentCommand::Stop { force: true }).await;
        a.exited().await;
        assert!(host.log.written().is_empty(), "{preset:?}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn first_prompt_is_not_typed_into_an_input_prompt() {
    let host = Arc::new(ScriptHost::default());
    let mut a = launch_with(
        host.clone(),
        PresetId::Generic,
        "/bin/fake",
        &[],
        Some("hunter2 is not my password"),
        1024,
    );
    host.output(b"Password: ");
    a.wait_status(AgentStatus::WaitingInput).await;
    assert_eq!(attention_titles(&a), ["Prompt not sent"]);
    assert!(host.log.written().is_empty());
    a.send(AgentCommand::Stop { force: true }).await;
    a.exited().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn claude_cli_gets_the_first_prompt_as_an_argument() {
    let host = Arc::new(ScriptHost::default());
    let mut a = launch_with(
        host.clone(),
        PresetId::ClaudeCli,
        "/bin/fake",
        &["--model", "x"],
        Some("-p fix the build"),
        1024,
    );
    let ev = a
        .wait_for("user message", |e| matches!(e, AgentEvent::Update(_)))
        .await;
    assert_eq!(
        ev,
        AgentEvent::Update(AgentUpdate::UserMessage {
            text: "-p fix the build".to_owned()
        })
    );
    assert_eq!(
        *host.args.lock().unwrap(),
        ["--model", "x", "--", "-p fix the build"]
    );
    host.output(b"working on it\r\n");
    a.wait_status(AgentStatus::Idle).await;
    assert!(host.log.written().is_empty(), "nothing typed");
    a.send(AgentCommand::Stop { force: true }).await;
    a.exited().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn prompt_during_a_dialog_is_dropped() {
    let host = Arc::new(ScriptHost::default());
    let mut a = launch(host.clone(), PresetId::Generic, "/bin/fake", &[]);
    host.output(b"Delete 3 files? (y/n) ");
    a.wait_status(AgentStatus::WaitingApproval).await;
    a.send(AgentCommand::Prompt("y".to_owned())).await;
    a.wait_for("retitled attention", |e| {
        matches!(e, AgentEvent::AttentionRequested { title, .. }
            if title == "Prompt not sent: Delete 3 files? (y/n)")
    })
    .await;
    assert!(host.log.written().is_empty());
    a.send(AgentCommand::Stop { force: true }).await;
    a.exited().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn commands_are_served_while_the_event_channel_is_full() {
    let host = Arc::new(ScriptHost::default());
    // Room for one event, and nobody reads them.
    let mut a = launch_with(host.clone(), PresetId::Generic, "/bin/fake", &[], None, 1);
    for i in 0..20 {
        host.output(format!("line {i}\r\n").as_bytes());
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
    // More commands than the command queue holds: each send only returns
    // once the actor has taken an earlier one.
    for _ in 0..100 {
        tokio::time::timeout(STEP, a.handle.cmd.send(AgentCommand::Cancel))
            .await
            .expect("actor keeps taking commands")
            .unwrap();
    }
    tokio::time::timeout(STEP, a.handle.cmd.send(AgentCommand::Stop { force: true }))
        .await
        .expect("stop accepted")
        .unwrap();
    let deadline = tokio::time::Instant::now() + STEP;
    while host.log.written().len() < 100 || !*host.log.closed.lock().unwrap() {
        assert!(tokio::time::Instant::now() < deadline, "commands applied");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(host.log.written(), vec![3u8; 100]);
    // Every event still arrives, in order, ending with Exited.
    let info = a.exited().await;
    assert!(info.stopped);
    assert_eq!(
        a.seen.first(),
        Some(&AgentEvent::Status(AgentStatus::Starting, None))
    );
}
