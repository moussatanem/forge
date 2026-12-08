#![allow(clippy::unwrap_used, clippy::expect_used)]

use super::*;
use forge_protocol::agent::{
    FileDiff, PlanEntryPriority, ToolCall, ToolCallLocation, ToolCallUpdate,
};
use forge_protocol::inbox::{InboxItemId, InboxKind, InboxResolvedBy};

const DIR: &str = "/w";

struct Feed {
    c: Coalescer,
    useq: u32,
    steps: Vec<StepInfo>,
    snaps: Vec<SnapshotRequest>,
}

impl Feed {
    fn new(mode: RunMode) -> Self {
        Self::with_limits(mode, &Limits::default())
    }

    fn with_limits(mode: RunMode, limits: &Limits) -> Self {
        Feed {
            c: Coalescer::new(mode, DIR, limits),
            useq: 0,
            steps: Vec::new(),
            snaps: Vec::new(),
        }
    }

    fn take(&mut self, out: Coalesced) {
        self.steps.extend(out.steps.into_iter().map(|d| d.step));
        self.snaps.extend(out.snapshots);
    }

    fn obs(&mut self, at: f64, o: Observation) {
        let out = self.c.observe(at, o);
        self.take(out);
    }

    fn up(&mut self, at: f64, update: AgentUpdate) {
        self.useq += 1;
        let rec = AgentUpdateRecord {
            seq: self.useq,
            at,
            update,
            truncated: None,
        };
        self.obs(at, Observation::Update(rec));
    }

    fn status(&mut self, at: f64, s: AgentStatus) {
        self.obs(at, Observation::Status(s));
    }

    /// `(seq, kind, turn, promptSeq, title)` per step.
    fn table(&self) -> Vec<(u32, StepKind, u32, Option<u32>, String)> {
        self.steps
            .iter()
            .map(|s| (s.seq, s.kind, s.turn, s.prompt_seq, s.title.clone()))
            .collect()
    }

    fn requests(&self) -> Vec<(SnapshotTrigger, Vec<u32>)> {
        self.snaps
            .iter()
            .map(|r| (r.trigger, r.seqs.clone()))
            .collect()
    }
}

fn chunk(t: &str) -> AgentUpdate {
    AgentUpdate::AgentMessageChunk { text: t.into() }
}

fn thought(t: &str) -> AgentUpdate {
    AgentUpdate::ThoughtChunk { text: t.into() }
}

fn tool(id: &str, title: &str, kind: ToolKind, status: ToolCallStatus) -> ToolCall {
    ToolCall {
        tool_call_id: id.into(),
        title: title.into(),
        tool_kind: kind,
        status,
        locations: Vec::new(),
        content: Vec::new(),
        command: None,
    }
}

fn status_update(id: &str, status: ToolCallStatus) -> ToolCallUpdate {
    ToolCallUpdate {
        tool_call_id: id.into(),
        title: None,
        tool_kind: None,
        status: Some(status),
        locations: None,
        content: None,
        command: None,
    }
}

use SnapshotTrigger as T;
use StepKind as K;

#[test]
fn acp_prompt_message_thought_edit_message_turn_end() {
    let mut f = Feed::new(RunMode::Structured);
    let out = f.c.baseline(0.0);
    f.take(out);
    f.status(1.0, AgentStatus::Idle);
    f.obs(
        10.0,
        Observation::PromptSent {
            text: "fix the bug".into(),
        },
    );
    f.status(11.0, AgentStatus::Working);
    // The adapter echoes the prompt: deduplicated.
    f.up(
        12.0,
        AgentUpdate::UserMessage {
            text: "fix the bug".into(),
        },
    );
    f.up(20.0, chunk("Look"));
    f.up(21.0, chunk("ing."));
    f.up(22.0, AgentUpdate::Usage(Default::default()));
    f.up(30.0, thought("I will edit "));
    f.up(31.0, thought("a.txt"));
    let mut tc = tool("t1", "Edit a.txt", ToolKind::Edit, ToolCallStatus::Pending);
    tc.locations.push(ToolCallLocation {
        path: "/w/src/a.txt".into(),
        line: None,
    });
    f.up(40.0, AgentUpdate::ToolCall(tc));
    let mut u = status_update("t1", ToolCallStatus::Completed);
    u.content = Some(vec![ToolContent::Diff(FileDiff {
        path: "/w/src/b.txt".into(),
        old_text: None,
        new_text: "b".into(),
    })]);
    f.up(50.0, AgentUpdate::ToolCallUpdate(u));
    f.up(60.0, chunk("Done."));
    f.up(
        61.0,
        AgentUpdate::FilesChanged {
            paths: vec!["/w/src/a.txt".into(), "/w/src/b.txt".into()],
        },
    );
    f.status(70.0, AgentStatus::Idle);

    assert_eq!(
        f.table(),
        vec![
            (1, K::Baseline, 0, None, "Baseline".into()),
            (2, K::Message, 1, None, "fix the bug".into()),
            (3, K::Message, 1, Some(2), "Looking.".into()),
            (4, K::ToolCall, 1, Some(2), "Edit a.txt".into()),
            (5, K::Message, 1, Some(2), "Done.".into()),
        ]
    );
    assert_eq!(
        f.requests(),
        vec![
            (T::Baseline, vec![1]),
            (T::ToolCall, vec![4]),
            (T::FilesChanged, vec![]),
            (T::TurnEnd, vec![]),
        ]
    );
    let s = &f.steps[1];
    assert_eq!(
        s.detail,
        StepDetail::Message {
            role: MessageRole::User,
            text: "fix the bug".into()
        }
    );
    let msg = &f.steps[2];
    assert_eq!((msg.at, msg.end_at), (20.0, Some(21.0)));
    let t = &f.steps[3];
    assert_eq!(
        t.detail,
        StepDetail::ToolCall {
            tool_call_id: "t1".into(),
            tool_kind: ToolKind::Edit,
            status: ToolCallStatus::Completed,
            reasoning: Some("I will edit a.txt".into()),
        }
    );
    assert_eq!(t.paths, vec!["src/a.txt", "src/b.txt"]);
    assert_eq!((t.at, t.end_at), (40.0, Some(50.0)));
    assert_eq!(
        t.snapshot.as_ref().map(|s| s.state),
        Some(SnapshotState::Pending)
    );
    assert_eq!(f.steps[4].snapshot, None);
}

#[test]
fn acp_parallel_tool_calls_share_one_request() {
    let mut f = Feed::new(RunMode::Structured);
    f.status(0.0, AgentStatus::Working);
    f.up(1.0, AgentUpdate::UserMessage { text: "go".into() });
    f.up(
        2.0,
        AgentUpdate::ToolCall(tool(
            "a",
            "Edit A",
            ToolKind::Edit,
            ToolCallStatus::InProgress,
        )),
    );
    f.up(
        3.0,
        AgentUpdate::ToolCall(tool(
            "b",
            "Edit B",
            ToolKind::Edit,
            ToolCallStatus::InProgress,
        )),
    );
    f.up(
        4.0,
        AgentUpdate::ToolCall(tool(
            "r",
            "Read C",
            ToolKind::Read,
            ToolCallStatus::InProgress,
        )),
    );
    f.up(
        5.0,
        AgentUpdate::ToolCallUpdate(status_update("b", ToolCallStatus::Completed)),
    );
    f.up(
        6.0,
        AgentUpdate::ToolCallUpdate(status_update("r", ToolCallStatus::Completed)),
    );
    assert_eq!(f.requests(), vec![], "a is still open");
    f.up(
        7.0,
        AgentUpdate::ToolCallUpdate(status_update("a", ToolCallStatus::Completed)),
    );
    f.status(8.0, AgentStatus::Idle);
    assert_eq!(
        f.table(),
        vec![
            (1, K::Message, 1, None, "go".into()),
            (2, K::ToolCall, 1, Some(1), "Edit B".into()),
            (3, K::ToolCall, 1, Some(1), "Read C".into()),
            (4, K::ToolCall, 1, Some(1), "Edit A".into()),
        ]
    );
    assert_eq!(
        f.requests(),
        vec![(T::ToolCall, vec![2, 4]), (T::TurnEnd, vec![])]
    );
    assert_eq!(f.steps[2].snapshot, None, "read calls need no snapshot");
}

#[test]
fn acp_failed_and_unfinished_tool_calls() {
    let mut f = Feed::new(RunMode::Structured);
    f.status(0.0, AgentStatus::Working);
    f.up(1.0, AgentUpdate::UserMessage { text: "go".into() });
    f.up(
        2.0,
        AgentUpdate::ToolCall(tool(
            "x",
            "Write x",
            ToolKind::Edit,
            ToolCallStatus::Pending,
        )),
    );
    f.up(
        3.0,
        AgentUpdate::ToolCallUpdate(status_update("x", ToolCallStatus::Failed)),
    );
    // Updates for unknown tool calls are ignored.
    f.up(
        4.0,
        AgentUpdate::ToolCallUpdate(status_update("zz", ToolCallStatus::Completed)),
    );
    f.up(
        5.0,
        AgentUpdate::ToolCall(tool(
            "y",
            "Delete y",
            ToolKind::Delete,
            ToolCallStatus::InProgress,
        )),
    );
    f.status(9.0, AgentStatus::Idle);
    assert_eq!(
        f.table(),
        vec![
            (1, K::Message, 1, None, "go".into()),
            (2, K::ToolCall, 1, Some(1), "Write x".into()),
            (3, K::ToolCall, 1, Some(1), "Delete y".into()),
        ]
    );
    assert!(matches!(
        f.steps[1].detail,
        StepDetail::ToolCall {
            status: ToolCallStatus::Failed,
            ..
        }
    ));
    // The open tool call is closed at turn end with its last status.
    assert!(matches!(
        f.steps[2].detail,
        StepDetail::ToolCall {
            status: ToolCallStatus::InProgress,
            ..
        }
    ));
    assert_eq!(
        f.requests(),
        vec![
            (T::ToolCall, vec![2]),
            (T::ToolCall, vec![3]),
            (T::TurnEnd, vec![])
        ]
    );
}

#[test]
fn acp_execute_becomes_command_step() {
    let mut f = Feed::new(RunMode::Structured);
    f.status(0.0, AgentStatus::Working);
    f.up(
        1.0,
        AgentUpdate::UserMessage {
            text: "test".into(),
        },
    );
    let mut tc = tool(
        "e",
        "Run the tests",
        ToolKind::Execute,
        ToolCallStatus::InProgress,
    );
    tc.command = Some("cargo test --workspace".into());
    f.up(2.0, AgentUpdate::ToolCall(tc));
    f.up(
        3.0,
        AgentUpdate::ToolCallUpdate(status_update("e", ToolCallStatus::Completed)),
    );
    // Without a command the title stands in.
    f.up(
        4.0,
        AgentUpdate::ToolCall(tool(
            "f",
            "make",
            ToolKind::Execute,
            ToolCallStatus::Completed,
        )),
    );
    let entries = vec![PlanEntry {
        content: "test".into(),
        priority: PlanEntryPriority::High,
        status: PlanEntryStatus::Completed,
    }];
    f.up(
        5.0,
        AgentUpdate::Plan {
            entries: entries.clone(),
        },
    );
    f.up(6.0, AgentUpdate::Plan { entries });
    f.status(7.0, AgentStatus::Idle);
    assert_eq!(
        f.table(),
        vec![
            (1, K::Message, 1, None, "test".into()),
            (2, K::Command, 1, Some(1), "cargo test --workspace".into()),
            (3, K::Command, 1, Some(1), "make".into()),
            (4, K::Plan, 1, Some(1), "Plan: 1/1 done".into()),
        ]
    );
    assert_eq!(
        f.steps[1].detail,
        StepDetail::Command {
            command: "cargo test --workspace".into(),
            cwd: None,
            exit_code: None,
            source: CommandSource::Acp,
        }
    );
    assert_eq!(
        f.requests(),
        vec![
            (T::ToolCall, vec![2]),
            (T::ToolCall, vec![3]),
            (T::TurnEnd, vec![])
        ]
    );
}

#[test]
fn reasoning_is_capped_and_only_the_last_thought_counts() {
    let limits = Limits {
        reasoning_max_bytes: 16,
        ..Limits::default()
    };
    let mut f = Feed::with_limits(RunMode::Structured, &limits);
    f.status(0.0, AgentStatus::Working);
    f.up(1.0, thought("old thought"));
    f.up(2.0, chunk("msg"));
    f.up(3.0, thought("a very long new thought indeed"));
    f.up(
        4.0,
        AgentUpdate::ToolCall(tool("t", "Edit", ToolKind::Edit, ToolCallStatus::Completed)),
    );
    let StepDetail::ToolCall { reasoning, .. } = &f.steps[1].detail else {
        panic!("not a tool call: {:?}", f.steps[1]);
    };
    let r = reasoning.as_deref().unwrap();
    assert!(r.starts_with("a very long"), "{r}");
    assert!(r.len() <= 16);
}

#[test]
fn long_text_is_truncated() {
    let limits = Limits {
        max_step_text_bytes: 64,
        ..Limits::default()
    };
    let mut f = Feed::with_limits(RunMode::Structured, &limits);
    f.status(0.0, AgentStatus::Working);
    for i in 0..20 {
        f.up(f64::from(i), chunk("0123456789"));
    }
    let out = f.c.finish(100.0);
    f.take(out);
    let s = &f.steps[0];
    assert_eq!(s.truncated, Some(true));
    let StepDetail::Message { text, .. } = &s.detail else {
        panic!("not a message");
    };
    assert!(text.len() <= 64);
}

#[test]
fn pty_bursts_permissions_and_osc133() {
    let mut f = Feed::new(RunMode::Terminal);
    f.status(0.0, AgentStatus::Starting);
    f.status(500.0, AgentStatus::Idle);
    f.obs(
        1000.0,
        Observation::PromptSent {
            text: "fix it".into(),
        },
    );
    f.up(
        1001.0,
        AgentUpdate::UserMessage {
            text: "fix it".into(),
        },
    );
    f.status(1002.0, AgentStatus::Working);
    let screen: Vec<String> = (1..=30).map(|i| format!("line {i}")).collect();
    f.obs(2000.0, Observation::ScreenExcerpt(screen.join("\n")));
    // While the burst is open, changed files do not trigger a snapshot.
    f.obs(2500.0, Observation::FilesChanged(vec!["/w/a".into()]));
    f.status(4002.0, AgentStatus::Idle);
    // Second burst ends waiting for input; its attention item is cancelled.
    f.status(5000.0, AgentStatus::Working);
    f.status(6000.0, AgentStatus::WaitingInput);
    let item = InboxItem {
        id: InboxItemId("i1".into()),
        agent_id: "ag".into(),
        kind: InboxKind::Attention,
        blocked_since: 6000.0,
        title: "Continue? [y/n]".into(),
        tool_call_id: None,
        tool_kind: None,
        command: None,
        paths: None,
        diff: None,
        options: Vec::new(),
        excerpt: None,
        truncated: None,
    };
    f.obs(
        6500.0,
        Observation::Permission {
            item,
            resolution: InboxResolution {
                outcome: InboxOutcome::Cancelled,
                by: InboxResolvedBy::Cancel,
            },
        },
    );
    f.status(6600.0, AgentStatus::Idle);
    f.obs(
        7000.0,
        Observation::CommandBlock {
            command: "make test".into(),
            cwd: Some("/w".into()),
            exit: Some(2),
            start: 6800.0,
            end: 7000.0,
        },
    );
    f.obs(
        7100.0,
        Observation::FilesChanged(vec!["/w/a".into(), "/w/b".into()]),
    );

    assert_eq!(
        f.table(),
        vec![
            (1, K::Message, 1, None, "fix it".into()),
            (
                2,
                K::FileChange,
                1,
                Some(1),
                "Terminal activity (3 s)".into()
            ),
            (
                3,
                K::FileChange,
                1,
                Some(1),
                "Terminal activity (1 s)".into()
            ),
            (
                4,
                K::Permission,
                1,
                Some(1),
                "Cancelled: Continue? [y/n]".into()
            ),
            (5, K::Command, 1, Some(1), "make test".into()),
        ]
    );
    assert_eq!(
        f.requests(),
        vec![
            (T::BurstEnd, vec![2]),
            (T::BurstEnd, vec![3]),
            (T::Command, vec![5]),
            (T::FilesChanged, vec![]),
        ]
    );
    let burst = &f.steps[1];
    assert_eq!((burst.at, burst.end_at), (1002.0, Some(4002.0)));
    let StepDetail::FileChange { excerpt: Some(e) } = &burst.detail else {
        panic!("no excerpt: {burst:?}");
    };
    assert_eq!(e.lines().count(), 20);
    assert!(e.starts_with("line 11\n") && e.ends_with("line 30"));
    assert_eq!(f.steps[2].detail, StepDetail::FileChange { excerpt: None });
    assert_eq!(
        f.steps[4].detail,
        StepDetail::Command {
            command: "make test".into(),
            cwd: Some("/w".into()),
            exit_code: Some(2),
            source: CommandSource::Osc133,
        }
    );
    assert_eq!((f.steps[4].at, f.steps[4].end_at), (6800.0, Some(7000.0)));
}

#[test]
fn identical_prompts_both_count_when_not_echoes() {
    let mut f = Feed::new(RunMode::Structured);
    f.obs(
        1.0,
        Observation::PromptSent {
            text: "again".into(),
        },
    );
    f.obs(
        2.0,
        Observation::PromptSent {
            text: "again".into(),
        },
    );
    f.up(
        3.0,
        AgentUpdate::UserMessage {
            text: "again".into(),
        },
    );
    assert_eq!(
        f.table(),
        vec![
            (1, K::Message, 1, None, "again".into()),
            (2, K::Message, 2, None, "again".into()),
        ]
    );
}

#[test]
fn push_step_uses_current_turn() {
    let mut f = Feed::new(RunMode::Structured);
    let out = f.c.baseline(0.0);
    f.take(out);
    f.obs(1.0, Observation::PromptSent { text: "p".into() });
    let out = f.c.push_step(
        2.0,
        K::Rewind,
        "Rewind to step 1".into(),
        StepDetail::Rewind {
            to_seq: 1,
            safety_commit: "abc".into(),
        },
        Vec::new(),
        false,
    );
    assert_eq!(out.steps[0].step.seq, 3);
    assert_eq!(out.steps[0].step.prompt_seq, Some(2));
    assert!(out.snapshots.is_empty());
    assert_eq!(f.c.next_seq(), 4);
}
