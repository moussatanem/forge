//! `forged`: The Forge daemon: owns PTYs, terminal state, agents, git, storage and policy.

use std::process::ExitCode;

const VERSION: &str = env!("CARGO_PKG_VERSION");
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

fn main() -> ExitCode {
    match parse_args(std::env::args().skip(1)) {
        Command::Version => {
            println!("{BIN_NAME} {VERSION}");
            ExitCode::SUCCESS
        }
        Command::Help => {
            println!("{BIN_NAME} {VERSION}\n\nUsage: {BIN_NAME} [--version | --help]");
            ExitCode::SUCCESS
        }
        // Skeleton: nothing to run yet.
        Command::Run => ExitCode::SUCCESS,
        Command::Unknown(arg) => {
            eprintln!("{BIN_NAME}: unknown argument '{arg}' (try --help)");
            ExitCode::from(2)
        }
    }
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
