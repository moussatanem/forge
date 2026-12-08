//! Agent status state machine.
//!
//! One pure function, [`next`], decides every status change. Adapters only
//! report [`Transition`]s; they never set a status directly.

pub use forge_protocol::agent::AgentStatus;

/// Every status, for exhaustive tests and tables.
pub const ALL_STATUSES: [AgentStatus; 7] = [
    AgentStatus::Starting,
    AgentStatus::Working,
    AgentStatus::WaitingInput,
    AgentStatus::WaitingApproval,
    AgentStatus::Idle,
    AgentStatus::Error,
    AgentStatus::Done,
];

/// `true` when the agent is gone for good.
pub fn is_terminal(s: AgentStatus) -> bool {
    matches!(s, AgentStatus::Done)
}

/// Something that happened to an agent.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Transition {
    /// Handshake finished; the agent can take prompts.
    Ready,
    /// A prompt was sent.
    PromptSent,
    /// Output or a structured update arrived (PTY: bytes seen recently).
    Activity,
    /// The harness asked for permission.
    PermissionRequested,
    /// The last pending permission request was answered or withdrawn.
    PermissionResolved,
    /// The harness waits for user input (PTY prompt heuristics).
    InputRequested,
    /// The turn ended (end turn, cancelled, or PTY quiet period).
    TurnEnded,
    /// A turn or the handshake failed; the process may still be alive.
    Failed,
    /// The user asked to stop the agent.
    Stopped,
    /// The process exited. `clean` is a zero exit code.
    Exited {
        /// Zero exit status.
        clean: bool,
    },
}

impl Transition {
    /// Every transition, for exhaustive tests.
    pub const ALL: [Transition; 11] = [
        Transition::Ready,
        Transition::PromptSent,
        Transition::Activity,
        Transition::PermissionRequested,
        Transition::PermissionResolved,
        Transition::InputRequested,
        Transition::TurnEnded,
        Transition::Failed,
        Transition::Stopped,
        Transition::Exited { clean: true },
        Transition::Exited { clean: false },
    ];
}

/// A transition that makes no sense from the current status.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("invalid agent transition {transition:?} from {from:?}")]
pub struct InvalidTransition {
    /// Status before.
    pub from: AgentStatus,
    /// The refused transition.
    pub transition: Transition,
}

/// Computes the status after `t` happens in status `cur`.
pub fn next(cur: AgentStatus, t: Transition) -> Result<AgentStatus, InvalidTransition> {
    use AgentStatus as S;
    use Transition as T;
    let to = match (cur, t) {
        // Done is final; late exit reports are absorbed.
        (S::Done, T::Exited { .. } | T::Stopped) => S::Done,
        (S::Done, _) => {
            return Err(InvalidTransition {
                from: cur,
                transition: t,
            });
        }

        // Stop and exit work from anywhere else.
        (_, T::Stopped) => S::Done,
        (S::Error, T::Exited { .. }) => S::Error,
        (_, T::Exited { clean: true }) => S::Done,
        (_, T::Exited { clean: false }) => S::Error,
        (_, T::Failed) => S::Error,

        (S::Starting, T::Ready) => S::Idle,
        (S::Starting, T::Activity) => S::Starting,

        // A new prompt from a resting state (Error allows a retry).
        (S::Idle | S::WaitingInput | S::Error, T::PromptSent) => S::Working,

        (S::Working | S::Idle | S::WaitingInput, T::Activity) => S::Working,
        (S::WaitingApproval, T::Activity) => S::WaitingApproval,
        (S::Error, T::Activity) => S::Error,

        (S::Working | S::Idle | S::WaitingInput | S::WaitingApproval, T::PermissionRequested) => {
            S::WaitingApproval
        }
        (S::WaitingApproval, T::PermissionResolved) => S::Working,
        (S::Working | S::Idle, T::InputRequested) => S::WaitingInput,
        (S::WaitingInput, T::InputRequested) => S::WaitingInput,

        (S::Working | S::WaitingApproval | S::WaitingInput | S::Idle, T::TurnEnded) => S::Idle,
        (S::Error, T::TurnEnded) => S::Error,

        _ => {
            return Err(InvalidTransition {
                from: cur,
                transition: t,
            });
        }
    };
    Ok(to)
}

#[cfg(test)]
mod tests {
    use super::AgentStatus::{
        Done, Error as Err_, Idle, Starting, WaitingApproval as Appr, WaitingInput as Input,
        Working,
    };
    use super::*;

    /// Expected result for every (status, transition) pair; `None` = refused.
    /// Columns follow `Transition::ALL`.
    fn table(s: AgentStatus) -> [Option<AgentStatus>; 11] {
        let x = None;
        match s {
            //            Ready       Prompt       Activity     PermReq      PermRes      Input        TurnEnd      Failed       Stopped     Exit ok     Exit err
            Starting => [
                Some(Idle),
                x,
                Some(Starting),
                x,
                x,
                x,
                x,
                Some(Err_),
                Some(Done),
                Some(Done),
                Some(Err_),
            ],
            Working => [
                x,
                x,
                Some(Working),
                Some(Appr),
                x,
                Some(Input),
                Some(Idle),
                Some(Err_),
                Some(Done),
                Some(Done),
                Some(Err_),
            ],
            Input => [
                x,
                Some(Working),
                Some(Working),
                Some(Appr),
                x,
                Some(Input),
                Some(Idle),
                Some(Err_),
                Some(Done),
                Some(Done),
                Some(Err_),
            ],
            Appr => [
                x,
                x,
                Some(Appr),
                Some(Appr),
                Some(Working),
                x,
                Some(Idle),
                Some(Err_),
                Some(Done),
                Some(Done),
                Some(Err_),
            ],
            Idle => [
                x,
                Some(Working),
                Some(Working),
                Some(Appr),
                x,
                Some(Input),
                Some(Idle),
                Some(Err_),
                Some(Done),
                Some(Done),
                Some(Err_),
            ],
            Err_ => [
                x,
                Some(Working),
                Some(Err_),
                x,
                x,
                x,
                Some(Err_),
                Some(Err_),
                Some(Done),
                Some(Err_),
                Some(Err_),
            ],
            Done => [x, x, x, x, x, x, x, x, Some(Done), Some(Done), Some(Done)],
        }
    }

    #[test]
    fn exhaustive_table() {
        for s in ALL_STATUSES {
            let row = table(s);
            for (t, want) in Transition::ALL.into_iter().zip(row) {
                let got = next(s, t).ok();
                assert_eq!(got, want, "{s:?} + {t:?}");
            }
        }
    }

    #[test]
    fn errors_name_the_pair() {
        let e = next(Done, Transition::PromptSent).unwrap_err();
        assert_eq!(e.from, Done);
        assert_eq!(e.transition, Transition::PromptSent);
        assert!(e.to_string().contains("PromptSent"));
    }

    #[test]
    fn typical_acp_turn() {
        let mut s = Starting;
        for t in [
            Transition::Ready,
            Transition::PromptSent,
            Transition::Activity,
            Transition::PermissionRequested,
            Transition::PermissionResolved,
            Transition::TurnEnded,
            Transition::Stopped,
            Transition::Exited { clean: false },
        ] {
            s = next(s, t).unwrap();
        }
        assert_eq!(s, Done);
    }

    #[test]
    fn only_done_is_terminal() {
        for s in ALL_STATUSES {
            assert_eq!(is_terminal(s), s == Done);
        }
    }
}
