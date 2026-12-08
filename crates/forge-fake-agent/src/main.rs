//! `forge-fake-agent`: a scripted ACP agent.
//!
//! Used by the test suites and shipped as the user-facing "Demo agent". It
//! never calls a model, never opens a network connection and only writes
//! inside the canonical cwd of its session.
//!
//! ```text
//! forge-fake-agent [--scenario NAME] [--speed FACTOR] [--persona default|alt]
//! ```
//!
//! Scenarios: demo (default), permission, cancel, error, slow, multi-turn,
//! long. A prompt that is exactly a scenario name, or contains `#name`,
//! overrides `--scenario` for that turn (the last `#name` wins). `--speed 0`
//! makes output instant and deterministic; the default (1) is paced for
//! humans.
//!
//! `long` (`#long steps=N`, default 20) makes N numbered edits: per step a
//! thought, an edit tool call that creates `forge-long/step-NN.txt` and
//! appends a line to `forge-long/log.md` (both reported as diffs), and a
//! message, with a fixed 200 ms pause per step even at speed 0. Numbering
//! continues after the highest step file already in `forge-long/`.
//!
//! `--persona alt` writes `alt-NN.txt`, prefixes log lines with `alt:`, and
//! answers its first prompt with that prompt's first line and the step
//! count it names (for fork primer tests).

mod guard;
mod runner;
mod scenario;
mod server;

use std::process::ExitCode;

use scenario::{Persona, Scenario};
use server::Options;

const USAGE: &str = "usage: forge-fake-agent [--scenario demo|permission|cancel|error|slow|multi-turn|long] [--speed FACTOR] [--persona default|alt]";

fn parse_args(args: impl IntoIterator<Item = String>) -> Result<Options, String> {
    let mut opts = Options {
        scenario: Scenario::Demo,
        speed: 1.0,
        persona: Persona::Default,
    };
    let mut it = args.into_iter();
    while let Some(arg) = it.next() {
        let (key, inline) = match arg.split_once('=') {
            Some((k, v)) => (k.to_owned(), Some(v.to_owned())),
            None => (arg, None),
        };
        let mut value = |name: &str| {
            inline
                .clone()
                .or_else(|| it.next())
                .ok_or_else(|| format!("{name} needs a value"))
        };
        match key.as_str() {
            "--scenario" => {
                let v = value("--scenario")?;
                opts.scenario =
                    Scenario::parse(&v).ok_or_else(|| format!("unknown scenario: {v}"))?;
            }
            "--speed" => {
                let v = value("--speed")?;
                let s: f64 = v.parse().map_err(|_| format!("bad --speed: {v}"))?;
                if !s.is_finite() || s < 0.0 {
                    return Err(format!("bad --speed: {v}"));
                }
                opts.speed = s;
            }
            "--persona" => {
                let v = value("--persona")?;
                opts.persona = Persona::parse(&v).ok_or_else(|| format!("unknown persona: {v}"))?;
            }
            "-h" | "--help" => return Err(USAGE.to_owned()),
            other => return Err(format!("unknown argument: {other}\n{USAGE}")),
        }
    }
    Ok(opts)
}

fn main() -> ExitCode {
    let opts = match parse_args(std::env::args().skip(1)) {
        Ok(o) => o,
        Err(msg) => {
            eprintln!("{msg}");
            return ExitCode::from(2);
        }
    };
    eprintln!(
        "forge-fake-agent: ready (scenario={}, speed={}, persona={})",
        opts.scenario.name(),
        opts.speed,
        opts.persona.name()
    );
    let rt = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(e) => {
            eprintln!("forge-fake-agent: cannot start runtime: {e}");
            return ExitCode::FAILURE;
        }
    };
    let result = rt.block_on(server::serve(opts));
    // Do not wait for the blocking stdin reader thread on shutdown.
    rt.shutdown_background();
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("forge-fake-agent: {e}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(s: &[&str]) -> Vec<String> {
        s.iter().map(|a| (*a).to_owned()).collect()
    }

    #[test]
    fn defaults() {
        let o = parse_args(args(&[])).unwrap();
        assert_eq!(o.scenario, Scenario::Demo);
        assert_eq!(o.persona, Persona::Default);
        assert!((o.speed - 1.0).abs() < f64::EPSILON);
    }

    #[test]
    fn scenario_and_speed() {
        let o = parse_args(args(&["--scenario", "cancel", "--speed=0"])).unwrap();
        assert_eq!(o.scenario, Scenario::Cancel);
        assert!(o.speed.abs() < f64::EPSILON);
        let o = parse_args(args(&["--scenario=multi-turn", "--speed", "0.5"])).unwrap();
        assert_eq!(o.scenario, Scenario::MultiTurn);
        let o = parse_args(args(&["--persona", "alt", "--scenario=long"])).unwrap();
        assert_eq!(o.persona, Persona::Alt);
        assert_eq!(o.scenario, Scenario::Long);
    }

    #[test]
    fn rejects_bad_input() {
        assert!(parse_args(args(&["--scenario", "nope"])).is_err());
        assert!(parse_args(args(&["--speed", "-1"])).is_err());
        assert!(parse_args(args(&["--speed", "NaN"])).is_err());
        assert!(parse_args(args(&["--speed"])).is_err());
        assert!(parse_args(args(&["--bogus"])).is_err());
        assert!(parse_args(args(&["--persona", "nope"])).is_err());
    }
}
