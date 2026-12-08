//! Non-blocking event output for agent actors.
//!
//! An actor must keep taking commands while its event channel is full: the
//! daemon may be blocked sending a command (`stop`, a permission answer)
//! while it is not reading events, and an actor blocked in `events.send`
//! would then never read that command. So actors never await a send inside
//! their command loop: [`Outbox::push`] queues the event when the channel is
//! full, and the loop flushes the queue in a `select!` branch next to the
//! command branch. Ordering is preserved: once something is queued, later
//! events queue behind it.

use std::collections::VecDeque;

use tokio::sync::mpsc;
use tokio::sync::mpsc::error::TrySendError;

use crate::adapter::AgentEvent;

/// Queued events above which an actor stops reading more input from its
/// harness (back-pressure on the harness, never on commands).
pub(crate) const SOFT_CAP: usize = 1024;

/// Event sender with a local overflow queue.
#[derive(Debug)]
pub(crate) struct Outbox {
    tx: mpsc::Sender<AgentEvent>,
    queue: VecDeque<AgentEvent>,
    closed: bool,
}

impl Outbox {
    pub(crate) fn new(tx: mpsc::Sender<AgentEvent>) -> Self {
        Self {
            tx,
            queue: VecDeque::new(),
            closed: false,
        }
    }

    /// Sends `ev` now if the channel has room and nothing is queued, else
    /// queues it. Never waits. Events are dropped once the receiver is gone
    /// (daemon shutting down).
    pub(crate) fn push(&mut self, ev: AgentEvent) {
        if self.closed {
            return;
        }
        if !self.queue.is_empty() {
            self.queue.push_back(ev);
            return;
        }
        match self.tx.try_send(ev) {
            Ok(()) => {}
            Err(TrySendError::Full(ev)) => self.queue.push_back(ev),
            Err(TrySendError::Closed(_)) => self.closed = true,
        }
    }

    /// Events waiting for room in the channel.
    pub(crate) fn backlog(&self) -> usize {
        self.queue.len()
    }

    /// `true` while events wait for room.
    pub(crate) fn has_backlog(&self) -> bool {
        !self.queue.is_empty()
    }

    /// Waits for room, then sends as many queued events as fit. Meant as a
    /// `select!` branch guarded by [`Outbox::has_backlog`]; cancel-safe (an
    /// event leaves the queue only once it is in the channel).
    pub(crate) async fn flush(&mut self) {
        if self.queue.is_empty() {
            return;
        }
        match self.tx.reserve().await {
            Ok(permit) => {
                if let Some(ev) = self.queue.pop_front() {
                    permit.send(ev);
                }
            }
            Err(_) => {
                self.closed = true;
                self.queue.clear();
                return;
            }
        }
        while let Some(ev) = self.queue.pop_front() {
            match self.tx.try_send(ev) {
                Ok(()) => {}
                Err(TrySendError::Full(ev)) => {
                    self.queue.push_front(ev);
                    break;
                }
                Err(TrySendError::Closed(_)) => {
                    self.closed = true;
                    self.queue.clear();
                    break;
                }
            }
        }
    }

    /// Sends everything queued, waiting as long as needed. Only for the end
    /// of an actor, after its command channel is closed (nobody can be
    /// blocked sending it a command any more).
    pub(crate) async fn drain(&mut self) {
        while self.has_backlog() {
            self.flush().await;
        }
    }
}

#[cfg(test)]
mod tests {
    use forge_protocol::agent::AgentStatus;

    use super::*;

    fn ev(n: usize) -> AgentEvent {
        AgentEvent::Status(AgentStatus::Working, Some(n.to_string()))
    }

    #[tokio::test]
    async fn queues_when_full_and_keeps_order() {
        let (tx, mut rx) = mpsc::channel(2);
        let mut out = Outbox::new(tx);
        for i in 0..5 {
            out.push(ev(i));
        }
        assert_eq!(out.backlog(), 3, "push never waits");
        let mut got = Vec::new();
        while got.len() < 5 {
            tokio::select! {
                () = out.flush(), if out.has_backlog() => {}
                Some(e) = rx.recv() => got.push(e),
            }
        }
        assert_eq!(got, (0..5).map(ev).collect::<Vec<_>>());
        assert!(!out.has_backlog());
    }

    #[tokio::test]
    async fn closed_receiver_drops_events() {
        let (tx, rx) = mpsc::channel(1);
        let mut out = Outbox::new(tx);
        out.push(ev(0));
        out.push(ev(1));
        drop(rx);
        out.drain().await;
        out.push(ev(2));
        assert_eq!(out.backlog(), 0);
    }
}
