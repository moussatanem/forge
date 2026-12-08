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
}

impl Scenario {
    /// Every scenario, in documentation order.
    pub(crate) const ALL: [Scenario; 6] = [
        Scenario::Demo,
        Scenario::Permission,
        Scenario::Cancel,
        Scenario::Error,
        Scenario::Slow,
        Scenario::MultiTurn,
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
    /// Demo agent does not crash it.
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
            .find_map(Scenario::parse)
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
    /// Announce a tool call in progress.
    ToolStart {
        id: &'static str,
        title: String,
        kind: ToolKind,
        /// Paths relative to the session cwd.
        locations: Vec<&'static str>,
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
                    id: "read-1",
                    title: "Read README.md".to_owned(),
                    kind: ToolKind::Read,
                    locations: vec!["README.md"],
                },
                Step::Pause(400),
                Step::ReadFile {
                    id: "read-1",
                    rel: "README.md",
                },
                plan([Done, Doing, Todo]),
                Step::Pause(200),
                Step::ToolStart {
                    id: "edit-1",
                    title: format!("Write {DEMO_FILE}"),
                    kind: ToolKind::Edit,
                    locations: vec![DEMO_FILE],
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
                id: "long-1",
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
                Step::Pause(_) => None,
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
                Step::WriteFile { .. } => Some("write"),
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
}
