//! ACP agent side: session bookkeeping and request handlers.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};

use agent_client_protocol::v1::ConnectionTo;
use agent_client_protocol::v1::schema::{
    AgentCapabilities, CancelNotification, ContentBlock, Implementation, InitializeRequest,
    InitializeResponse, NewSessionRequest, NewSessionResponse, PromptRequest, PromptResponse,
    RequestPermissionOutcome, RequestPermissionRequest, SessionNotification, SessionUpdate,
};
use agent_client_protocol::{Agent, ByteStreams, Client, Error};
use tokio_util::compat::{TokioAsyncReadCompatExt, TokioAsyncWriteCompatExt};
use tokio_util::sync::CancellationToken;

use crate::guard;
use crate::runner::{Peer, TurnEnd, TurnEnv, run_turn};
use crate::scenario::{LONG_DIR, Persona, Scenario, TurnCtx, long_next_index, plan_turn};

/// Command-line options.
#[derive(Debug, Clone)]
pub(crate) struct Options {
    /// Scenario used when the prompt does not pick one.
    pub(crate) scenario: Scenario,
    /// Delay multiplier; 0 means instant and deterministic.
    pub(crate) speed: f64,
    /// Who the agent pretends to be.
    pub(crate) persona: Persona,
}

#[derive(Debug)]
struct Session {
    root: PathBuf,
    history: Vec<String>,
    active: Option<CancellationToken>,
}

#[derive(Debug, Default)]
struct State {
    next_id: u64,
    sessions: HashMap<String, Session>,
}

type Shared = Arc<Mutex<State>>;

fn lock(s: &Shared) -> std::sync::MutexGuard<'_, State> {
    s.lock().unwrap_or_else(PoisonError::into_inner)
}

fn invalid(msg: impl Into<String>) -> Error {
    Error::invalid_params().data(serde_json::Value::String(msg.into()))
}

/// The connection, used by the runner to talk to the client.
struct CxPeer {
    cx: ConnectionTo<Client>,
    session_id: String,
}

impl Peer for CxPeer {
    fn update(&self, update: SessionUpdate) -> Result<(), Error> {
        self.cx
            .send_notification(SessionNotification::new(self.session_id.clone(), update))
    }

    async fn ask(&self, req: RequestPermissionRequest) -> Result<RequestPermissionOutcome, Error> {
        Ok(self.cx.send_request(req).block_task().await?.outcome)
    }
}

/// Next long-scenario step number for a session rooted at `root`: one past
/// the highest step file in [`LONG_DIR`] (1 when there is none or the
/// directory cannot be read safely).
fn long_next(root: &std::path::Path) -> u32 {
    let Ok(dir) = guard::resolve_inside(root, LONG_DIR) else {
        return 1;
    };
    let Ok(entries) = std::fs::read_dir(dir) else {
        return 1;
    };
    long_next_index(
        entries
            .filter_map(Result::ok)
            .map(|e| e.file_name().to_string_lossy().into_owned()),
    )
}

fn prompt_text(blocks: &[ContentBlock]) -> String {
    blocks
        .iter()
        .filter_map(|b| match b {
            ContentBlock::Text(t) => Some(t.text.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Serves ACP on stdin/stdout until the client closes stdin.
pub(crate) async fn serve(opts: Options) -> Result<(), Error> {
    let state: Shared = Arc::default();
    let transport = ByteStreams::new(
        tokio::io::stdout().compat_write(),
        tokio::io::stdin().compat(),
    );
    let st_new = state.clone();
    let st_prompt = state.clone();
    let st_cancel = state;
    Agent
        .v1()
        .name("forge-fake-agent")
        .on_receive_request(
            async move |req: InitializeRequest, responder, _cx| {
                responder.respond(
                    InitializeResponse::new(req.protocol_version)
                        .agent_capabilities(AgentCapabilities::new())
                        .agent_info(Implementation::new(
                            "forge-fake-agent",
                            env!("CARGO_PKG_VERSION"),
                        )),
                )
            },
            agent_client_protocol::on_receive_request!(),
        )
        .on_receive_request(
            async move |req: NewSessionRequest, responder, _cx| {
                let root = match guard::canonical_root(&req.cwd) {
                    Ok(r) => r,
                    Err(e) => return responder.respond_with_error(invalid(e.to_string())),
                };
                let id = {
                    let mut st = lock(&st_new);
                    st.next_id += 1;
                    let id = format!("fake-session-{}", st.next_id);
                    st.sessions.insert(
                        id.clone(),
                        Session {
                            root,
                            history: Vec::new(),
                            active: None,
                        },
                    );
                    id
                };
                responder.respond(NewSessionResponse::new(id))
            },
            agent_client_protocol::on_receive_request!(),
        )
        .on_receive_request(
            async move |req: PromptRequest, responder, cx: ConnectionTo<Client>| {
                let session_id = req.session_id.0.to_string();
                let prompt = prompt_text(&req.prompt);
                let cancel = CancellationToken::new();
                // Plan the turn under the lock, run it outside the dispatch loop.
                let planned = {
                    let mut st = lock(&st_prompt);
                    match st.sessions.get_mut(&session_id) {
                        None => Err(invalid("unknown session")),
                        Some(s) if s.active.is_some() => Err(invalid("a turn is already running")),
                        Some(s) => {
                            let selected = Scenario::from_prompt(&prompt);
                            let turn = u32::try_from(s.history.len() + 1).unwrap_or(u32::MAX);
                            // Only the long scenario looks at the disk; a
                            // small directory listing under the lock is fine.
                            let long = selected.unwrap_or(opts.scenario) == Scenario::Long;
                            let steps = plan_turn(
                                selected,
                                opts.scenario,
                                TurnCtx {
                                    turn,
                                    prompt: &prompt,
                                    history: &s.history,
                                    persona: opts.persona,
                                    long_next: if long { long_next(&s.root) } else { 1 },
                                },
                            );
                            s.history.push(prompt.clone());
                            s.active = Some(cancel.clone());
                            Ok((steps, s.root.clone()))
                        }
                    }
                };
                let (steps, root) = match planned {
                    Ok(p) => p,
                    Err(e) => return responder.respond_with_error(e),
                };
                let env = TurnEnv {
                    session_id: session_id.clone(),
                    root,
                    speed: opts.speed,
                };
                let st = st_prompt.clone();
                let peer = CxPeer {
                    cx: cx.clone(),
                    session_id: session_id.clone(),
                };
                cx.spawn(async move {
                    let end = run_turn(&peer, &env, steps, &cancel).await;
                    if let Some(s) = lock(&st).sessions.get_mut(&session_id) {
                        s.active = None;
                    }
                    match end {
                        Ok(TurnEnd::Stop(reason)) => responder.respond(PromptResponse::new(reason)),
                        Ok(TurnEnd::Crash { code, message }) => {
                            eprintln!("{message}");
                            std::process::exit(code);
                        }
                        Err(e) => responder.respond_with_error(e),
                    }
                })
            },
            agent_client_protocol::on_receive_request!(),
        )
        .on_receive_notification(
            async move |n: CancelNotification, _cx| {
                let st = lock(&st_cancel);
                if let Some(token) = st
                    .sessions
                    .get(n.session_id.0.as_ref())
                    .and_then(|s| s.active.as_ref())
                {
                    token.cancel();
                }
                Ok(())
            },
            agent_client_protocol::on_receive_notification!(),
        )
        .connect_to(transport)
        .await
}
