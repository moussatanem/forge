//! Text helpers: UTF-8-safe truncation and step text caps.

use forge_protocol::recorder::{StepDetail, StepInfo};

/// Marker appended to text cut by [`truncate`].
pub const TRUNCATION_MARKER: &str = "…";

/// Largest char boundary of `s` at or below `max`.
pub(crate) fn floor_boundary(s: &str, max: usize) -> usize {
    if max >= s.len() {
        return s.len();
    }
    let mut i = max;
    while i > 0 && !s.is_char_boundary(i) {
        i -= 1;
    }
    i
}

/// Cuts `s` to at most `max` bytes (marker included). Returns whether it
/// was cut.
pub fn truncate(s: &mut String, max: usize) -> bool {
    if s.len() <= max {
        return false;
    }
    if max < TRUNCATION_MARKER.len() {
        let end = floor_boundary(s, max);
        s.truncate(end);
        return true;
    }
    let end = floor_boundary(s, max - TRUNCATION_MARKER.len());
    s.truncate(end);
    s.push_str(TRUNCATION_MARKER);
    true
}

/// [`truncate`] on a copy.
pub fn truncated(s: &str, max: usize) -> (String, bool) {
    let mut out = s.to_owned();
    let cut = truncate(&mut out, max);
    (out, cut)
}

/// First non-empty line of `s`, trimmed and cut to `max` bytes.
pub fn one_line(s: &str, max: usize) -> String {
    let line = s
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or("");
    truncated(line, max).0
}

/// Cuts a list of strings so their summed length stays within `max` bytes:
/// each string is cut to what is left, and the list ends where nothing is
/// left. Returns whether anything was cut.
fn cap_list<T>(
    items: &mut Vec<T>,
    max: usize,
    mut text: impl FnMut(&mut T) -> &mut String,
) -> bool {
    let mut left = max;
    let mut cut = false;
    let mut keep = items.len();
    for (i, item) in items.iter_mut().enumerate() {
        if left == 0 {
            keep = i;
            cut = true;
            break;
        }
        let s = text(item);
        cut |= truncate(s, left);
        left = left.saturating_sub(s.len());
    }
    items.truncate(keep);
    cut
}

/// Cuts every text of `step` (title, detail strings, paths) to `max` bytes
/// per field (lists: summed), setting `truncated` when anything was cut.
/// Returns whether anything was cut.
pub fn cap_step_text(step: &mut StepInfo, max: usize) -> bool {
    let mut cut = truncate(&mut step.title, max);
    match &mut step.detail {
        StepDetail::Message { text, .. } => cut |= truncate(text, max),
        StepDetail::Plan { entries } => cut |= cap_list(entries, max, |e| &mut e.content),
        StepDetail::ToolCall { reasoning, .. } => {
            if let Some(r) = reasoning {
                cut |= truncate(r, max);
            }
        }
        StepDetail::Command { command, cwd, .. } => {
            cut |= truncate(command, max);
            if let Some(c) = cwd {
                cut |= truncate(c, max);
            }
        }
        StepDetail::FileChange { excerpt } => {
            if let Some(e) = excerpt {
                cut |= truncate(e, max);
            }
        }
        StepDetail::Permission { request, .. } => cut |= truncate(request, max),
        StepDetail::PolicyDecision { rule, outcome } => {
            cut |= truncate(rule, max);
            cut |= truncate(outcome, max);
        }
        StepDetail::Rewind { .. } | StepDetail::Baseline => {}
    }
    cut |= cap_list(&mut step.paths, max, |p| p);
    if cut {
        step.truncated = Some(true);
    }
    cut
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn truncate_respects_char_boundaries() {
        let mut s = "ééééé".to_owned(); // 10 bytes
        assert!(truncate(&mut s, 6));
        assert!(s.len() <= 6);
        assert!(s.ends_with(TRUNCATION_MARKER));
        let mut s = "short".to_owned();
        assert!(!truncate(&mut s, 5));
        assert_eq!(s, "short");
        let mut s = "abcdef".to_owned();
        assert!(truncate(&mut s, 2));
        assert_eq!(s, "ab");
    }

    #[test]
    fn one_line_takes_first_non_empty_line() {
        assert_eq!(one_line("\n  hello world \nnext", 80), "hello world");
        assert_eq!(one_line("", 80), "");
    }
}
