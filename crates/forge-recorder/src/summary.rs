//! Deterministic fork summary (D-053, D-062): the context a forked agent
//! gets as its first prompt. No LLM; the same run and step always give the
//! same text.
//!
//! The first line always reads `Forked from run <id> of <agent> at step
//! <seq> (<k> tool steps).`, so a harness (or the fake agent's `alt`
//! persona) can read the step from it. The user's instruction always comes
//! last ([`fork_prompt`]). Text that is not a quoted prior prompt has
//! `#token` / `steps=` words wrapped in backticks so it can never select a
//! scripted scenario of the fake agent by accident.

use std::collections::BTreeSet;
use std::fmt::Write as _;

use forge_protocol::agent::PlanEntryStatus;
use forge_protocol::recorder::{MessageRole, RunInfo, StepDetail, StepInfo, StepKind};

use crate::text::{one_line, truncate, truncated};

/// Most bytes of one quoted prompt.
const PROMPT_MAX_BYTES: usize = 1024;

/// What a fork summary is built from.
#[derive(Debug, Clone, Copy)]
pub struct ForkSummaryInput<'a> {
    /// Source run.
    pub run: &'a RunInfo,
    /// Its steps (any order; only those with `seq <= seq` are used).
    pub steps: &'a [StepInfo],
    /// Step the fork starts from.
    pub seq: u32,
    /// Files changed between the run's baseline and the step's snapshot,
    /// relative to the run's dir, when the caller computed them from the
    /// shadow; the union of the steps' `paths` otherwise.
    pub files: Option<&'a [String]>,
    /// Most bytes of the summary (see `Limits::fork_summary_max_bytes`).
    pub max_bytes: usize,
}

fn needs_defang(tok: &str) -> bool {
    let hash = tok
        .strip_prefix('#')
        .and_then(|r| r.chars().next())
        .is_some_and(|c| c.is_alphanumeric());
    hash || tok.starts_with("steps=")
}

/// Wraps `#word` and `steps=` tokens in backticks.
fn defang(s: &str) -> String {
    s.lines()
        .map(|line| {
            line.split(' ')
                .map(|tok| {
                    if needs_defang(tok) {
                        format!("`{tok}`")
                    } else {
                        tok.to_owned()
                    }
                })
                .collect::<Vec<_>>()
                .join(" ")
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn quote(s: &str) -> String {
    let mut out = String::new();
    for line in s.trim().lines() {
        out.push('>');
        if !line.is_empty() {
            out.push(' ');
            out.push_str(line.trim_end());
        }
        out.push('\n');
    }
    out
}

/// Builds the fork summary (at most `max_bytes`).
pub fn fork_summary(input: ForkSummaryInput<'_>) -> String {
    let max = input.max_bytes;
    let mut steps: Vec<&StepInfo> = input.steps.iter().filter(|s| s.seq <= input.seq).collect();
    steps.sort_by_key(|s| s.seq);
    let tool_steps = steps
        .iter()
        .filter(|s| matches!(s.kind, StepKind::ToolCall | StepKind::Command))
        .count();

    let name = one_line(&input.run.agent_name, 80);
    let mut out = format!(
        "Forked from run {} of {} at step {} ({} tool steps).\n",
        input.run.id, name, input.seq, tool_steps
    );
    out.push_str(
        "You are continuing work another agent started. The files here are as they were \
         right after that step; nothing the original run did later is present.\n",
    );

    // Original task prompts, quoted verbatim (trimmed, cut).
    let prompts: Vec<&str> = steps
        .iter()
        .filter_map(|s| match &s.detail {
            StepDetail::Message {
                role: MessageRole::User,
                text,
            } => Some(text.as_str()),
            _ => None,
        })
        .collect();
    if !prompts.is_empty() {
        let budget = max * 3 / 8;
        let mut sec = String::from("\nOriginal task prompts:\n");
        let mut used = 0;
        for (i, p) in prompts.iter().enumerate() {
            let (p, _) = truncated(p.trim(), PROMPT_MAX_BYTES);
            let q = quote(&p);
            if used + q.len() + 1 > budget {
                let _ = writeln!(sec, "({} more prompts left out)", prompts.len() - i);
                break;
            }
            if i > 0 {
                sec.push_str(">\n");
            }
            used += q.len() + 2;
            sec.push_str(&q);
        }
        out.push_str(&sec);
    }

    // Plan state.
    let plan = steps.iter().rev().find_map(|s| match &s.detail {
        StepDetail::Plan { entries } => Some(entries),
        _ => None,
    });
    if let Some(entries) = plan.filter(|e| !e.is_empty()) {
        let budget = max / 8;
        let mut sec = String::from("\nPlan at that point:\n");
        for (i, e) in entries.iter().enumerate() {
            let mark = match e.status {
                PlanEntryStatus::Completed => "[x]",
                PlanEntryStatus::InProgress => "[~]",
                PlanEntryStatus::Pending => "[ ]",
            };
            let line = format!("- {mark} {}\n", defang(&one_line(&e.content, 200)));
            if sec.len() + line.len() > budget {
                let _ = writeln!(sec, "- ... and {} more", entries.len() - i);
                break;
            }
            sec.push_str(&line);
        }
        out.push_str(&sec);
    }

    // Files changed up to the step.
    let files: Vec<String> = match input.files {
        Some(f) => f.to_vec(),
        None => steps
            .iter()
            .flat_map(|s| s.paths.iter())
            .filter(|p| p.as_str() != ".")
            .cloned()
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect(),
    };
    if !files.is_empty() {
        let budget = max / 4;
        let mut sec = format!("\nFiles changed up to that step ({}):\n", files.len());
        for (i, f) in files.iter().enumerate() {
            let line = format!("- {}\n", defang(&one_line(f, 300)));
            if sec.len() + line.len() > budget {
                let _ = writeln!(sec, "- ... and {} more", files.len() - i);
                break;
            }
            sec.push_str(&line);
        }
        out.push_str(&sec);
    }

    // Last agent message.
    let last = steps.iter().rev().find_map(|s| match &s.detail {
        StepDetail::Message {
            role: MessageRole::Agent,
            text,
        } => Some(text.as_str()),
        _ => None,
    });
    if let Some(m) = last.filter(|m| !m.trim().is_empty()) {
        let budget = max / 8;
        let (m, _) = truncated(m.trim(), budget.saturating_sub(64));
        out.push_str("\nLast agent message:\n");
        out.push_str(&quote(&defang(&m)));
    }

    truncate(&mut out, max);
    out
}

/// The forked agent's first prompt: the summary, then the user's
/// instruction (always last).
pub fn fork_prompt(summary: &str, instruction: Option<&str>) -> String {
    let mut out = summary.trim_end().to_owned();
    match instruction.map(str::trim).filter(|i| !i.is_empty()) {
        Some(i) => {
            out.push_str("\n\nInstruction:\n");
            out.push_str(i);
        }
        None => out.push_str("\n\nContinue the task from that point."),
    }
    out.push('\n');
    out
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;
    use forge_protocol::agent::{
        HarnessKind, PlanEntry, PlanEntryPriority, ToolCallStatus, ToolKind,
    };
    use forge_protocol::recorder::{RunId, RunStatus};

    fn run() -> RunInfo {
        RunInfo {
            id: RunId("0193b1c2-0000-7000-8000-000000000001".into()),
            agent_id: "ag-1".into(),
            agent_name: "Demo".into(),
            harness_id: "demo".into(),
            harness_kind: HarnessKind::Demo,
            dir: "/w".into(),
            worktree: None,
            base_commit: None,
            started_at: 0.0,
            ended_at: None,
            status: RunStatus::Active,
            step_count: 0,
            head_seq: None,
            forked_from: None,
        }
    }

    fn step(seq: u32, kind: StepKind, detail: StepDetail, paths: &[&str]) -> StepInfo {
        StepInfo {
            seq,
            at: f64::from(seq),
            end_at: None,
            kind,
            turn: 1,
            title: format!("step {seq}"),
            detail,
            snapshot: None,
            paths: paths.iter().map(|p| (*p).to_owned()).collect(),
            attribution: None,
            covered_seqs: None,
            prompt_seq: Some(2),
            truncated: None,
        }
    }

    fn edit(seq: u32, path: &str) -> StepInfo {
        step(
            seq,
            StepKind::ToolCall,
            StepDetail::ToolCall {
                tool_call_id: format!("t{seq}"),
                tool_kind: ToolKind::Edit,
                status: ToolCallStatus::Completed,
                reasoning: None,
            },
            &[path, "forge-long/log.md"],
        )
    }

    fn msg(seq: u32, role: MessageRole, text: &str) -> StepInfo {
        step(
            seq,
            StepKind::Message,
            StepDetail::Message {
                role,
                text: text.into(),
            },
            &[],
        )
    }

    fn steps() -> Vec<StepInfo> {
        vec![
            step(1, StepKind::Baseline, StepDetail::Baseline, &[]),
            msg(2, MessageRole::User, "  #long steps=3\nplease  "),
            step(
                3,
                StepKind::Plan,
                StepDetail::Plan {
                    entries: vec![
                        PlanEntry {
                            content: "write #files".into(),
                            priority: PlanEntryPriority::High,
                            status: PlanEntryStatus::Completed,
                        },
                        PlanEntry {
                            content: "log them".into(),
                            priority: PlanEntryPriority::Low,
                            status: PlanEntryStatus::InProgress,
                        },
                    ],
                },
                &[],
            ),
            edit(4, "forge-long/step-01.txt"),
            msg(5, MessageRole::Agent, "Step 01 done. Next: #cancel steps=9"),
            edit(6, "forge-long/step-02.txt"),
            msg(7, MessageRole::Agent, "Step 02 done."),
            edit(8, "forge-long/step-03.txt"),
            msg(9, MessageRole::Agent, "Step 03 done."),
        ]
    }

    #[test]
    fn golden() {
        let run = run();
        let steps = steps();
        let s = fork_summary(ForkSummaryInput {
            run: &run,
            steps: &steps,
            seq: 7,
            files: None,
            max_bytes: 8 * 1024,
        });
        let expected = "\
Forked from run 0193b1c2-0000-7000-8000-000000000001 of Demo at step 7 (2 tool steps).
You are continuing work another agent started. The files here are as they were right after that step; nothing the original run did later is present.

Original task prompts:
> #long steps=3
> please

Plan at that point:
- [x] write `#files`
- [~] log them

Files changed up to that step (3):
- forge-long/log.md
- forge-long/step-01.txt
- forge-long/step-02.txt

Last agent message:
> Step 02 done.
";
        assert_eq!(s, expected);
        let p = fork_prompt(&s, Some("#long steps=5"));
        assert!(p.starts_with("Forked from run "));
        assert!(p.ends_with("\n\nInstruction:\n#long steps=5\n"));
        assert!(fork_prompt(&s, None).ends_with("Continue the task from that point.\n"));
    }

    #[test]
    fn non_prompt_text_is_defanged() {
        let run = run();
        let steps = steps();
        let s = fork_summary(ForkSummaryInput {
            run: &run,
            steps: &steps,
            seq: 5,
            files: None,
            max_bytes: 8 * 1024,
        });
        assert!(
            s.contains("> Step 01 done. Next: `#cancel` `steps=9`\n"),
            "{s}"
        );
        // Only the quoted prompt keeps a raw scenario token.
        let raw: Vec<&str> = s
            .split_whitespace()
            .filter(|t| t.starts_with('#') || t.starts_with("steps="))
            .collect();
        assert_eq!(raw, vec!["#long", "steps=3"]);
    }

    #[test]
    fn bounded_and_first_line_stable() {
        let run = run();
        let mut steps = steps();
        for i in 0..2000 {
            steps.push(edit(
                100 + i,
                &format!("dir/file-{i:04}-{}.txt", "x".repeat(40)),
            ));
        }
        steps.push(msg(5000, MessageRole::User, &"p".repeat(20_000)));
        steps.push(msg(5001, MessageRole::Agent, &"m".repeat(20_000)));
        let s = fork_summary(ForkSummaryInput {
            run: &run,
            steps: &steps,
            seq: 6000,
            files: None,
            max_bytes: 8 * 1024,
        });
        assert!(s.len() <= 8 * 1024, "{}", s.len());
        assert_eq!(
            s.lines().next().unwrap(),
            format!(
                "Forked from run {} of Demo at step 6000 (2003 tool steps).",
                run.id
            )
        );
        assert!(s.contains("- ... and "));
        // Deterministic.
        let again = fork_summary(ForkSummaryInput {
            run: &run,
            steps: &steps,
            seq: 6000,
            files: None,
            max_bytes: 8 * 1024,
        });
        assert_eq!(s, again);
    }
}
