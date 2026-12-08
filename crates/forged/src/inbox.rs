//! The inbox: permission requests agents are blocked on, kept in daemon
//! memory (D-042), and the [`ApprovalGate`] seam that may answer them without
//! asking (in-memory `allowAlways` rules now, the Phase 7 policy engine
//! later).
//!
//! The inbox never talks to an agent itself. It decides *which* harness
//! option answers a request and returns an [`Answer`]; the agent manager
//! sends it. That keeps this module free of adapter types and easy to test.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};

use forge_protocol::agent::{AgentId, ToolKind};
use forge_protocol::event::Event;
use forge_protocol::inbox::{
    InboxDecision, InboxItem, InboxItemId, InboxKind, InboxOption, InboxOptionKind, InboxOutcome,
    InboxResolution, InboxResolvedBy,
};
use forge_protocol::rpc::{ErrorCode, RpcError};
use tokio::sync::broadcast;

use crate::session_mgr::lock;

/// Serialized size of `inbox.list` items listed in full; later items lose
/// their diff and excerpt so the reply fits in a frame.
pub(crate) const LIST_BYTES: usize = 512 * 1024;

/// Key of an `allowAlways` rule: agent, tool kind and what exactly the
/// request does. Matching is exact: no wildcards, no prefixes (D-042). A
/// request has a key only when it says what it does: a command, paths, or a
/// digest of the harness's raw tool input (all that are present take part).
/// The title alone is never enough.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) struct RuleKey {
    agent_id: AgentId,
    tool_kind: Option<ToolKind>,
    /// The exact command line (execute requests).
    command: Option<String>,
    /// The exact set of paths (sorted, deduplicated).
    paths: Option<Vec<String>>,
    /// Digest of the raw tool input, when the harness sent one.
    input_digest: Option<String>,
}

impl RuleKey {
    /// The rule an item would match, `None` when it cannot be keyed.
    pub(crate) fn of(item: &InboxItem, input_digest: Option<&str>) -> Option<Self> {
        let paths = item.paths.as_ref().filter(|p| !p.is_empty()).map(|p| {
            let mut p = p.clone();
            p.sort();
            p.dedup();
            p
        });
        if item.command.is_none() && paths.is_none() && input_digest.is_none() {
            return None;
        }
        Some(Self {
            agent_id: item.agent_id.clone(),
            tool_kind: item.tool_kind,
            command: item.command.clone(),
            paths,
            input_digest: input_digest.map(str::to_owned),
        })
    }
}

/// What a gate says about a request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Verdict {
    /// Answer it with the harness's allow option without asking.
    Allow,
    /// Put it in the inbox for the user.
    Ask,
}

/// Decides whether a permission request needs the user. The Phase 7 policy
/// engine plugs in here.
pub(crate) trait ApprovalGate: Send + Sync + std::fmt::Debug {
    /// Verdict for a new request (`key`: its rule key, when it has one).
    fn evaluate(&self, item: &InboxItem, key: Option<&RuleKey>) -> Verdict;
    /// The user chose `allowAlways` for a request with this key.
    fn allow_always(&self, key: &RuleKey);
    /// Drop everything remembered for an agent (it was removed).
    fn forget_agent(&self, agent: &AgentId);
}

/// In-memory `allowAlways` rules keyed by (agent, tool kind, exact
/// command/paths). Lost on daemon restart (D-035).
#[derive(Debug, Default)]
pub(crate) struct MemoryRules {
    rules: Mutex<HashSet<RuleKey>>,
}

impl ApprovalGate for MemoryRules {
    fn evaluate(&self, item: &InboxItem, key: Option<&RuleKey>) -> Verdict {
        match key {
            Some(k) if item.kind == InboxKind::Permission && lock(&self.rules).contains(k) => {
                Verdict::Allow
            }
            _ => Verdict::Ask,
        }
    }

    fn allow_always(&self, key: &RuleKey) {
        lock(&self.rules).insert(key.clone());
    }

    fn forget_agent(&self, agent: &AgentId) {
        lock(&self.rules).retain(|k| &k.agent_id != agent);
    }
}

/// An answer to send to an agent: one of the harness's own option ids.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Answer {
    pub(crate) agent_id: AgentId,
    /// Adapter request id (opaque here).
    pub(crate) req: u64,
    pub(crate) option_id: String,
}

#[derive(Debug)]
struct Pending {
    /// The item as shown to clients.
    item: InboxItem,
    /// The options the harness offered (the item may show fewer).
    options: Vec<InboxOption>,
    /// Its rule key, when it has one.
    key: Option<RuleKey>,
    req: u64,
}

impl Pending {
    fn allowed_by(&self, gate: &dyn ApprovalGate) -> bool {
        self.item.kind == InboxKind::Permission
            && gate.evaluate(&self.item, self.key.as_ref()) == Verdict::Allow
    }
}

/// Picks the harness option for an allow decision: allow-once, else
/// allow-always (logged, since the harness may then remember more than the
/// user asked for).
fn allow_option(options: &[InboxOption]) -> Option<&InboxOption> {
    if let Some(o) = options
        .iter()
        .find(|o| o.kind == InboxOptionKind::AllowOnce)
    {
        return Some(o);
    }
    let o = options
        .iter()
        .find(|o| o.kind == InboxOptionKind::AllowAlways)?;
    tracing::info!(
        option = %o.option_id,
        "harness offers no allow-once option; answering with its allow-always option"
    );
    Some(o)
}

/// Picks the harness option for a reject: reject-once, else reject-always.
fn reject_option(options: &[InboxOption]) -> Option<&InboxOption> {
    if let Some(o) = options
        .iter()
        .find(|o| o.kind == InboxOptionKind::RejectOnce)
    {
        return Some(o);
    }
    let o = options
        .iter()
        .find(|o| o.kind == InboxOptionKind::RejectAlways)?;
    tracing::info!(
        option = %o.option_id,
        "harness offers no reject-once option; answering with its reject-always option"
    );
    Some(o)
}

fn invalid_state(msg: impl Into<String>) -> RpcError {
    RpcError::new(ErrorCode::InvalidAgentState, msg)
}

fn resolved(item_id: InboxItemId, outcome: InboxOutcome, by: InboxResolvedBy) -> Event {
    Event::InboxItemResolved {
        item_id,
        resolution: InboxResolution { outcome, by },
    }
}

const ALLOWED: InboxOutcome = InboxOutcome::Decision {
    decision: InboxDecision::AllowOnce,
};

/// Told about every resolved item (the flight recorder). Called with the
/// inbox lock held: must not block or call back into the inbox.
pub(crate) type ResolvedObserver = Arc<dyn Fn(&InboxItem, &InboxResolution) + Send + Sync>;

/// Pending inbox items. Events go out on the `inbox` topic while the lock is
/// held, so they are ordered like the state changes.
pub(crate) struct Inbox {
    gate: Arc<dyn ApprovalGate>,
    items: Mutex<HashMap<InboxItemId, Pending>>,
    events: broadcast::Sender<Event>,
    observer: std::sync::OnceLock<ResolvedObserver>,
}

impl std::fmt::Debug for Inbox {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Inbox")
            .field("gate", &self.gate)
            .field("items", &lock(&self.items).len())
            .finish_non_exhaustive()
    }
}

impl Inbox {
    pub(crate) fn new(gate: Arc<dyn ApprovalGate>, events: broadcast::Sender<Event>) -> Self {
        Self {
            gate,
            items: Mutex::new(HashMap::new()),
            events,
            observer: std::sync::OnceLock::new(),
        }
    }

    /// Sets the observer of resolved items (once).
    pub(crate) fn set_observer(&self, f: ResolvedObserver) {
        let _ = self.observer.set(f);
    }

    fn publish(&self, event: Event) {
        // No subscribers is fine.
        let _ = self.events.send(event);
    }

    /// Publishes the resolution of `item` and tells the observer.
    fn resolve(&self, item: &InboxItem, outcome: InboxOutcome, by: InboxResolvedBy) {
        let ev = resolved(item.id.clone(), outcome, by);
        if let (Some(f), Event::InboxItemResolved { resolution, .. }) = (self.observer.get(), &ev) {
            f(item, resolution);
        }
        self.publish(ev);
    }

    /// A new permission request (`item.kind` = permission; `input_digest`
    /// from the harness, see [`RuleKey`]). Its content is capped to the size
    /// limits, and a request that cannot be keyed loses its `allowAlways`
    /// options. Returns the answer when the gate allowed it outright; the
    /// item is then announced and immediately resolved `by: rule`. Otherwise
    /// it waits in the inbox.
    pub(crate) fn request(
        &self,
        mut item: InboxItem,
        req: u64,
        input_digest: Option<&str>,
    ) -> Option<Answer> {
        // Keyed on the full request, before capping.
        let key = RuleKey::of(&item, input_digest);
        let options = item.options.clone();
        if key.is_none() {
            item.options
                .retain(|o| o.kind != InboxOptionKind::AllowAlways);
        }
        crate::limits::cap_item(&mut item);
        let mut items = lock(&self.items);
        if self.gate.evaluate(&item, key.as_ref()) == Verdict::Allow {
            if let Some(opt) = allow_option(&options) {
                let answer = Answer {
                    agent_id: item.agent_id.clone(),
                    req,
                    option_id: opt.option_id.clone(),
                };
                tracing::info!(item = %item.id, agent = %item.agent_id, "permission allowed by rule");
                self.publish(Event::InboxItemAdded { item: item.clone() });
                self.resolve(&item, ALLOWED, InboxResolvedBy::Rule);
                return Some(answer);
            }
            tracing::warn!(item = %item.id, "rule matched but the harness offers no allow option; asking");
        }
        self.publish(Event::InboxItemAdded { item: item.clone() });
        items.insert(
            item.id.clone(),
            Pending {
                item,
                options,
                key,
                req,
            },
        );
        None
    }

    /// A PTY agent seems to wait for an answer in its terminal (D-040).
    /// Callers clear the agent's earlier attention item first
    /// ([`Inbox::clear_attention`]).
    pub(crate) fn attention(&self, mut item: InboxItem) {
        crate::limits::cap_item(&mut item);
        let mut items = lock(&self.items);
        self.publish(Event::InboxItemAdded { item: item.clone() });
        items.insert(
            item.id.clone(),
            Pending {
                options: item.options.clone(),
                item,
                key: None,
                req: 0,
            },
        );
    }

    /// Pending items, oldest `blockedSince` first (ties by id, which is
    /// time-ordered). So the reply fits in a frame, items past
    /// [`LIST_BYTES`] of serialized size are listed without their diff and
    /// excerpt (flagged `truncated`; the `inboxItemAdded` event carried
    /// them in full).
    pub(crate) fn list(&self) -> Vec<InboxItem> {
        let mut v: Vec<InboxItem> = lock(&self.items).values().map(|p| p.item.clone()).collect();
        v.sort_by(|a, b| {
            a.blocked_since
                .total_cmp(&b.blocked_since)
                .then_with(|| a.id.cmp(&b.id))
        });
        let mut bytes = 0usize;
        for item in &mut v {
            bytes += serde_json::to_vec(&*item).map_or(0, |j| j.len());
            if bytes > LIST_BYTES && (item.diff.is_some() || item.excerpt.is_some()) {
                bytes -= serde_json::to_vec(&*item).map_or(0, |j| j.len());
                item.diff = None;
                item.excerpt = None;
                item.truncated = Some(true);
                bytes += serde_json::to_vec(&*item).map_or(0, |j| j.len());
            }
        }
        v
    }

    /// Number of pending items for `agent`.
    pub(crate) fn pending_for(&self, agent: &AgentId) -> usize {
        lock(&self.items)
            .values()
            .filter(|p| &p.item.agent_id == agent)
            .count()
    }

    /// The user's answer. Returns the answers to send: the item's own first,
    /// then other pending items a new `allowAlways` rule now covers (resolved
    /// `by: rule`).
    pub(crate) fn respond(
        &self,
        item_id: &InboxItemId,
        decision: InboxDecision,
    ) -> Result<Vec<Answer>, RpcError> {
        let mut items = lock(&self.items);
        let pending = items
            .get(item_id)
            .ok_or_else(|| invalid_state(format!("no pending inbox item {item_id}")))?;
        if pending.item.kind == InboxKind::Attention {
            return Err(invalid_state(
                "attention items are answered in the agent's terminal",
            ));
        }
        if decision == InboxDecision::AllowAlways && pending.key.is_none() {
            return Err(invalid_state(
                "this request cannot be remembered (no command, paths or input to match); \
                 allow it once instead",
            ));
        }
        let opt = match decision {
            InboxDecision::AllowOnce | InboxDecision::AllowAlways => allow_option(&pending.options),
            InboxDecision::Reject => reject_option(&pending.options),
        }
        .ok_or_else(|| {
            invalid_state(format!(
                "the harness offers no option for {decision:?} on this request"
            ))
        })?;
        let first = Answer {
            agent_id: pending.item.agent_id.clone(),
            req: pending.req,
            option_id: opt.option_id.clone(),
        };
        let Some(pending) = items.remove(item_id) else {
            return Err(invalid_state(format!("no pending inbox item {item_id}")));
        };
        self.resolve(
            &pending.item,
            InboxOutcome::Decision { decision },
            InboxResolvedBy::User,
        );
        let mut answers = vec![first];
        if decision == InboxDecision::AllowAlways
            && let Some(key) = &pending.key
        {
            self.gate.allow_always(key);
            let covered: Vec<InboxItemId> = items
                .values()
                .filter(|p| p.allowed_by(self.gate.as_ref()) && allow_option(&p.options).is_some())
                .map(|p| p.item.id.clone())
                .collect();
            for id in covered {
                let Some(p) = items.remove(&id) else { continue };
                if let Some(opt) = allow_option(&p.options) {
                    answers.push(Answer {
                        agent_id: p.item.agent_id.clone(),
                        req: p.req,
                        option_id: opt.option_id.clone(),
                    });
                }
                self.resolve(&p.item, ALLOWED, InboxResolvedBy::Rule);
            }
        }
        Ok(answers)
    }

    /// The harness withdrew request `req` of `agent`. Returns whether an item
    /// was pending for it.
    pub(crate) fn cancel_req(&self, agent: &AgentId, req: u64) -> bool {
        let mut items = lock(&self.items);
        let id = items
            .values()
            .find(|p| {
                &p.item.agent_id == agent && p.item.kind == InboxKind::Permission && p.req == req
            })
            .map(|p| p.item.id.clone());
        match id {
            Some(id) => {
                if let Some(p) = items.remove(&id) {
                    self.resolve(&p.item, InboxOutcome::Cancelled, InboxResolvedBy::Cancel);
                }
                true
            }
            None => false,
        }
    }

    /// Resolve `agent`'s attention items as cancelled (the prompt is gone
    /// or replaced). Returns how many there were.
    pub(crate) fn clear_attention(&self, agent: &AgentId) -> usize {
        let mut items = lock(&self.items);
        let ids: Vec<InboxItemId> = items
            .values()
            .filter(|p| &p.item.agent_id == agent && p.item.kind == InboxKind::Attention)
            .map(|p| p.item.id.clone())
            .collect();
        for id in &ids {
            if let Some(p) = items.remove(id) {
                self.resolve(&p.item, InboxOutcome::Cancelled, InboxResolvedBy::Cancel);
            }
        }
        ids.len()
    }

    /// Resolve every pending item of `agent` as cancelled (turn cancel, stop,
    /// exit, removal). Returns how many there were.
    pub(crate) fn cancel_agent(&self, agent: &AgentId) -> usize {
        let mut items = lock(&self.items);
        let mut ids: Vec<(f64, InboxItemId)> = items
            .values()
            .filter(|p| &p.item.agent_id == agent)
            .map(|p| (p.item.blocked_since, p.item.id.clone()))
            .collect();
        ids.sort_by(|a, b| a.0.total_cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
        for (_, id) in &ids {
            if let Some(p) = items.remove(id) {
                self.resolve(&p.item, InboxOutcome::Cancelled, InboxResolvedBy::Cancel);
            }
        }
        ids.len()
    }

    /// The agent is gone for good: cancel its items and forget its rules.
    pub(crate) fn forget_agent(&self, agent: &AgentId) {
        self.cancel_agent(agent);
        self.gate.forget_agent(agent);
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;

    fn opt(id: &str, kind: InboxOptionKind) -> InboxOption {
        InboxOption {
            option_id: id.into(),
            name: id.into(),
            kind,
        }
    }

    fn all_options() -> Vec<InboxOption> {
        vec![
            opt("ao", InboxOptionKind::AllowOnce),
            opt("aa", InboxOptionKind::AllowAlways),
            opt("ro", InboxOptionKind::RejectOnce),
            opt("ra", InboxOptionKind::RejectAlways),
        ]
    }

    fn item(id: &str, agent: &str, since: f64, command: &str) -> InboxItem {
        InboxItem {
            id: id.into(),
            agent_id: agent.into(),
            kind: InboxKind::Permission,
            blocked_since: since,
            title: format!("Run {command}"),
            tool_call_id: Some("t".into()),
            tool_kind: Some(ToolKind::Execute),
            command: Some(command.into()),
            paths: None,
            diff: None,
            options: all_options(),
            excerpt: None,
            truncated: None,
        }
    }

    fn inbox() -> (Inbox, broadcast::Receiver<Event>) {
        let (tx, rx) = broadcast::channel(64);
        (Inbox::new(Arc::new(MemoryRules::default()), tx), rx)
    }

    fn drain(rx: &mut broadcast::Receiver<Event>) -> Vec<Event> {
        let mut v = Vec::new();
        while let Ok(e) = rx.try_recv() {
            v.push(e);
        }
        v
    }

    #[test]
    fn list_sorted_by_blocked_since() {
        let (ib, _rx) = inbox();
        assert!(ib.request(item("c", "a1", 30.0, "x"), 1, None).is_none());
        assert!(ib.request(item("a", "a1", 10.0, "y"), 2, None).is_none());
        assert!(ib.request(item("b", "a2", 20.0, "z"), 3, None).is_none());
        let ids: Vec<String> = ib.list().into_iter().map(|i| i.id.0).collect();
        assert_eq!(ids, ["a", "b", "c"]);
        assert_eq!(ib.pending_for(&"a1".into()), 2);
    }

    #[test]
    fn decisions_map_to_harness_options() {
        let (ib, mut rx) = inbox();
        ib.request(item("1", "a", 1.0, "x"), 7, None);
        ib.request(item("2", "a", 2.0, "y"), 8, None);
        let a = ib.respond(&"1".into(), InboxDecision::AllowOnce).unwrap();
        assert_eq!(
            a,
            [Answer {
                agent_id: "a".into(),
                req: 7,
                option_id: "ao".into()
            }]
        );
        let r = ib.respond(&"2".into(), InboxDecision::Reject).unwrap();
        assert_eq!(r[0].option_id, "ro");
        assert!(ib.list().is_empty());
        let ev = drain(&mut rx);
        assert_eq!(ev.len(), 4);
        assert!(matches!(
            &ev[3],
            Event::InboxItemResolved { item_id, resolution: InboxResolution { by: InboxResolvedBy::User, outcome: InboxOutcome::Decision { decision: InboxDecision::Reject } } } if item_id.0 == "2"
        ));
    }

    #[test]
    fn fallbacks_when_once_options_missing() {
        let (ib, _rx) = inbox();
        let mut i = item("1", "a", 1.0, "x");
        i.options = vec![
            opt("aa", InboxOptionKind::AllowAlways),
            opt("ra", InboxOptionKind::RejectAlways),
        ];
        let mut j = i.clone();
        j.id = "2".into();
        ib.request(i, 1, None);
        ib.request(j, 2, None);
        assert_eq!(
            ib.respond(&"1".into(), InboxDecision::AllowOnce).unwrap()[0].option_id,
            "aa"
        );
        assert_eq!(
            ib.respond(&"2".into(), InboxDecision::Reject).unwrap()[0].option_id,
            "ra"
        );
        // No matching option at all: refused, item stays.
        let mut k = item("3", "a", 1.0, "x");
        k.options = vec![opt("ro", InboxOptionKind::RejectOnce)];
        ib.request(k, 3, None);
        let e = ib
            .respond(&"3".into(), InboxDecision::AllowOnce)
            .unwrap_err();
        assert_eq!(e.error_code(), Some(ErrorCode::InvalidAgentState));
        assert_eq!(ib.list().len(), 1);
    }

    #[test]
    fn allow_always_answers_once_and_remembers_exactly() {
        let (ib, mut rx) = inbox();
        ib.request(item("1", "a", 1.0, "make test"), 1, None);
        // Same request already pending from the same agent, plus look-alikes.
        ib.request(item("2", "a", 2.0, "make test"), 2, None);
        ib.request(item("3", "a", 3.0, "make test2"), 3, None);
        ib.request(item("4", "b", 4.0, "make test"), 4, None);
        let answers = ib.respond(&"1".into(), InboxDecision::AllowAlways).unwrap();
        // Answered with allow_once, and the identical pending one too.
        assert_eq!(
            answers
                .iter()
                .map(|a| (a.req, a.option_id.as_str()))
                .collect::<Vec<_>>(),
            [(1, "ao"), (2, "ao")]
        );
        let left: Vec<String> = ib.list().into_iter().map(|i| i.id.0).collect();
        assert_eq!(left, ["3", "4"]);
        drain(&mut rx);

        // A later identical request is answered by the rule.
        let a = ib
            .request(item("5", "a", 5.0, "make test"), 9, None)
            .unwrap();
        assert_eq!((a.req, a.option_id.as_str()), (9, "ao"));
        let ev = drain(&mut rx);
        assert!(matches!(&ev[0], Event::InboxItemAdded { item } if item.id.0 == "5"));
        assert!(matches!(
            &ev[1],
            Event::InboxItemResolved {
                resolution: InboxResolution {
                    by: InboxResolvedBy::Rule,
                    ..
                },
                ..
            }
        ));
        // Different kind, same command: still asks.
        let mut other = item("6", "a", 6.0, "make test");
        other.tool_kind = Some(ToolKind::Edit);
        assert!(ib.request(other, 10, None).is_none());

        // Forgetting the agent drops its rules and items.
        ib.forget_agent(&"a".into());
        assert!(
            ib.request(item("7", "a", 7.0, "make test"), 11, None)
                .is_none()
        );
    }

    #[test]
    fn rule_keys_by_paths_and_digest() {
        let mut a = item("1", "x", 1.0, "c");
        a.command = None;
        a.tool_kind = Some(ToolKind::Edit);
        a.paths = Some(vec!["/b".into(), "/a".into()]);
        let mut b = a.clone();
        b.paths = Some(vec!["/a".into(), "/b".into()]);
        assert_eq!(RuleKey::of(&a, None), RuleKey::of(&b, None));
        b.paths = Some(vec!["/a".into()]);
        assert_ne!(RuleKey::of(&a, None), RuleKey::of(&b, None));
        // The digest takes part whenever present.
        assert_ne!(RuleKey::of(&a, Some("d1")), RuleKey::of(&a, Some("d2")));
        assert_ne!(RuleKey::of(&a, Some("d1")), RuleKey::of(&a, None));
        // No command, no paths: only a digest makes a key; the title never
        // does.
        let mut t1 = a.clone();
        t1.paths = None;
        assert_eq!(RuleKey::of(&t1, None), None);
        let mut t2 = t1.clone();
        t2.title = "other".into();
        assert_eq!(RuleKey::of(&t1, Some("d")), RuleKey::of(&t2, Some("d")));
        t2.paths = Some(vec![]);
        assert_eq!(RuleKey::of(&t2, None), None);
    }

    #[test]
    fn unkeyable_requests_cannot_be_remembered() {
        let (ib, mut rx) = inbox();
        let mut i = item("1", "a", 1.0, "x");
        i.command = None;
        i.title = "Do something".into();
        ib.request(i.clone(), 1, None);
        // allowAlways is not offered and refused.
        let listed = &ib.list()[0];
        assert!(
            listed
                .options
                .iter()
                .all(|o| o.kind != InboxOptionKind::AllowAlways)
        );
        let ev = drain(&mut rx);
        assert!(matches!(&ev[0], Event::InboxItemAdded { item }
            if item.options.iter().all(|o| o.kind != InboxOptionKind::AllowAlways)));
        let e = ib
            .respond(&"1".into(), InboxDecision::AllowAlways)
            .unwrap_err();
        assert_eq!(e.error_code(), Some(ErrorCode::InvalidAgentState));
        // Allowing once still works, with the harness's own options.
        let a = ib.respond(&"1".into(), InboxDecision::AllowOnce).unwrap();
        assert_eq!(a[0].option_id, "ao");

        // With a digest it can be remembered, and only identical input
        // matches.
        let mut j = i.clone();
        j.id = "2".into();
        ib.request(j.clone(), 2, Some("abc"));
        assert!(
            ib.list()[0]
                .options
                .iter()
                .any(|o| o.kind == InboxOptionKind::AllowAlways)
        );
        ib.respond(&"2".into(), InboxDecision::AllowAlways).unwrap();
        j.id = "3".into();
        assert!(ib.request(j.clone(), 3, Some("abc")).is_some());
        j.id = "4".into();
        assert!(ib.request(j.clone(), 4, Some("abd")).is_none());
        j.id = "5".into();
        assert!(ib.request(j, 5, None).is_none());
    }

    #[test]
    fn list_fits_a_frame() {
        let (ib, _rx) = inbox();
        for n in 0..8 {
            let mut i = item(&n.to_string(), "a", f64::from(n), "x");
            i.excerpt = Some("e".repeat(200 * 1024));
            ib.attention(i);
        }
        let list = ib.list();
        assert_eq!(list.len(), 8);
        let size = serde_json::to_vec(&list).unwrap().len();
        assert!(size < forge_protocol::frame::MAX_FRAME_LEN, "{size}");
        assert!(list[0].excerpt.is_some());
        assert_eq!(list[7].excerpt, None);
        assert_eq!(list[7].truncated, Some(true));
    }

    #[test]
    fn unknown_and_attention_items_refused() {
        let (ib, _rx) = inbox();
        let e = ib
            .respond(&"nope".into(), InboxDecision::AllowOnce)
            .unwrap_err();
        assert_eq!(e.error_code(), Some(ErrorCode::InvalidAgentState));
        let mut at = item("at", "a", 1.0, "x");
        at.kind = InboxKind::Attention;
        at.options.clear();
        ib.attention(at);
        let e = ib
            .respond(&"at".into(), InboxDecision::AllowOnce)
            .unwrap_err();
        assert_eq!(e.error_code(), Some(ErrorCode::InvalidAgentState));
        assert_eq!(ib.list().len(), 1);
        // Clearing touches only attention items of that agent.
        ib.request(item("p", "a", 2.0, "y"), 1, None);
        assert_eq!(ib.clear_attention(&AgentId("b".into())), 0);
        assert_eq!(ib.clear_attention(&AgentId("a".into())), 1);
        let left: Vec<String> = ib.list().into_iter().map(|i| i.id.0).collect();
        assert_eq!(left, ["p"]);
    }

    #[test]
    fn cancellation() {
        let (ib, mut rx) = inbox();
        ib.request(item("1", "a", 1.0, "x"), 1, None);
        ib.request(item("2", "a", 2.0, "y"), 2, None);
        ib.request(item("3", "b", 3.0, "z"), 3, None);
        assert!(ib.cancel_req(&"a".into(), 2));
        assert!(!ib.cancel_req(&"a".into(), 2));
        assert!(!ib.cancel_req(&"b".into(), 1));
        assert_eq!(ib.cancel_agent(&"a".into()), 1);
        assert_eq!(ib.list().len(), 1);
        let cancelled = drain(&mut rx)
            .into_iter()
            .filter(|e| {
                matches!(
                    e,
                    Event::InboxItemResolved {
                        resolution: InboxResolution {
                            outcome: InboxOutcome::Cancelled,
                            by: InboxResolvedBy::Cancel
                        },
                        ..
                    }
                )
            })
            .count();
        assert_eq!(cancelled, 2);
        // Answering a cancelled item is refused.
        let e = ib
            .respond(&"1".into(), InboxDecision::AllowOnce)
            .unwrap_err();
        assert_eq!(e.error_code(), Some(ErrorCode::InvalidAgentState));
    }
}
