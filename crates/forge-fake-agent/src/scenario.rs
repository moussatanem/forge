//! Scenario scripts: pure data describing what one prompt turn does.
//!
//! A script is a list of [`Step`]s. The runner (`runner.rs`) turns them into
//! ACP traffic. Keeping the scripts as data lets the unit tests check their
//! shape without any I/O.

use agent_client_protocol::v1::schema::{PlanEntryStatus, ToolCallStatus, ToolKind};

/// A scripted behaviour the fake agent can play for a prompt turn.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Scenario {
    /// The full demo: plan, streaming, read, edit with diff, permission, usage.
    Demo,
    /// A single permission request, then a report of the outcome.
    Permission,
    /// A long-running tool call that waits for `session/cancel`.
    Cancel,
    /// Streams a little, then exits the process with a non-zero code.
    Error,
    /// Streams many chunks slowly.
    Slow,
    /// Echoes each prompt and remembers earlier turns of the session.
    MultiTurn,
    /// Many small numbered edits under [`LONG_DIR`] (`steps=N`, default
    /// [`LONG_DEFAULT_STEPS`]); used by the flight recorder tests.
    Long,
}

impl Scenario {
    /// Every scenario, in documentation order.
    pub(crate) const ALL: [Scenario; 7] = [
        Scenario::Demo,
        Scenario::Permission,
        Scenario::Cancel,
        Scenario::Error,
        Scenario::Slow,
        Scenario::MultiTurn,
        Scenario::Long,
    ];

    /// Canonical name, as accepted by `--scenario` and prompt keywords.
    pub(crate) fn name(self) -> &'static str {
        match self {
            Scenario::Demo => "demo",
            Scenario::Permission => "permission",
            Scenario::Cancel => "cancel",
            Scenario::Error => "error",
            Scenario::Slow => "slow",
            Scenario::MultiTurn => "multi-turn",
            Scenario::Long => "long",
        }
    }

    /// Parses a scenario name. Accepts `multi-turn`, `multi_turn` and `multiturn`.
    pub(crate) fn parse(s: &str) -> Option<Scenario> {
        let norm: String = s
            .trim()
            .to_ascii_lowercase()
            .chars()
            .filter(|c| *c != '-' && *c != '_')
            .collect();
        Scenario::ALL
            .into_iter()
            .find(|sc| sc.name().replace('-', "") == norm)
    }

    /// Picks a scenario from a prompt.
    ///
    /// A prompt selects a scenario when it is exactly a scenario name
    /// (`cancel`) or contains a `#name` token (`please #cancel this`). Plain
    /// words inside a sentence do not count, so "fix the error" typed at the
    /// Demo agent does not crash it. With several tokens the **last** one
    /// wins: a fork primer may quote earlier prompts, and the instruction
    /// that follows it is what counts.
    pub(crate) fn from_prompt(prompt: &str) -> Option<Scenario> {
        if let Some(sc) = Scenario::parse(prompt)
            && !prompt.trim().contains(char::is_whitespace)
        {
            return Some(sc);
        }
        prompt
            .split_whitespace()
            .filter_map(|tok| tok.strip_prefix('#'))
            .map(|tok| tok.trim_end_matches(|c: char| c.is_ascii_punctuation() && c != '-'))
            .filter_map(Scenario::parse)
            .next_back()
    }
}

/// Who the fake agent pretends to be (`--persona`). Only changes file names,
/// log prefixes and the first reply, so tests can tell two agents apart.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum Persona {
    /// The Demo agent.
    #[default]
    Default,
    /// A second agent (`demo-alt`): writes `alt-NN.txt`, prefixes log lines
    /// with `alt:` and echoes the primer of its first prompt.
    Alt,
}

impl Persona {
    /// Canonical name, as accepted by `--persona`.
    pub(crate) fn name(self) -> &'static str {
        match self {
            Persona::Default => "default",
            Persona::Alt => "alt",
        }
    }

    /// Parses a persona name.
    pub(crate) fn parse(s: &str) -> Option<Persona> {
        match s.trim().to_ascii_lowercase().as_str() {
            "default" | "demo" => Some(Persona::Default),
            "alt" => Some(Persona::Alt),
            _ => None,
        }
    }

    /// File name prefix of the long scenario's step files.
    fn file_prefix(self) -> &'static str {
        match self {
            Persona::Default => LONG_STEP_PREFIX,
            Persona::Alt => LONG_ALT_PREFIX,
        }
    }

    /// Prefix of the long scenario's log lines.
    fn log_prefix(self) -> &'static str {
        match self {
            Persona::Default => "",
            Persona::Alt => "alt: ",
        }
    }
}

/// One plan entry as the script describes it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PlanItem {
    pub(crate) content: &'static str,
    pub(crate) status: PlanEntryStatus,
}

/// One step of a scripted turn.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Step {
    /// Wait `ms` milliseconds times the speed factor (skipped at speed 0).
    Pause(u64),
    /// Send the whole plan (ACP plans replace the previous one).
    Plan(Vec<PlanItem>),
    /// Stream one agent message chunk.
    Chunk(String),
    /// Stream one thought chunk.
    Thought(String),
    /// Wait `ms` milliseconds whatever the speed factor, even at speed 0
    /// (the long scenario's per-step floor).
    Floor(u64),
    /// Announce a tool call in progress.
    ToolStart {
        id: String,
        title: String,
        kind: ToolKind,
        /// Paths relative to the session cwd.
        locations: Vec<String>,
    },
    /// Finish a tool call with a status and optional text output.
    ToolDone {
        id: &'static str,
        status: ToolCallStatus,
        text: Option<String>,
    },
    /// Read a file inside the cwd and report its size on tool call `id`.
    ReadFile { id: &'static str, rel: &'static str },
    /// Write a file inside the cwd and report a diff on tool call `id`.
    WriteFile {
        id: &'static str,
        rel: &'static str,
        content: String,
    },
    /// One long-scenario edit on tool call `id`: create `rel` (never
    /// overwriting), append `log_line` to `log_rel`, then report both diffs.
    LongWrite {
        id: String,
        rel: String,
        content: String,
        log_rel: String,
        log_line: String,
    },
    /// Ask the client for permission to run `command`, then play one branch.
    Ask {
        id: &'static str,
        title: String,
        kind: ToolKind,
        command: &'static str,
        on_allow: Vec<Step>,
        on_reject: Vec<Step>,
    },
    /// Report context usage (and a zero cost: the fake agent is free).
    Usage { used: u64, size: u64 },
    /// Block until `session/cancel` or `max_ms` (not scaled by speed).
    WaitForCancel { max_ms: u64 },
    /// Print `message` to stderr and exit the process with `code`.
    Crash { code: i32, message: &'static str },
}

/// What the script knows about the turn it is planning.
#[derive(Debug, Clone, Copy)]
pub(crate) struct TurnCtx<'a> {
    /// 1-based turn number within the session.
    pub(crate) turn: u32,
    /// The prompt text of this turn.
    pub(crate) prompt: &'a str,
    /// Prompts of earlier turns, oldest first.
    pub(crate) history: &'a [String],
    /// Persona of the process.
    pub(crate) persona: Persona,
    /// Number of the first long-scenario step of this turn (one past the
    /// highest step file already in [`LONG_DIR`]).
    pub(crate) long_next: u32,
}

/// Directory (relative to the session cwd) the long scenario writes in.
pub(crate) const LONG_DIR: &str = "forge-long";
/// Log file the long scenario appends one line per step to.
pub(crate) const LONG_LOG: &str = "forge-long/log.md";
/// Steps of the long scenario when the prompt has no `steps=N`.
pub(crate) const LONG_DEFAULT_STEPS: u32 = 20;
/// Upper bound for `steps=N`.
pub(crate) const LONG_MAX_STEPS: u32 = 500;
/// Fixed pause per long step, applied even at speed 0, so every step has
/// its own distinct time and a recorder sees them one by one.
pub(crate) const LONG_FLOOR_MS: u64 = 200;
const LONG_STEP_PREFIX: &str = "step-";
const LONG_ALT_PREFIX: &str = "alt-";

/// `steps=N` from a prompt (last occurrence wins), clamped to
/// `1..=LONG_MAX_STEPS`; [`LONG_DEFAULT_STEPS`] when absent or invalid.
pub(crate) fn long_steps(prompt: &str) -> u32 {
    prompt
        .split_whitespace()
        .filter_map(|tok| tok.strip_prefix("steps="))
        .filter_map(|v| {
            v.trim_end_matches(|c: char| c.is_ascii_punctuation())
                .parse::<u32>()
                .ok()
        })
        .next_back()
        .map_or(LONG_DEFAULT_STEPS, |n| n.clamp(1, LONG_MAX_STEPS))
}

/// Step number of a long-scenario file name (`step-07.txt`, `alt-12.txt`),
/// whatever the persona that wrote it.
pub(crate) fn long_file_number(name: &str) -> Option<u32> {
    let rest = name
        .strip_prefix(LONG_STEP_PREFIX)
        .or_else(|| name.strip_prefix(LONG_ALT_PREFIX))?;
    let digits = rest.strip_suffix(".txt")?;
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    digits.parse().ok()
}

/// One past the highest step number among `names` (1 when there is none):
/// numbering continues from the files already present, so a rewound or
/// forked worktree picks up where its files say it is.
pub(crate) fn long_next_index<I, S>(names: I) -> u32
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    names
        .into_iter()
        .filter_map(|n| long_file_number(n.as_ref()))
        .max()
        .map_or(1, |n| n.saturating_add(1))
}

/// First step count in `text`: `step 8`, `Step #8`, `step-08`, `steps 8`
/// (ASCII case-insensitive).
pub(crate) fn step_count_in(text: &str) -> Option<u32> {
    let lower = text.to_ascii_lowercase();
    let mut rest = lower.as_str();
    while let Some(pos) = rest.find("step") {
        let after = &rest[pos + 4..];
        let after = after.strip_prefix('s').unwrap_or(after);
        let after = after.trim_start_matches([' ', '#', '-', ':']);
        let digits: String = after.chars().take_while(char::is_ascii_digit).collect();
        if let Ok(n) = digits.parse() {
            return Some(n);
        }
        rest = &rest[pos + 4..];
    }
    None
}

/// The reply of the `alt` persona to its first prompt: the first line of
/// the prompt (a fork primer) and the step count it names.
pub(crate) fn primer_echo(prompt: &str) -> String {
    let first = prompt
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or("");
    let step = step_count_in(first).or_else(|| step_count_in(prompt));
    let mut out = format!("Primer: {first}\n");
    match step {
        Some(n) => out.push_str(&format!("Resuming from step {n}.\n")),
        None => out.push_str("No step count in the primer.\n"),
    }
    out
}

/// The steps of the long scenario for `ctx`.
fn long_script(ctx: TurnCtx<'_>) -> Vec<Step> {
    let count = long_steps(ctx.prompt);
    let first = ctx.long_next.max(1);
    let mut s = Vec::new();
    for n in first..first.saturating_add(count) {
        let rel = format!("{LONG_DIR}/{}{n:02}.txt", ctx.persona.file_prefix());
        let id = format!("long-{n:02}");
        s.extend([
            Step::Thought(format!("Step {n:02}: record progress in {rel}.")),
            Step::Pause(100),
            Step::ToolStart {
                id: id.clone(),
                title: format!("Write {rel}"),
                kind: ToolKind::Edit,
                locations: vec![rel.clone(), LONG_LOG.to_owned()],
            },
            Step::Pause(100),
            Step::LongWrite {
                id,
                content: format!(
                    "Step {n:02} written by the Forge Demo agent (persona {}).\n",
                    ctx.persona.name()
                ),
                log_line: format!("{}step {n:02}: {rel}", ctx.persona.log_prefix()),
                rel,
                log_rel: LONG_LOG.to_owned(),
            },
            Step::Chunk(format!("Step {n:02} done.\n")),
            Step::Floor(LONG_FLOOR_MS),
        ]);
    }
    s
}

/// Builds the steps of one turn: the scenario the prompt selected (if any)
/// or `default`, plus the persona's extras. The `alt` persona answers its
/// first prompt with [`primer_echo`] and, unless that prompt selects a
/// scenario, does nothing else on that turn.
pub(crate) fn plan_turn(
    selected: Option<Scenario>,
    default: Scenario,
    ctx: TurnCtx<'_>,
) -> Vec<Step> {
    if ctx.persona == Persona::Alt && ctx.turn == 1 {
        let mut s = vec![Step::Chunk(primer_echo(ctx.prompt))];
        if let Some(sc) = selected {
            s.extend(script(sc, ctx));
        }
        return s;
    }
    script(selected.unwrap_or(default), ctx)
}

/// File the demo scenario writes in the session cwd.
pub(crate) const DEMO_FILE: &str = "DEMO.md";

/// Fixed content of [`DEMO_FILE`].
pub(crate) const DEMO_CONTENT: &str = "# Demo\n\n\
This file was written by the Forge Demo agent (`forge-fake-agent`).\n\
No model was called and nothing left this machine.\n\n\
- [x] plan\n- [x] read\n- [x] edit with diff\n- [ ] run tests (asks for permission)\n";

fn plan(statuses: [PlanEntryStatus; 3]) -> Step {
    let contents = ["Inspect the project", "Write DEMO.md", "Run the tests"];
    Step::Plan(
        contents
            .into_iter()
            .zip(statuses)
            .map(|(content, status)| PlanItem { content, status })
            .collect(),
    )
}

fn chunks(parts: &[&str], pause: u64) -> Vec<Step> {
    parts
        .iter()
        .flat_map(|p| [Step::Chunk((*p).to_owned()), Step::Pause(pause)])
        .collect()
}

/// Builds the steps for `scenario`.
pub(crate) fn script(scenario: Scenario, ctx: TurnCtx<'_>) -> Vec<Step> {
    use PlanEntryStatus::{Completed as Done, InProgress as Doing, Pending as Todo};
    match scenario {
        Scenario::Demo => {
            let mut s = vec![plan([Doing, Todo, Todo]), Step::Pause(300)];
            s.push(Step::Thought(
                "Look at the workspace before changing anything.".to_owned(),
            ));
            s.push(Step::Pause(200));
            s.extend(chunks(
                &[
                    "I'll take a quick look at the project, ",
                    "add a DEMO.md file, ",
                    "and then run the tests.\n",
                ],
                150,
            ));
            s.extend([
                Step::ToolStart {
                    id: "read-1".to_owned(),
                    title: "Read README.md".to_owned(),
                    kind: ToolKind::Read,
                    locations: vec!["README.md".to_owned()],
                },
                Step::Pause(400),
                Step::ReadFile {
                    id: "read-1",
                    rel: "README.md",
                },
                plan([Done, Doing, Todo]),
                Step::Pause(200),
                Step::ToolStart {
                    id: "edit-1".to_owned(),
                    title: format!("Write {DEMO_FILE}"),
                    kind: ToolKind::Edit,
                    locations: vec![DEMO_FILE.to_owned()],
                },
                Step::Pause(400),
                Step::WriteFile {
                    id: "edit-1",
                    rel: DEMO_FILE,
                    content: DEMO_CONTENT.to_owned(),
                },
                plan([Done, Done, Doing]),
                Step::Pause(200),
                Step::Ask {
                    id: "exec-1",
                    title: "Run `make test`".to_owned(),
                    kind: ToolKind::Execute,
                    command: "make test",
                    on_allow: vec![
                        Step::Pause(600),
                        Step::ToolDone {
                            id: "exec-1",
                            status: ToolCallStatus::Completed,
                            text: Some("make test (simulated): 12 passed, 0 failed".to_owned()),
                        },
                        Step::Chunk("All 12 tests passed (simulated).\n".to_owned()),
                    ],
                    on_reject: vec![
                        Step::ToolDone {
                            id: "exec-1",
                            status: ToolCallStatus::Failed,
                            text: Some("Permission rejected: `make test` was not run.".to_owned()),
                        },
                        Step::Chunk("Okay, I did not run the tests.\n".to_owned()),
                    ],
                },
                plan([Done, Done, Done]),
                Step::Usage {
                    used: 4_200,
                    size: 200_000,
                },
            ]);
            s
        }
        Scenario::Permission => vec![Step::Ask {
            id: "exec-1",
            title: "Run `echo hello`".to_owned(),
            kind: ToolKind::Execute,
            command: "echo hello",
            on_allow: vec![
                Step::ToolDone {
                    id: "exec-1",
                    status: ToolCallStatus::Completed,
                    text: Some("hello (simulated)".to_owned()),
                },
                Step::Chunk("Permission granted.\n".to_owned()),
            ],
            on_reject: vec![
                Step::ToolDone {
                    id: "exec-1",
                    status: ToolCallStatus::Failed,
                    text: Some("Permission rejected.".to_owned()),
                },
                Step::Chunk("Permission rejected.\n".to_owned()),
            ],
        }],
        Scenario::Cancel => vec![
            Step::Chunk("Starting a long task; cancel me.\n".to_owned()),
            Step::ToolStart {
                id: "long-1".to_owned(),
                title: "Long-running task".to_owned(),
                kind: ToolKind::Execute,
                locations: vec![],
            },
            Step::WaitForCancel { max_ms: 120_000 },
            Step::ToolDone {
                id: "long-1",
                status: ToolCallStatus::Completed,
                text: None,
            },
            Step::Chunk("Finished without being cancelled.\n".to_owned()),
        ],
        Scenario::Error => vec![
            Step::Chunk("About to fail on purpose.\n".to_owned()),
            Step::Pause(100),
            Step::Crash {
                code: 3,
                message: "forge-fake-agent: simulated crash (scenario error)",
            },
        ],
        Scenario::Slow => {
            let mut s = vec![Step::Plan(vec![PlanItem {
                content: "Stream slowly",
                status: Doing,
            }])];
            for i in 1..=20 {
                s.push(Step::Chunk(format!("Chunk {i} of 20. ")));
                s.push(Step::Pause(250));
            }
            s.push(Step::Plan(vec![PlanItem {
                content: "Stream slowly",
                status: Done,
            }]));
            s
        }
        Scenario::MultiTurn => {
            let mut text = format!("Turn {}. You said: \"{}\".", ctx.turn, ctx.prompt.trim());
            if let Some(prev) = ctx.history.last() {
                text.push_str(&format!(
                    " Before that you said: \"{}\" ({} earlier turn{}).",
                    prev.trim(),
                    ctx.history.len(),
                    if ctx.history.len() == 1 { "" } else { "s" }
                ));
            }
            text.push('\n');
            vec![
                Step::Chunk(text),
                Step::Usage {
                    used: 1_000 * u64::from(ctx.turn),
                    size: 200_000,
                },
            ]
        }
        Scenario::Long => long_script(ctx),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ctx(prompt: &str) -> TurnCtx<'_> {
        TurnCtx {
            turn: 1,
            prompt,
            history: &[],
            persona: Persona::Default,
            long_next: 1,
        }
    }

    #[test]
    fn parse_accepts_names_and_aliases() {
        for sc in Scenario::ALL {
            assert_eq!(Scenario::parse(sc.name()), Some(sc));
            assert_eq!(Scenario::parse(&sc.name().to_uppercase()), Some(sc));
        }
        assert_eq!(Scenario::parse("multi_turn"), Some(Scenario::MultiTurn));
        assert_eq!(Scenario::parse("multiturn"), Some(Scenario::MultiTurn));
        assert_eq!(Scenario::parse("nope"), None);
    }

    #[test]
    fn prompt_keywords() {
        assert_eq!(Scenario::from_prompt("cancel"), Some(Scenario::Cancel));
        assert_eq!(Scenario::from_prompt("  error \n"), Some(Scenario::Error));
        assert_eq!(
            Scenario::from_prompt("please #permission now"),
            Some(Scenario::Permission)
        );
        assert_eq!(
            Scenario::from_prompt("go #multi-turn."),
            Some(Scenario::MultiTurn)
        );
        // Plain words in a sentence never select a scenario.
        assert_eq!(Scenario::from_prompt("fix the error please"), None);
        assert_eq!(Scenario::from_prompt("hello"), None);
    }

    #[test]
    fn demo_order() {
        let steps = script(Scenario::Demo, ctx("hi"));
        // Reduce to a coarse trace of the step kinds that produce traffic.
        let trace: Vec<&str> = steps
            .iter()
            .filter_map(|s| match s {
                Step::Pause(_) | Step::Floor(_) => None,
                Step::Plan(_) => Some("plan"),
                Step::Chunk(_) => Some("chunk"),
                Step::Thought(_) => Some("thought"),
                Step::ToolStart { kind, .. } => Some(match kind {
                    ToolKind::Read => "start-read",
                    ToolKind::Edit => "start-edit",
                    _ => "start-other",
                }),
                Step::ToolDone { .. } => Some("done"),
                Step::ReadFile { .. } => Some("read"),
                Step::WriteFile { .. } | Step::LongWrite { .. } => Some("write"),
                Step::Ask { .. } => Some("ask"),
                Step::Usage { .. } => Some("usage"),
                Step::WaitForCancel { .. } => Some("wait"),
                Step::Crash { .. } => Some("crash"),
            })
            .collect();
        assert_eq!(
            trace,
            [
                "plan",
                "thought",
                "chunk",
                "chunk",
                "chunk",
                "start-read",
                "read",
                "plan",
                "start-edit",
                "write",
                "plan",
                "ask",
                "plan",
                "usage"
            ]
        );
        // The first plan has three entries, the last has all of them done.
        let plans: Vec<&Vec<PlanItem>> = steps
            .iter()
            .filter_map(|s| match s {
                Step::Plan(p) => Some(p),
                _ => None,
            })
            .collect();
        assert_eq!(plans[0].len(), 3);
        assert!(
            plans
                .last()
                .is_some_and(|p| p.iter().all(|e| e.status == PlanEntryStatus::Completed))
        );
    }

    #[test]
    fn demo_asks_for_make_test_and_writes_demo_md() {
        let steps = script(Scenario::Demo, ctx("hi"));
        assert!(steps.iter().any(|s| matches!(
            s,
            Step::WriteFile { rel, content, .. } if *rel == DEMO_FILE && content == DEMO_CONTENT
        )));
        let ask = steps.iter().find_map(|s| match s {
            Step::Ask {
                kind,
                command,
                on_allow,
                on_reject,
                ..
            } => Some((kind, command, on_allow, on_reject)),
            _ => None,
        });
        let Some((kind, command, on_allow, on_reject)) = ask else {
            panic!("demo has no permission step");
        };
        assert_eq!(*kind, ToolKind::Execute);
        assert_eq!(*command, "make test");
        assert!(on_allow.iter().any(|s| matches!(
            s,
            Step::ToolDone {
                status: ToolCallStatus::Completed,
                ..
            }
        )));
        assert!(on_reject.iter().any(|s| matches!(
            s,
            Step::ToolDone {
                status: ToolCallStatus::Failed,
                ..
            }
        )));
    }

    #[test]
    fn cancel_waits_and_error_crashes() {
        let cancel = script(Scenario::Cancel, ctx("cancel"));
        assert!(
            cancel
                .iter()
                .any(|s| matches!(s, Step::WaitForCancel { .. }))
        );
        let error = script(Scenario::Error, ctx("error"));
        assert!(matches!(error.last(), Some(Step::Crash { code, .. }) if *code != 0));
    }

    #[test]
    fn slow_streams_twenty_chunks() {
        let steps = script(Scenario::Slow, ctx("slow"));
        let n = steps.iter().filter(|s| matches!(s, Step::Chunk(_))).count();
        assert_eq!(n, 20);
    }

    #[test]
    fn multi_turn_remembers_history() {
        let history = vec!["first".to_owned()];
        let steps = script(
            Scenario::MultiTurn,
            TurnCtx {
                turn: 2,
                prompt: "second",
                history: &history,
                persona: Persona::Default,
                long_next: 1,
            },
        );
        let Some(Step::Chunk(text)) = steps.first() else {
            panic!("multi-turn starts with a chunk");
        };
        assert!(text.contains("Turn 2"));
        assert!(text.contains("\"second\""));
        assert!(text.contains("\"first\""));
    }

    #[test]
    fn no_script_is_empty() {
        for sc in Scenario::ALL {
            assert!(!script(sc, ctx("x")).is_empty(), "{}", sc.name());
        }
    }

    #[test]
    fn long_keyword_and_steps() {
        assert_eq!(Scenario::from_prompt("#long steps=3"), Some(Scenario::Long));
        assert_eq!(Scenario::from_prompt("long"), Some(Scenario::Long));
        assert_eq!(long_steps("#long"), LONG_DEFAULT_STEPS);
        assert_eq!(long_steps("#long steps=3"), 3);
        assert_eq!(long_steps("steps=2 then #long steps=5."), 5);
        assert_eq!(long_steps("#long steps=0"), 1);
        assert_eq!(long_steps("#long steps=99999"), LONG_MAX_STEPS);
        assert_eq!(long_steps("#long steps=abc"), LONG_DEFAULT_STEPS);
        // The last `#name` token wins (a primer may quote earlier prompts).
        assert_eq!(
            Scenario::from_prompt("earlier: #cancel\nnow: #long steps=2"),
            Some(Scenario::Long)
        );
    }

    #[test]
    fn long_shape_per_step() {
        let steps = script(Scenario::Long, ctx("#long steps=3"));
        let writes: Vec<(&String, &String, &String)> = steps
            .iter()
            .filter_map(|s| match s {
                Step::LongWrite {
                    rel,
                    log_rel,
                    log_line,
                    ..
                } => Some((rel, log_rel, log_line)),
                _ => None,
            })
            .collect();
        assert_eq!(writes.len(), 3);
        for (i, (rel, log_rel, line)) in writes.iter().enumerate() {
            let n = i + 1;
            assert_eq!(**rel, format!("forge-long/step-{n:02}.txt"));
            assert_eq!(*log_rel, LONG_LOG);
            assert_eq!(**line, format!("step {n:02}: forge-long/step-{n:02}.txt"));
        }
        // Per step: thought, edit tool call, write, message, fixed floor.
        let trace: Vec<&str> = steps
            .iter()
            .filter_map(|s| match s {
                Step::Thought(_) => Some("thought"),
                Step::ToolStart {
                    kind: ToolKind::Edit,
                    ..
                } => Some("start-edit"),
                Step::LongWrite { .. } => Some("write"),
                Step::Chunk(_) => Some("chunk"),
                Step::Floor(ms) if *ms == LONG_FLOOR_MS => Some("floor"),
                Step::Pause(_) => None,
                _ => Some("other"),
            })
            .collect();
        let one = ["thought", "start-edit", "write", "chunk", "floor"];
        assert_eq!(trace, one.repeat(3));
        // Tool call ids are unique and the start names both files.
        let starts: Vec<(&String, &Vec<String>)> = steps
            .iter()
            .filter_map(|s| match s {
                Step::ToolStart { id, locations, .. } => Some((id, locations)),
                _ => None,
            })
            .collect();
        assert_eq!(starts[0].0, "long-01");
        assert_eq!(starts[2].0, "long-03");
        assert_eq!(
            *starts[1].1,
            ["forge-long/step-02.txt".to_owned(), LONG_LOG.to_owned()]
        );
    }

    #[test]
    fn long_numbering_continues() {
        assert_eq!(long_next_index(Vec::<String>::new()), 1);
        assert_eq!(
            long_next_index(["log.md", "step-01.txt", "step-08.txt", "step-3.txt"]),
            9
        );
        assert_eq!(long_next_index(["alt-12.txt", "step-08.txt"]), 13);
        assert_eq!(
            long_next_index(["step-.txt", "step-x1.txt", "alt-02.md", "other"]),
            1
        );
        let c = TurnCtx {
            long_next: 9,
            ..ctx("#long steps=2")
        };
        let rels: Vec<String> = script(Scenario::Long, c)
            .into_iter()
            .filter_map(|s| match s {
                Step::LongWrite { rel, .. } => Some(rel),
                _ => None,
            })
            .collect();
        assert_eq!(rels, ["forge-long/step-09.txt", "forge-long/step-10.txt"]);
    }

    #[test]
    fn persona_alt_files_and_log_prefix() {
        let c = TurnCtx {
            turn: 2,
            persona: Persona::Alt,
            long_next: 9,
            ..ctx("#long steps=1")
        };
        let w = plan_turn(Some(Scenario::Long), Scenario::Demo, c)
            .into_iter()
            .find_map(|s| match s {
                Step::LongWrite { rel, log_line, .. } => Some((rel, log_line)),
                _ => None,
            });
        assert_eq!(
            w,
            Some((
                "forge-long/alt-09.txt".to_owned(),
                "alt: step 09: forge-long/alt-09.txt".to_owned()
            ))
        );
        assert_eq!(Persona::parse("ALT"), Some(Persona::Alt));
        assert_eq!(Persona::parse("default"), Some(Persona::Default));
        assert_eq!(Persona::parse("x"), None);
    }

    #[test]
    fn persona_alt_echoes_primer_on_first_turn_only() {
        let primer = "Forked from run abc at step 8 of agent Demo.\nMore context.\n\nDo it.";
        let c = TurnCtx {
            persona: Persona::Alt,
            ..ctx(primer)
        };
        let steps = plan_turn(None, Scenario::Demo, c);
        assert_eq!(
            steps,
            [Step::Chunk(
                "Primer: Forked from run abc at step 8 of agent Demo.\nResuming from step 8.\n"
                    .to_owned()
            )]
        );
        // With a scenario selected, the echo comes first, then the scenario.
        let with_long = format!("{primer} #long steps=2");
        let c = TurnCtx {
            persona: Persona::Alt,
            ..ctx(&with_long)
        };
        let steps = plan_turn(Scenario::from_prompt(&with_long), Scenario::Demo, c);
        assert!(matches!(&steps[0], Step::Chunk(t) if t.contains("step 8")));
        assert_eq!(
            steps
                .iter()
                .filter(|s| matches!(s, Step::LongWrite { .. }))
                .count(),
            2
        );
        // Later turns behave like the default persona.
        let c = TurnCtx {
            turn: 2,
            persona: Persona::Alt,
            ..ctx("hello")
        };
        assert_eq!(
            plan_turn(None, Scenario::MultiTurn, c),
            script(
                Scenario::MultiTurn,
                TurnCtx {
                    turn: 2,
                    ..ctx("hello")
                }
            )
        );
        // The default persona never echoes.
        assert_eq!(
            plan_turn(None, Scenario::MultiTurn, ctx(primer)),
            script(Scenario::MultiTurn, ctx(primer))
        );
    }

    #[test]
    fn step_count_parsing() {
        assert_eq!(step_count_in("at step 8"), Some(8));
        assert_eq!(step_count_in("Step #12 of run"), Some(12));
        assert_eq!(step_count_in("steps: 3"), Some(3));
        assert_eq!(step_count_in("forked at step-08"), Some(8));
        assert_eq!(step_count_in("stepping out, then step 4"), Some(4));
        assert_eq!(step_count_in("no number here"), None);
        assert!(primer_echo("").contains("No step count"));
    }
}
