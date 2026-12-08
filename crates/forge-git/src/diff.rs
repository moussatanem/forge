//! Parsing of git's unified diff output (`git diff -p`) into per-file
//! patches with hunks and line numbers (D-048).
//!
//! The input is expected from forge-git's own diff helpers, which force the
//! `a/` / `b/` prefixes, root-relative paths, no colour, no external diff and
//! no textconv. The parser is still defensive: malformed or truncated input
//! never panics, it yields whatever could be understood.
//!
//! Line text is lossy UTF-8 of the line without its `+` / `-` / ` ` prefix
//! and without the final `\n`; a `\r` before it is kept, so a CRLF ↔ LF
//! change stays visible.

/// What happened to a file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FileStatus {
    /// New file (in the index or work tree).
    Added,
    /// Content and/or mode changed.
    Modified,
    /// File removed.
    Deleted,
    /// Moved (possibly with edits); `old_path` is set.
    Renamed,
    /// Copied (possibly with edits); `old_path` is set.
    Copied,
    /// Type changed (file ↔ symlink ↔ submodule).
    TypeChanged,
    /// Not tracked by git (not produced by [`parse_unified`]).
    Untracked,
}

/// Kind of a hunk line.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum LineKind {
    /// Unchanged line.
    Context,
    /// Added line.
    Add,
    /// Deleted line.
    Del,
    /// `\ No newline at end of file`: the previous line has no final newline.
    NoNewline,
}

/// One line of a hunk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Line {
    /// Kind.
    pub kind: LineKind,
    /// Text without the prefix character and the final `\n` (a `\r` is
    /// kept). For [`LineKind::NoNewline`], git's marker text.
    pub text: String,
    /// Line number in the old file (context and deleted lines).
    pub old_no: Option<u32>,
    /// Line number in the new file (context and added lines).
    pub new_no: Option<u32>,
}

/// One `@@ -a,b +c,d @@` hunk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hunk {
    /// First old line (0 when the old side is empty).
    pub old_start: u32,
    /// Number of old lines.
    pub old_lines: u32,
    /// First new line (0 when the new side is empty).
    pub new_start: u32,
    /// Number of new lines.
    pub new_lines: u32,
    /// Text after the closing `@@` (git's function context), trimmed.
    pub header: String,
    /// Lines.
    pub lines: Vec<Line>,
}

/// The patch of one file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FilePatch {
    /// Repository-relative path: the new path, or the old one for a
    /// deletion.
    pub path: String,
    /// Previous path, for renames and copies only.
    pub old_path: Option<String>,
    /// Status.
    pub status: FileStatus,
    /// git reported a binary difference (no hunks).
    pub binary: bool,
    /// Old mode (`100644`, …) when git printed one.
    pub old_mode: Option<String>,
    /// New mode when git printed one.
    pub new_mode: Option<String>,
    /// Similarity index of a rename or copy, in percent.
    pub similarity: Option<u8>,
    /// Added lines.
    pub additions: u32,
    /// Deleted lines.
    pub deletions: u32,
    /// Hunks (empty for binary files and pure mode changes or renames).
    pub hunks: Vec<Hunk>,
    /// Size of this file's raw patch text in bytes, for budgets.
    pub bytes: usize,
    /// Content was cut short (input truncated, or an untracked file larger
    /// than the read limit); the hunks are incomplete.
    pub truncated: bool,
}

impl FilePatch {
    /// Number of lines across all hunks.
    pub fn line_count(&self) -> usize {
        self.hunks.iter().map(|h| h.lines.len()).sum()
    }
}

/// Parses `git diff -p` output into one [`FilePatch`] per `diff --git`
/// block, in order. Empty input gives an empty list.
///
/// A type change is printed by git as two blocks for the same path (a
/// deletion then an addition); they are returned as two patches.
pub fn parse_unified(input: &[u8]) -> Vec<FilePatch> {
    let lines = split_lines(input);
    let mut files = Vec::new();
    let mut i = 0;
    while i < lines.len() {
        let Some(rest) = lines[i].strip_prefix(b"diff --git ") else {
            i += 1;
            continue;
        };
        let start = i;
        let (header_old, header_new) = parse_git_header(rest);
        i += 1;
        let mut b = Block::default();
        // Extended headers, then `---` / `+++`.
        while i < lines.len() {
            let l = lines[i];
            if l.starts_with(b"diff --git ") || l.starts_with(b"@@ ") {
                break;
            }
            b.header_line(l);
            i += 1;
        }
        let mut hunks = Vec::new();
        let (mut additions, mut deletions) = (0u32, 0u32);
        let mut truncated = false;
        while i < lines.len() {
            let Some(mut h) = lines[i].strip_prefix(b"@@ ").and_then(parse_hunk_header) else {
                break;
            };
            i += 1;
            let (mut old_left, mut new_left) = (h.old_lines, h.new_lines);
            let (mut o, mut n) = (h.old_start, h.new_start);
            while i < lines.len() {
                let l = lines[i];
                let done = old_left == 0 && new_left == 0;
                let (kind, text) = match l.first() {
                    Some(b'\\') => (LineKind::NoNewline, &l[1..]),
                    _ if done => break,
                    Some(b' ') => (LineKind::Context, &l[1..]),
                    // Some tools strip the space of an empty context line.
                    None => (LineKind::Context, l),
                    Some(b'+') => (LineKind::Add, &l[1..]),
                    Some(b'-') => (LineKind::Del, &l[1..]),
                    Some(_) => break,
                };
                let (old_no, new_no) = match kind {
                    LineKind::Context => {
                        old_left = old_left.saturating_sub(1);
                        new_left = new_left.saturating_sub(1);
                        (Some(o), Some(n))
                    }
                    LineKind::Add => {
                        new_left = new_left.saturating_sub(1);
                        additions = additions.saturating_add(1);
                        (None, Some(n))
                    }
                    LineKind::Del => {
                        old_left = old_left.saturating_sub(1);
                        deletions = deletions.saturating_add(1);
                        (Some(o), None)
                    }
                    LineKind::NoNewline => (None, None),
                };
                if old_no.is_some() {
                    o = o.saturating_add(1);
                }
                if new_no.is_some() {
                    n = n.saturating_add(1);
                }
                let text = match kind {
                    LineKind::NoNewline => lossy(text.strip_prefix(b" ").unwrap_or(text)),
                    _ => lossy(text),
                };
                h.lines.push(Line {
                    kind,
                    text,
                    old_no,
                    new_no,
                });
                i += 1;
            }
            if old_left != 0 || new_left != 0 {
                truncated = true;
            }
            hunks.push(h);
        }
        // Anything else up to the next block (e.g. a binary patch body).
        while i < lines.len() && !lines[i].starts_with(b"diff --git ") {
            i += 1;
        }
        let bytes = lines[start..i].iter().map(|l| l.len() + 1).sum();
        files.push(b.finish(
            header_old, header_new, hunks, additions, deletions, bytes, truncated,
        ));
    }
    files
}

/// Extended header state of one block.
#[derive(Default)]
struct Block {
    status: Option<FileStatus>,
    binary: bool,
    old_mode: Option<String>,
    new_mode: Option<String>,
    similarity: Option<u8>,
    from: Option<String>,
    to: Option<String>,
    minus: Option<Option<String>>,
    plus: Option<Option<String>>,
}

impl Block {
    fn header_line(&mut self, l: &[u8]) {
        if let Some(r) = l.strip_prefix(b"old mode ") {
            self.old_mode = Some(lossy(r));
        } else if let Some(r) = l.strip_prefix(b"new mode ") {
            self.new_mode = Some(lossy(r));
        } else if let Some(r) = l.strip_prefix(b"deleted file mode ") {
            self.status = Some(FileStatus::Deleted);
            self.old_mode = Some(lossy(r));
        } else if let Some(r) = l.strip_prefix(b"new file mode ") {
            self.status = Some(FileStatus::Added);
            self.new_mode = Some(lossy(r));
        } else if let Some(r) = l.strip_prefix(b"similarity index ") {
            self.similarity = parse_percent(r);
        } else if let Some(r) = l.strip_prefix(b"rename from ") {
            self.status = Some(FileStatus::Renamed);
            self.from = Some(unquote_path(r));
        } else if let Some(r) = l.strip_prefix(b"rename to ") {
            self.to = Some(unquote_path(r));
        } else if let Some(r) = l.strip_prefix(b"copy from ") {
            self.status = Some(FileStatus::Copied);
            self.from = Some(unquote_path(r));
        } else if let Some(r) = l.strip_prefix(b"copy to ") {
            self.to = Some(unquote_path(r));
        } else if let Some(r) = l.strip_prefix(b"--- ") {
            self.minus = Some(side_path(r, b"a/"));
        } else if let Some(r) = l.strip_prefix(b"+++ ") {
            self.plus = Some(side_path(r, b"b/"));
        } else if l.starts_with(b"Binary files ") || l == b"GIT binary patch" {
            self.binary = true;
        }
        // `index …`, `dissimilarity index …`: nothing to keep.
    }

    #[allow(clippy::too_many_arguments)]
    fn finish(
        self,
        header_old: Option<String>,
        header_new: Option<String>,
        hunks: Vec<Hunk>,
        additions: u32,
        deletions: u32,
        bytes: usize,
        truncated: bool,
    ) -> FilePatch {
        let old = self
            .from
            .or_else(|| self.minus.clone().flatten())
            .or(header_old);
        let new = self
            .to
            .or_else(|| self.plus.clone().flatten())
            .or(header_new);
        let mut status = self.status.unwrap_or(FileStatus::Modified);
        // Without extended headers, `/dev/null` sides still tell.
        if self.status.is_none() {
            if matches!(self.minus, Some(None)) {
                status = FileStatus::Added;
            } else if matches!(self.plus, Some(None)) {
                status = FileStatus::Deleted;
            }
        }
        let (path, old_path) = match status {
            FileStatus::Deleted => (old.or(new).unwrap_or_default(), None),
            FileStatus::Renamed | FileStatus::Copied => {
                (new.or(old.clone()).unwrap_or_default(), old)
            }
            _ => (new.or(old).unwrap_or_default(), None),
        };
        FilePatch {
            path,
            old_path,
            status,
            binary: self.binary,
            old_mode: self.old_mode,
            new_mode: self.new_mode,
            similarity: self.similarity,
            additions,
            deletions,
            hunks,
            bytes,
            truncated,
        }
    }
}

/// Builds the all-added patch of an untracked file from (possibly cut)
/// content. `truncated` says the content is a prefix of the file: the last
/// partial line is then dropped and no "no newline" marker is added.
/// Content with a NUL byte in its first 8 KiB is reported as binary.
pub fn added_file_patch(path: &str, content: &[u8], truncated: bool) -> FilePatch {
    let mut fp = FilePatch {
        path: path.to_owned(),
        old_path: None,
        status: FileStatus::Untracked,
        binary: is_binary(content),
        old_mode: None,
        new_mode: None,
        similarity: None,
        additions: 0,
        deletions: 0,
        hunks: Vec::new(),
        bytes: content.len(),
        truncated,
    };
    if fp.binary || content.is_empty() {
        return fp;
    }
    let mut parts: Vec<&[u8]> = content.split(|b| *b == b'\n').collect();
    // `split` yields a final empty piece after a trailing newline.
    let ends_with_newline = content.last() == Some(&b'\n');
    if ends_with_newline || truncated {
        parts.pop();
    }
    let mut lines = Vec::with_capacity(parts.len() + 1);
    for (k, p) in parts.iter().enumerate() {
        lines.push(Line {
            kind: LineKind::Add,
            text: lossy(p),
            old_no: None,
            new_no: Some(u32::try_from(k + 1).unwrap_or(u32::MAX)),
        });
    }
    let count = u32::try_from(lines.len()).unwrap_or(u32::MAX);
    if !ends_with_newline && !truncated && !lines.is_empty() {
        lines.push(Line {
            kind: LineKind::NoNewline,
            text: "No newline at end of file".to_owned(),
            old_no: None,
            new_no: None,
        });
    }
    if count > 0 {
        fp.additions = count;
        fp.hunks.push(Hunk {
            old_start: 0,
            old_lines: 0,
            new_start: 1,
            new_lines: count,
            header: String::new(),
            lines,
        });
    }
    fp
}

/// git's heuristic: a NUL byte in the first 8000 bytes means binary.
pub fn is_binary(content: &[u8]) -> bool {
    content.iter().take(8000).any(|b| *b == 0)
}

fn lossy(b: &[u8]) -> String {
    String::from_utf8_lossy(b).into_owned()
}

/// Splits on `\n`; a trailing newline does not produce an empty last line.
fn split_lines(input: &[u8]) -> Vec<&[u8]> {
    if input.is_empty() {
        return Vec::new();
    }
    let body = input.strip_suffix(b"\n").unwrap_or(input);
    body.split(|b| *b == b'\n').collect()
}

fn parse_percent(r: &[u8]) -> Option<u8> {
    std::str::from_utf8(r)
        .ok()?
        .trim()
        .trim_end_matches('%')
        .parse()
        .ok()
}

/// `-a,b +c,d @@ context` (after the leading `@@ `).
fn parse_hunk_header(r: &[u8]) -> Option<Hunk> {
    let s = String::from_utf8_lossy(r);
    let (ranges, ctx) = s.split_once("@@")?;
    let mut it = ranges.split_whitespace();
    let (old_start, old_lines) = parse_range(it.next()?.strip_prefix('-')?)?;
    let (new_start, new_lines) = parse_range(it.next()?.strip_prefix('+')?)?;
    Some(Hunk {
        old_start,
        old_lines,
        new_start,
        new_lines,
        header: ctx.trim().to_owned(),
        lines: Vec::new(),
    })
}

fn parse_range(s: &str) -> Option<(u32, u32)> {
    match s.split_once(',') {
        Some((a, b)) => Some((a.parse().ok()?, b.parse().ok()?)),
        None => Some((s.parse().ok()?, 1)),
    }
}

/// Path of a `---` / `+++` line: `None` for `/dev/null`. git appends a tab
/// to unquoted names containing a space; it is removed.
fn side_path(r: &[u8], prefix: &[u8]) -> Option<String> {
    if r == b"/dev/null" {
        return None;
    }
    let raw = if r.first() == Some(&b'"') {
        unquote(r).map(|(v, _)| v).unwrap_or_else(|| r.to_vec())
    } else {
        r.strip_suffix(b"\t").unwrap_or(r).to_vec()
    };
    let p = raw.strip_prefix(prefix).unwrap_or(&raw);
    Some(lossy(p))
}

/// A path from a `rename from` style line (no prefix, maybe quoted).
fn unquote_path(r: &[u8]) -> String {
    if r.first() == Some(&b'"')
        && let Some((v, _)) = unquote(r)
    {
        return lossy(&v);
    }
    lossy(r)
}

/// Old and new path from `diff --git a/X b/Y` (prefixes removed). Only
/// reliable when both names are equal or quoted; renames and copies also
/// have explicit `rename from` / `to` lines that win.
fn parse_git_header(r: &[u8]) -> (Option<String>, Option<String>) {
    let strip = |v: &[u8], p: &[u8]| lossy(v.strip_prefix(p).unwrap_or(v));
    // Quoted first name: its end is unambiguous.
    if r.first() == Some(&b'"') {
        if let Some((old, used)) = unquote(r) {
            let rest = r[used..].strip_prefix(b" ").unwrap_or(&r[used..]);
            let new = if rest.first() == Some(&b'"') {
                unquote(rest)
                    .map(|(v, _)| v)
                    .unwrap_or_else(|| rest.to_vec())
            } else {
                rest.to_vec()
            };
            return (Some(strip(&old, b"a/")), Some(strip(&new, b"b/")));
        }
        return (None, None);
    }
    // Quoted second name only.
    if r.last() == Some(&b'"')
        && let Some(pos) = find(r, b" \"")
        && let Some((new, _)) = unquote(&r[pos + 1..])
    {
        return (Some(strip(&r[..pos], b"a/")), Some(strip(&new, b"b/")));
    }
    // Same name on both sides: `a/X b/X`.
    if r.len() >= 5 && r.len() % 2 == 1 {
        let mid = r.len() / 2;
        let (a, b) = (&r[..mid], &r[mid + 1..]);
        if r[mid] == b' '
            && let (Some(x), Some(y)) = (a.strip_prefix(b"a/"), b.strip_prefix(b"b/"))
            && x == y
        {
            return (Some(lossy(x)), Some(lossy(y)));
        }
    }
    match find(r, b" b/") {
        Some(pos) => (
            Some(strip(&r[..pos], b"a/")),
            Some(strip(&r[pos + 1..], b"b/")),
        ),
        None => (None, None),
    }
}

fn find(hay: &[u8], needle: &[u8]) -> Option<usize> {
    hay.windows(needle.len()).position(|w| w == needle)
}

/// Decodes a whole C-style quoted string (`"…"`) to text.
pub(crate) fn unquote_str(s: &str) -> Option<String> {
    let (v, used) = unquote(s.as_bytes())?;
    (used == s.len()).then(|| lossy(&v))
}

/// Decodes a C-style quoted string starting at `s[0] == '"'`. Returns the
/// bytes and how many input bytes were used (closing quote included).
fn unquote(s: &[u8]) -> Option<(Vec<u8>, usize)> {
    if s.first() != Some(&b'"') {
        return None;
    }
    let mut out = Vec::new();
    let mut i = 1;
    while i < s.len() {
        match s[i] {
            b'"' => return Some((out, i + 1)),
            b'\\' => {
                let c = *s.get(i + 1)?;
                i += 2;
                match c {
                    b'a' => out.push(0x07),
                    b'b' => out.push(0x08),
                    b'f' => out.push(0x0c),
                    b'n' => out.push(b'\n'),
                    b'r' => out.push(b'\r'),
                    b't' => out.push(b'\t'),
                    b'v' => out.push(0x0b),
                    b'0'..=b'3' => {
                        let d1 = *s.get(i)?;
                        let d2 = *s.get(i + 1)?;
                        if !(b'0'..=b'7').contains(&d1) || !(b'0'..=b'7').contains(&d2) {
                            return None;
                        }
                        out.push(((c - b'0') << 6) | ((d1 - b'0') << 3) | (d2 - b'0'));
                        i += 2;
                    }
                    other => out.push(other),
                }
            }
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;

    /// Patch text from lines (each gets a newline).
    fn patch(lines: &[&str]) -> Vec<u8> {
        lines
            .iter()
            .flat_map(|l| [l.as_bytes(), b"\n"].concat())
            .collect()
    }

    #[test]
    fn empty_input() {
        assert!(parse_unified(b"").is_empty());
        assert!(parse_unified(b"\n").is_empty());
    }

    #[test]
    fn modify_with_line_numbers() {
        let p = patch(&[
            "diff --git a/f.txt b/f.txt",
            "index 1111111..2222222 100644",
            "--- a/f.txt",
            "+++ b/f.txt",
            "@@ -1,3 +1,3 @@ fn main",
            " one",
            "-two",
            "+TWO",
            " three",
        ]);
        let f = parse_unified(&p);
        assert_eq!(f.len(), 1);
        let f = &f[0];
        assert_eq!(f.path, "f.txt");
        assert_eq!(f.status, FileStatus::Modified);
        assert_eq!((f.additions, f.deletions), (1, 1));
        let h = &f.hunks[0];
        assert_eq!(h.header, "fn main");
        let nos: Vec<_> = h
            .lines
            .iter()
            .map(|l| (l.kind, l.old_no, l.new_no))
            .collect();
        assert_eq!(
            nos,
            [
                (LineKind::Context, Some(1), Some(1)),
                (LineKind::Del, Some(2), None),
                (LineKind::Add, None, Some(2)),
                (LineKind::Context, Some(3), Some(3)),
            ]
        );
        assert_eq!(f.bytes, p.len());
    }

    /// A deleted line starting with `-- ` looks like a `---` header; the
    /// hunk counts decide.
    #[test]
    fn header_lookalike_content() {
        let p = patch(&[
            "diff --git a/x b/x",
            "--- a/x",
            "+++ b/x",
            "@@ -1,2 +1,1 @@",
            "--- a/y",
            " keep",
            "diff --git a/z b/z",
            "--- a/z",
            "+++ b/z",
            "@@ -1 +1 @@",
            "-@@ -1 +1 @@",
            "+diff --git a/q b/q",
        ]);
        let f = parse_unified(&p);
        assert_eq!(f.len(), 2);
        assert_eq!(f[0].hunks[0].lines[0].text, "-- a/y");
        assert_eq!(f[0].hunks[0].lines[0].kind, LineKind::Del);
        assert_eq!(f[1].path, "z");
        assert_eq!(f[1].hunks[0].lines[1].text, "diff --git a/q b/q");
        assert!(!f[0].truncated && !f[1].truncated);
    }

    #[test]
    fn quoted_paths() {
        let p = patch(&[
            "diff --git \"a/t\\tab\" \"b/t\\tab\"",
            "new file mode 100644",
            "index 0000000..1111111",
            "Binary files /dev/null and \"b/t\\tab\" differ",
            "diff --git a/x \"b/\\303\\251\\\"q\"",
            "similarity index 90%",
            "rename from x",
            "rename to \"\\303\\251\\\"q\"",
        ]);
        let f = parse_unified(&p);
        assert_eq!(f[0].path, "t\tab");
        assert!(f[0].binary);
        assert_eq!(f[0].status, FileStatus::Added);
        assert_eq!(f[1].path, "é\"q");
        assert_eq!(f[1].old_path.as_deref(), Some("x"));
        assert_eq!(f[1].similarity, Some(90));
        assert_eq!(
            parse_git_header(b"a/x \"b/\\303\\251\"").1.as_deref(),
            Some("é")
        );
    }

    #[test]
    fn same_name_header_with_spaces() {
        assert_eq!(
            parse_git_header(b"a/x b/y b/x b/y"),
            (Some("x b/y".into()), Some("x b/y".into()))
        );
    }

    #[test]
    fn truncated_input_is_marked() {
        let p = b"diff --git a/f b/f\n--- a/f\n+++ b/f\n@@ -1,5 +1,5 @@\n a\n-b\n";
        let f = parse_unified(p);
        assert!(f[0].truncated);
        assert_eq!(f[0].deletions, 1);
        // Garbage never panics.
        for cut in 0..p.len() {
            let _ = parse_unified(&p[..cut]);
        }
        let _ = parse_unified(b"diff --git \"a/unterminated\n@@ -x +y @@\n");
    }

    #[test]
    fn added_file_patches() {
        let f = added_file_patch("n.txt", b"a\nb", false);
        assert_eq!(f.status, FileStatus::Untracked);
        assert_eq!(f.additions, 2);
        let kinds: Vec<_> = f.hunks[0].lines.iter().map(|l| l.kind).collect();
        assert_eq!(kinds, [LineKind::Add, LineKind::Add, LineKind::NoNewline]);
        assert_eq!(f.hunks[0].lines[1].new_no, Some(2));
        let f = added_file_patch("n.txt", b"a\nb\n", false);
        assert_eq!(f.hunks[0].lines.len(), 2);
        let f = added_file_patch("n.txt", b"a\nbc", true);
        assert_eq!(f.additions, 1);
        assert!(f.truncated);
        let f = added_file_patch("b.bin", b"\x00\x01", false);
        assert!(f.binary && f.hunks.is_empty());
        assert!(added_file_patch("e", b"", false).hunks.is_empty());
    }
}
