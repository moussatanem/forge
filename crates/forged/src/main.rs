//! `forged`: The Forge daemon: owns PTYs, terminal state, agents, git, storage and policy.
//!
//! Environment:
//! - `FORGE_RUNTIME_DIR`: directory for the socket, token and lock (tests, dev).
//! - `FORGE_DATA_DIR`: directory for logs and UI state.
//! - `FORGE_LOG`: log filter, e.g. `info` or `forged=debug,info` (default `info`).
//! - `FORGE_LOG_STDERR=1`: also log to stderr (always on in debug builds).
//! - `FORGE_FAKE_AGENT_BIN`: path of the Demo agent binary (default: next to
//!   this executable). Debug builds only.
//! - `FORGE_FAKE_AGENT_ARGS`: extra arguments for the Demo agent (tests).
//!   Debug builds only.
//! - `FORGE_HARNESS_PATH`: PATH searched for harnesses instead of `PATH`, so
//!   tests and the e2e never find or probe a real harness. Debug builds only.
//! - `FORGE_EXIT_ON_STDIN_EOF=1`: shut down when stdin reaches end of file, so
//!   a parent that keeps a pipe on our stdin takes the daemon down with it even
//!   when it dies without cleaning up (test harnesses).
//!
//! On success one JSON line (`DaemonReady`) is printed to stdout.

mod agent_mgr;
mod agent_pty;
mod conn;
mod inbox;
mod limits;
mod paths;
mod recorder_svc;
mod server;
mod session_mgr;
mod sys;
mod ui_state;
mod workspace;

use std::io::Write;
use std::process::ExitCode;

use forge_protocol::PROTOCOL_VERSION;
use forge_protocol::system::DaemonReady;
use tracing_subscriber::filter::Targets;
use tracing_subscriber::layer::SubscriberExt;
use tracing_subscriber::util::SubscriberInitExt;
use tracing_subscriber::{Layer, fmt};

pub(crate) const VERSION: &str = env!("CARGO_PKG_VERSION");
const BIN_NAME: &str = "forged";

/// Outcome of parsing the command line.
#[derive(Debug, PartialEq, Eq)]
enum Command {
    Version,
    Help,
    Run,
    Unknown(String),
}

fn parse_args<I: IntoIterator<Item = String>>(args: I) -> Command {
    match args.into_iter().next().as_deref() {
        None => Command::Run,
        Some("--version" | "-V") => Command::Version,
        Some("--help" | "-h") => Command::Help,
        Some(other) => Command::Unknown(other.to_owned()),
    }
}

const HELP: &str = "\
Usage: forged [--version | --help]

Runs the Forge daemon in the foreground.

Environment:
  FORGE_RUNTIME_DIR   socket/token/lock directory (default: per-user runtime dir)
  FORGE_DATA_DIR      logs and UI state (default: per-user data dir, or
                      $FORGE_RUNTIME_DIR/data when FORGE_RUNTIME_DIR is set)
  FORGE_LOG           log filter, e.g. info or forged=debug (default: info)
  FORGE_LOG_STDERR=1  also log to stderr (always on in debug builds)";

fn main() -> ExitCode {
    // Before anything else (logging, tokio, threads): drop descriptors leaked
    // by the parent process.
    sys::close_inherited_fds();
    match parse_args(std::env::args().skip(1)) {
        Command::Version => {
            println!("{BIN_NAME} {VERSION}");
            ExitCode::SUCCESS
        }
        Command::Help => {
            println!("{BIN_NAME} {VERSION}\n\n{HELP}");
            ExitCode::SUCCESS
        }
        Command::Run => match run() {
            Ok(()) => ExitCode::SUCCESS,
            Err(e) => {
                eprintln!("{BIN_NAME}: {e}");
                ExitCode::FAILURE
            }
        },
        Command::Unknown(arg) => {
            eprintln!("{BIN_NAME}: unknown argument '{arg}' (try --help)");
            ExitCode::from(2)
        }
    }
}

type BoxError = Box<dyn std::error::Error + Send + Sync>;

fn init_logging(
    log_dir: &std::path::Path,
) -> Result<tracing_appender::non_blocking::WorkerGuard, BoxError> {
    paths::ensure_private_dir(log_dir)?;
    let filter: Targets = std::env::var("FORGE_LOG")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or_else(|| Targets::new().with_default(tracing::Level::INFO));
    let (file_writer, guard) =
        tracing_appender::non_blocking(tracing_appender::rolling::never(log_dir, "forged.log"));
    let to_stderr =
        cfg!(debug_assertions) || std::env::var_os("FORGE_LOG_STDERR").is_some_and(|v| v == "1");
    let stderr = to_stderr.then(|| {
        fmt::layer()
            .with_writer(std::io::stderr)
            .with_filter(filter.clone())
    });
    tracing_subscriber::registry()
        .with(
            fmt::layer()
                .with_ansi(false)
                .with_writer(file_writer)
                .with_filter(filter),
        )
        .with(stderr)
        .try_init()?;
    Ok(guard)
}

/// Resolves once stdin reaches end of file (or fails). Read on a plain thread
/// (stdin reads block); the thread ends with the process.
async fn stdin_eof() {
    let (tx, rx) = tokio::sync::oneshot::channel::<()>();
    let spawned = std::thread::Builder::new()
        .name("stdin-eof".to_owned())
        .spawn(move || {
            let mut sink = [0u8; 1024];
            let mut stdin = std::io::stdin().lock();
            while matches!(std::io::Read::read(&mut stdin, &mut sink), Ok(n) if n > 0) {}
            let _ = tx.send(());
        });
    if let Err(e) = spawned {
        tracing::warn!(error = %e, "cannot watch stdin; running until signalled");
        return std::future::pending().await;
    }
    // Err: the thread is gone without sending, which also means stdin ended.
    let _ = rx.await;
    tracing::info!("stdin closed");
}

async fn shutdown_signal() {
    use tokio::signal::unix::{SignalKind, signal};
    let (Ok(mut term), Ok(mut int)) = (
        signal(SignalKind::terminate()),
        signal(SignalKind::interrupt()),
    ) else {
        tracing::warn!("cannot install signal handlers; running until killed");
        return std::future::pending().await;
    };
    let on_eof = std::env::var_os("FORGE_EXIT_ON_STDIN_EOF").is_some_and(|v| v == "1");
    let eof = async {
        if on_eof {
            stdin_eof().await;
        } else {
            std::future::pending::<()>().await;
        }
    };
    tokio::select! {
        _ = term.recv() => {}
        _ = int.recv() => {}
        () = eof => {}
    }
}

fn run() -> Result<(), BoxError> {
    let paths = paths::Paths::resolve(&paths::Inputs::from_env())?;
    // Vet a user-supplied data dir before the log dir is created inside it.
    paths::prepare_dir(&paths.data_dir, paths.data_dir_from_user)
        .map_err(|e| format!("data dir: {e}"))?;
    let _guard = init_logging(&paths.log_dir)?;
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    rt.block_on(async move {
        let server = server::Server::start(paths).await?;
        let ready = DaemonReady {
            event: "ready".to_owned(),
            socket_path: server.paths.socket.display().to_string(),
            token_path: server.paths.token.display().to_string(),
            pid: std::process::id(),
            protocol_version: PROTOCOL_VERSION,
            daemon_version: VERSION.to_owned(),
        };
        tracing::info!(socket = %ready.socket_path, data = %server.paths.data_dir.display(), "forged listening");
        let mut stdout = std::io::stdout().lock();
        writeln!(stdout, "{}", serde_json::to_string(&ready)?)?;
        stdout.flush()?;
        drop(stdout);
        server.run(shutdown_signal()).await;
        Ok::<(), BoxError>(())
    })?;
    // Don't wait for blocking PTY threads (they end when their sessions do).
    rt.shutdown_background();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(args: &[&str]) -> Command {
        parse_args(args.iter().map(|s| (*s).to_owned()))
    }

    #[test]
    fn parses_flags() {
        assert_eq!(parse(&[]), Command::Run);
        assert_eq!(parse(&["--version"]), Command::Version);
        assert_eq!(parse(&["-V"]), Command::Version);
        assert_eq!(parse(&["--help"]), Command::Help);
        assert_eq!(parse(&["--bogus"]), Command::Unknown("--bogus".to_owned()));
    }
}
