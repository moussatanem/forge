//! Size caps for what agents produce, so every transcript update, inbox item
//! and `agent.get` page fits in one frame (`MAX_FRAME_LEN`, 1 MiB).
//!
//! Each update or item gets a text budget of [`UPDATE_MAX_TEXT_BYTES`]
//! shared by all its strings, consumed in field order. A string that does
//! not fit is cut at a character boundary and ends with a visible
//! [marker](marker) (paths are never cut: a path list keeps only the
//! entries that fit whole); list entries past the budget are dropped; a diff whose
//! texts do not fit is dropped whole (replaced by a text notice in a
//! transcript update, removed from an inbox item). Anything cut is flagged
//! `truncated` on the wire.
//!
//! The budget counts raw UTF-8 bytes, but JSON escaping can grow a string
//! up to six times (control characters). The serialized size is therefore
//! checked afterwards, and the cap is retried with smaller budgets until it
//! fits [`MAX_UPDATE_JSON`]; a budget of zero always fits.

use forge_protocol::agent::{
    AgentUpdate, FileDiff, PlanEntry, ToolCallLocation, ToolContent, UPDATE_MAX_TEXT_BYTES,
};
use forge_protocol::inbox::InboxItem;

/// Largest serialized update or inbox item, in bytes. Together with an
/// `agent.get` page budget (`AGENT_GET_PAGE_BYTES`, 512 KiB) and the agent
/// info it stays well below `MAX_FRAME_LEN`.
pub(crate) const MAX_UPDATE_JSON: usize = UPDATE_MAX_TEXT_BYTES as usize + 128 * 1024;
/// Budgets tried in turn until the serialized form fits.
const BUDGETS: [usize; 4] = [UPDATE_MAX_TEXT_BYTES as usize, 64 * 1024, 8 * 1024, 0];
/// Budget charged per list entry on top of its strings (JSON structure).
const ENTRY_COST: usize = 32;
/// Longest id (tool call id), cut on its own so it stays stable across
/// updates of the same call.
const MAX_ID_BYTES: usize = 1024;

/// Text appended to a string that was cut.
pub(crate) fn marker(omitted: usize) -> String {
    format!("\n[truncated: {omitted} more bytes]")
}

/// Largest index `<= i` on a char boundary of `s`.
fn floor_boundary(s: &str, mut i: usize) -> usize {
    if i >= s.len() {
        return s.len();
    }
    while !s.is_char_boundary(i) {
        i -= 1;
    }
    i
}

/// Cuts `s` to at most `max` bytes plus a marker. Returns whether it cut.
fn cut_to(s: &mut String, max: usize) -> bool {
    if s.len() <= max {
        return false;
    }
    let keep = floor_boundary(s, max);
    let omitted = s.len() - keep;
    s.truncate(keep);
    s.push_str(&marker(omitted));
    true
}

/// A shared text budget for one update or item.
#[derive(Debug)]
struct Budget {
    left: usize,
    cut: bool,
}

impl Budget {
    fn new(bytes: usize) -> Self {
        Self {
            left: bytes,
            cut: false,
        }
    }

    fn charge(&mut self, n: usize) {
        self.left = self.left.saturating_sub(n);
    }

    fn text(&mut self, s: &mut String) {
        let n = s.len();
        if cut_to(s, self.left) {
            self.cut = true;
        }
        self.charge(n);
    }

    fn opt_text(&mut self, s: &mut Option<String>) {
        if let Some(s) = s {
            self.text(s);
        }
    }

    fn id(&mut self, s: &mut String) {
        self.cut |= cut_to(s, MAX_ID_BYTES);
        self.charge(s.len());
    }

    /// Keeps the entries that start within the budget, capping each with
    /// `each`; drops the rest.
    fn list<T>(&mut self, v: &mut Vec<T>, mut each: impl FnMut(&mut Self, &mut T)) {
        let mut keep = v.len();
        for (i, item) in v.iter_mut().enumerate() {
            if self.left == 0 {
                keep = i;
                break;
            }
            self.charge(ENTRY_COST);
            each(self, item);
        }
        if keep < v.len() {
            v.truncate(keep);
            self.cut = true;
        }
    }

    /// Keeps the leading entries that fit whole (paths must never be cut:
    /// a cut path names another file); drops the rest.
    fn whole_list<T>(&mut self, v: &mut Vec<T>, size: impl Fn(&T) -> usize) {
        let mut keep = 0;
        for item in v.iter() {
            let n = size(item) + ENTRY_COST;
            if n > self.left {
                break;
            }
            self.charge(n);
            keep += 1;
        }
        if keep < v.len() {
            v.truncate(keep);
            self.cut = true;
        }
    }

    fn paths(&mut self, v: &mut Vec<String>) {
        self.whole_list(v, String::len);
    }

    fn locations(&mut self, v: &mut Vec<ToolCallLocation>) {
        self.whole_list(v, |l| l.path.len());
    }

    /// `true` when the diff (path and texts) fits whole and is charged;
    /// `false` when the caller must drop it.
    fn diff(&mut self, d: &FileDiff) -> bool {
        let size = d.path.len() + d.new_text.len() + d.old_text.as_ref().map_or(0, String::len);
        if size > self.left {
            self.cut = true;
            return false;
        }
        self.charge(size);
        true
    }

    /// Tool call content: entries past the budget go; a diff that does not
    /// fit becomes a short text notice naming the file.
    fn content(&mut self, v: &mut Vec<ToolContent>) {
        let mut keep = v.len();
        for (i, c) in v.iter_mut().enumerate() {
            if self.left == 0 {
                keep = i;
                break;
            }
            self.charge(ENTRY_COST);
            let notice = match c {
                ToolContent::Text { text } => {
                    self.text(text);
                    None
                }
                ToolContent::Diff(d) => {
                    let size = d.new_text.len() + d.old_text.as_ref().map_or(0, String::len);
                    (!self.diff(d)).then(|| {
                        let mut path = d.path.clone();
                        cut_to(&mut path, MAX_ID_BYTES);
                        let text =
                            format!("[diff of {path} omitted: {size} bytes exceed the size limit]");
                        self.charge(text.len());
                        ToolContent::Text { text }
                    })
                }
            };
            if let Some(n) = notice {
                *c = n;
            }
        }
        if keep < v.len() {
            v.truncate(keep);
            self.cut = true;
        }
    }

    fn plan_entry(&mut self, e: &mut PlanEntry) {
        self.text(&mut e.content);
    }
}

fn cap_update_with(update: &mut AgentUpdate, budget: usize) -> bool {
    let mut b = Budget::new(budget);
    match update {
        AgentUpdate::UserMessage { text }
        | AgentUpdate::AgentMessageChunk { text }
        | AgentUpdate::ThoughtChunk { text }
        | AgentUpdate::Stderr { text } => b.text(text),
        AgentUpdate::ToolCall(tc) => {
            b.id(&mut tc.tool_call_id);
            b.text(&mut tc.title);
            b.locations(&mut tc.locations);
            b.content(&mut tc.content);
        }
        AgentUpdate::ToolCallUpdate(u) => {
            b.id(&mut u.tool_call_id);
            b.opt_text(&mut u.title);
            if let Some(l) = &mut u.locations {
                b.locations(l);
            }
            if let Some(c) = &mut u.content {
                b.content(c);
            }
        }
        AgentUpdate::Plan { entries } => b.list(entries, Budget::plan_entry),
        AgentUpdate::FilesChanged { paths } => b.paths(paths),
        AgentUpdate::Usage(u) => {
            if let Some(c) = &mut u.cost {
                b.text(&mut c.currency);
            }
        }
    }
    b.cut
}

fn json_len<T: serde::Serialize>(v: &T) -> usize {
    serde_json::to_vec(v).map_or(usize::MAX, |v| v.len())
}

/// Caps one transcript update. Returns the update, whether anything was
/// cut, and its serialized size.
pub(crate) fn cap_update(update: AgentUpdate) -> (AgentUpdate, bool, usize) {
    let mut cut_any = false;
    for budget in BUDGETS {
        let mut u = update.clone();
        let cut = cap_update_with(&mut u, budget);
        let len = json_len(&u);
        if len <= MAX_UPDATE_JSON || budget == 0 {
            return (u, cut || cut_any, len);
        }
        cut_any = true;
    }
    // Unreachable: the zero budget always returns.
    let len = json_len(&update);
    (update, true, len)
}

fn cap_item_with(item: &mut InboxItem, budget: usize) -> bool {
    let mut b = Budget::new(budget);
    b.text(&mut item.title);
    if let Some(id) = &mut item.tool_call_id {
        b.id(id);
    }
    b.opt_text(&mut item.command);
    if let Some(p) = &mut item.paths {
        b.paths(p);
    }
    b.list(&mut item.options, |b, o| {
        b.id(&mut o.option_id);
        b.text(&mut o.name);
    });
    if let Some(d) = &item.diff
        && !b.diff(d)
    {
        item.diff = None;
    }
    b.opt_text(&mut item.excerpt);
    b.cut
}

/// Caps an inbox item in place (see the module docs); sets its
/// `truncated` flag when anything was cut.
pub(crate) fn cap_item(item: &mut InboxItem) {
    let orig = item.clone();
    for budget in BUDGETS {
        let mut it = orig.clone();
        let cut = cap_item_with(&mut it, budget);
        if json_len(&it) <= MAX_UPDATE_JSON || budget == 0 {
            if cut || budget < BUDGETS[0] {
                it.truncated = Some(true);
            }
            *item = it;
            return;
        }
    }
}

// `workspace.diff` budgets (D-048, D-054): a diff reply always stays well
// under the 1 MiB frame. Files past the budgets are listed without hunks
// and flagged `truncated`; the client fetches them one by one with `paths`.

/// Most files in one diff reply.
pub(crate) const DIFF_MAX_FILES: usize = 2000;
/// Serialized size of the file entries (without hunks) in one diff reply.
pub(crate) const DIFF_MAX_META_JSON: usize = 384 * 1024;
/// Serialized size of all hunks in one diff reply.
pub(crate) const DIFF_MAX_HUNKS_JSON: usize = 512 * 1024;
/// Largest patch of one file (raw bytes) that is sent with hunks.
pub(crate) const DIFF_FILE_MAX_BYTES: usize = 256 * 1024;
/// Most hunk lines of one file that are sent.
pub(crate) const DIFF_FILE_MAX_LINES: usize = 5000;
/// Most bytes of `git diff -p` output read per request (counts of the files
/// past it are unknown and they are flagged `truncated`).
pub(crate) const DIFF_PATCH_READ_BYTES: usize = 16 * 1024 * 1024;
/// Most bytes of `git diff --name-status` / `ls-files` output read.
pub(crate) const DIFF_LIST_READ_BYTES: usize = 4 * 1024 * 1024;
/// Most bytes read from untracked files per request (to count their
/// lines); later untracked files are flagged `truncated`.
pub(crate) const DIFF_UNTRACKED_READ_BYTES: usize = 8 * 1024 * 1024;
/// Most entries in `workspace.diff {paths}`.
pub(crate) const DIFF_MAX_PATHS: usize = 2000;

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use forge_protocol::agent::{ToolCall, ToolCallStatus, ToolKind};
    use forge_protocol::inbox::{InboxKind, InboxOption, InboxOptionKind};

    use super::*;

    const CAP: usize = UPDATE_MAX_TEXT_BYTES as usize;

    #[test]
    fn small_updates_are_untouched() {
        let u = AgentUpdate::AgentMessageChunk { text: "hi".into() };
        let (got, cut, len) = cap_update(u.clone());
        assert_eq!(got, u);
        assert!(!cut);
        assert_eq!(len, json_len(&u));
    }

    #[test]
    fn long_text_is_cut_on_a_char_boundary() {
        let text = "é".repeat(CAP); // 2 bytes each: twice the cap
        let (got, cut, len) = cap_update(AgentUpdate::Stderr { text });
        assert!(cut);
        assert!(len <= MAX_UPDATE_JSON);
        let AgentUpdate::Stderr { text } = got else {
            panic!()
        };
        assert!(text.ends_with(&marker(CAP)), "{}", &text[text.len() - 40..]);
        assert!(text.len() < CAP + 64);
    }

    #[test]
    fn escaped_text_still_fits() {
        // Control characters expand six times in JSON.
        let text = "\u{1}".repeat(CAP);
        let (_, cut, len) = cap_update(AgentUpdate::AgentMessageChunk { text });
        assert!(cut);
        assert!(len <= MAX_UPDATE_JSON, "{len}");
    }

    #[test]
    fn huge_diff_is_replaced_by_a_notice() {
        let big = "x".repeat(3 * CAP);
        let tc = ToolCall {
            tool_call_id: "t".into(),
            title: "Write big.txt".into(),
            tool_kind: ToolKind::Edit,
            status: ToolCallStatus::Pending,
            locations: vec![ToolCallLocation {
                path: "/w/big.txt".into(),
                line: None,
            }],
            content: vec![
                ToolContent::Diff(FileDiff {
                    path: "/w/big.txt".into(),
                    old_text: Some(big.clone()),
                    new_text: big,
                }),
                ToolContent::Diff(FileDiff {
                    path: "/w/small.txt".into(),
                    old_text: None,
                    new_text: "s".into(),
                }),
            ],
            command: None,
        };
        let (got, cut, len) = cap_update(AgentUpdate::ToolCall(tc));
        assert!(cut);
        assert!(len < 4096, "{len}");
        let AgentUpdate::ToolCall(tc) = got else {
            panic!()
        };
        assert!(matches!(&tc.content[0], ToolContent::Text { text }
            if text.contains("/w/big.txt") && text.contains("omitted")));
        // Smaller diffs that fit are kept.
        assert!(matches!(&tc.content[1], ToolContent::Diff(d) if d.new_text == "s"));
        assert_eq!(tc.title, "Write big.txt");
    }

    #[test]
    fn long_lists_are_shortened() {
        let paths: Vec<String> = (0..20_000).map(|i| format!("/w/{i:0>40}")).collect();
        let (got, cut, len) = cap_update(AgentUpdate::FilesChanged { paths });
        assert!(cut);
        assert!(len <= MAX_UPDATE_JSON);
        let AgentUpdate::FilesChanged { paths } = got else {
            panic!()
        };
        assert!(!paths.is_empty() && paths.len() < 20_000);
        assert!(paths.iter().all(|p| p.len() == 43), "entries are whole");
    }

    fn item() -> InboxItem {
        InboxItem {
            id: "i".into(),
            agent_id: "a".into(),
            kind: InboxKind::Permission,
            blocked_since: 1.0,
            title: "Edit".into(),
            tool_call_id: Some("t".into()),
            tool_kind: Some(ToolKind::Edit),
            command: None,
            paths: Some(vec!["/w/a".into()]),
            diff: Some(FileDiff {
                path: "/w/a".into(),
                old_text: None,
                new_text: "new".into(),
            }),
            options: vec![InboxOption {
                option_id: "o".into(),
                name: "Allow".into(),
                kind: InboxOptionKind::AllowOnce,
            }],
            excerpt: None,
            truncated: None,
        }
    }

    #[test]
    fn inbox_items_drop_huge_diffs_and_cut_excerpts() {
        let mut it = item();
        cap_item(&mut it);
        assert_eq!(it, item());

        let mut it = item();
        it.diff.as_mut().unwrap().new_text = "x".repeat(2 * CAP);
        cap_item(&mut it);
        assert_eq!(it.diff, None);
        assert_eq!(it.truncated, Some(true));
        assert_eq!(it.paths, item().paths);
        assert!(json_len(&it) < 4096);

        let mut it = item();
        it.diff = None;
        it.excerpt = Some("q".repeat(2 * CAP));
        cap_item(&mut it);
        assert_eq!(it.truncated, Some(true));
        assert!(it.excerpt.unwrap().ends_with("more bytes]"));
        assert!(json_len(&item()) <= MAX_UPDATE_JSON);
    }
}
