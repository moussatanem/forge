//! Agent blame (D-060): `git blame --porcelain --contents - <chain head> --
//! <path>` on the shadow, with the file as it is now on stdin. Each line's
//! commit is mapped to the steps in its `Forge-Step:` trailers; lines of a
//! baseline commit are "base", lines not committed yet (or from a safety
//! commit) are "unrecorded". Fork baselines are parented on their source
//! snapshot, so blame follows lines back into the source run.
//!
//! Raw results are cached by (chain head, path, sha256 of the content).

use std::collections::HashMap;
use std::sync::{Arc, Mutex as StdMutex};
use std::time::Duration;

use forge_protocol::recorder::{BlameOrigin, BlameRange, BlameResult};
use sha2::{Digest, Sha256};

use crate::shadow::{
    CommitKind, Shadow, ShadowError, ShadowResult, StepTag, WorktreeShadow, check_rel_path, hex,
    io_err, parse_trailers,
};

/// Entries kept by a [`BlameCache`] before it is cleared.
const CACHE_ENTRIES: usize = 256;

/// Blame limits.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BlameLimits {
    /// Larger files are refused.
    pub max_file_bytes: u64,
    /// git timeout.
    pub timeout: Duration,
}

impl Default for BlameLimits {
    fn default() -> Self {
        BlameLimits {
            max_file_bytes: 1024 * 1024,
            timeout: Duration::from_secs(10),
        }
    }
}

/// Where a line came from, before step details are looked up.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RawOrigin {
    /// A recorded shadow commit.
    Commit {
        /// Commit id.
        commit: String,
        /// Its kind (`None`: no `Forge-Kind:` trailer).
        kind: Option<CommitKind>,
        /// Steps it covers.
        tags: Vec<StepTag>,
    },
    /// Not in any snapshot.
    Unrecorded,
}

/// Lines `start..=end` (1-based) share `origin`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawRange {
    /// First line.
    pub start: u32,
    /// Last line (inclusive).
    pub end: u32,
    /// Origin.
    pub origin: RawOrigin,
}

/// Blame of one file before step lookup.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawBlame {
    /// File, relative to the worktree.
    pub path: String,
    /// Consecutive ranges covering the file.
    pub ranges: Vec<RawRange>,
}

type CacheKey = (String, String, String);

/// Cache of raw blame results.
#[derive(Debug, Default)]
pub struct BlameCache {
    entries: StdMutex<HashMap<CacheKey, Arc<RawBlame>>>,
}

impl BlameCache {
    /// Empty cache.
    pub fn new() -> Self {
        Self::default()
    }

    fn get(&self, key: &CacheKey) -> Option<Arc<RawBlame>> {
        let map = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        map.get(key).cloned()
    }

    fn put(&self, key: CacheKey, value: Arc<RawBlame>) {
        let mut map = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        if map.len() >= CACHE_ENTRIES {
            map.clear();
        }
        map.insert(key, value);
    }

    /// Number of cached results.
    pub fn len(&self) -> usize {
        self.entries.lock().unwrap_or_else(|e| e.into_inner()).len()
    }

    /// Whether nothing is cached.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

fn line_count(content: &[u8]) -> u32 {
    if content.is_empty() {
        return 0;
    }
    let n = content.iter().filter(|b| **b == b'\n').count()
        + usize::from(content.last() != Some(&b'\n'));
    u32::try_from(n).unwrap_or(u32::MAX)
}

fn is_null_id(id: &str) -> bool {
    !id.is_empty() && id.bytes().all(|b| b == b'0')
}

fn is_object_id(s: &str) -> bool {
    (s.len() == 40 || s.len() == 64) && s.bytes().all(|b| b.is_ascii_hexdigit())
}

/// Final line number → commit id, from `git blame --porcelain`.
fn parse_porcelain(out: &[u8]) -> Vec<(u32, String)> {
    let mut lines = Vec::new();
    let mut current: Option<(String, u32)> = None;
    for line in out.split(|b| *b == b'\n') {
        if line.first() == Some(&b'\t') {
            if let Some((sha, final_line)) = current.take() {
                lines.push((final_line, sha));
            }
            continue;
        }
        if current.is_some() {
            continue; // key/value line of the current entry
        }
        let text = String::from_utf8_lossy(line);
        let mut parts = text.split(' ');
        let (Some(sha), Some(_orig), Some(final_line)) = (parts.next(), parts.next(), parts.next())
        else {
            continue;
        };
        if !is_object_id(sha) {
            continue;
        }
        if let Ok(n) = final_line.parse::<u32>() {
            current = Some((sha.to_owned(), n));
        }
    }
    lines
}

/// Messages of `ids` (`cat-file --batch`).
async fn commit_messages(shadow: &Shadow, ids: &[String]) -> ShadowResult<HashMap<String, String>> {
    let mut input = Vec::new();
    for id in ids {
        input.extend_from_slice(id.as_bytes());
        input.push(b'\n');
    }
    let out = shadow
        .cmd()
        .run_with_stdin(["cat-file", "--batch"], input)
        .await?;
    let mut map = HashMap::new();
    let mut rest: &[u8] = &out;
    while !rest.is_empty() {
        let Some(nl) = rest.iter().position(|b| *b == b'\n') else {
            break;
        };
        let header = String::from_utf8_lossy(&rest[..nl]).into_owned();
        rest = &rest[nl + 1..];
        let parts: Vec<&str> = header.split(' ').collect();
        let [id, kind, size] = parts[..] else {
            continue; // `<id> missing`
        };
        let Ok(size) = size.parse::<usize>() else {
            break;
        };
        if rest.len() < size {
            break;
        }
        let body = &rest[..size];
        rest = rest.get(size + 1..).unwrap_or(&[]);
        if kind != "commit" {
            continue;
        }
        let text = String::from_utf8_lossy(body);
        let message = text
            .split_once("\n\n")
            .map(|(_, m)| m.to_owned())
            .unwrap_or_default();
        map.insert(id.to_owned(), message);
    }
    Ok(map)
}

/// Blames `rel` (relative to the worktree) as it is now, against the
/// worktree's chain head.
pub async fn blame_raw(
    shadow: &Shadow,
    wt: &WorktreeShadow,
    rel: &str,
    limits: &BlameLimits,
    cache: &BlameCache,
) -> ShadowResult<Arc<RawBlame>> {
    check_rel_path(rel)?;
    let file = wt.dir.join(rel);
    let meta = tokio::fs::symlink_metadata(&file)
        .await
        .map_err(|e| io_err(file.display(), e))?;
    if !meta.is_file() {
        return Err(ShadowError::Invalid(format!("{rel} is not a regular file")));
    }
    if meta.len() > limits.max_file_bytes {
        return Err(ShadowError::Invalid(format!(
            "{rel} is larger than {} bytes",
            limits.max_file_bytes
        )));
    }
    let content = tokio::fs::read(&file)
        .await
        .map_err(|e| io_err(file.display(), e))?;
    if content.len() as u64 > limits.max_file_bytes {
        return Err(ShadowError::Invalid(format!(
            "{rel} is larger than {} bytes",
            limits.max_file_bytes
        )));
    }
    let total = line_count(&content);
    let unrecorded = |path: &str| RawBlame {
        path: path.to_owned(),
        ranges: if total == 0 {
            Vec::new()
        } else {
            vec![RawRange {
                start: 1,
                end: total,
                origin: RawOrigin::Unrecorded,
            }]
        },
    };

    let _gate = shadow.gate_shared().await;
    let Some(head) = shadow.chain_head(wt).await? else {
        return Ok(Arc::new(unrecorded(rel)));
    };
    let key: CacheKey = (head.clone(), rel.to_owned(), hex(&Sha256::digest(&content)));
    if let Some(hit) = cache.get(&key) {
        return Ok(hit);
    }
    let exists = shadow
        .cmd()
        .output(["cat-file", "-e", &format!("{head}:{rel}")])
        .await?;
    if !exists.success || total == 0 {
        let raw = Arc::new(unrecorded(rel));
        cache.put(key, raw.clone());
        return Ok(raw);
    }

    let out = shadow
        .wt_cmd(wt)
        .timeout(limits.timeout)
        .run_with_stdin(
            [
                "blame",
                "--porcelain",
                "--contents",
                "-",
                head.as_str(),
                "--",
                rel,
            ],
            content,
        )
        .await?;
    let mut per_line = parse_porcelain(&out);
    per_line.sort_by_key(|(n, _)| *n);
    let mut ids: Vec<String> = per_line
        .iter()
        .map(|(_, id)| id.clone())
        .filter(|id| !is_null_id(id))
        .collect();
    ids.sort();
    ids.dedup();
    let messages = commit_messages(shadow, &ids).await?;

    let mut ranges: Vec<RawRange> = Vec::new();
    let mut prev_id: Option<&str> = None;
    for (line, id) in &per_line {
        if let (Some(last), Some(p)) = (ranges.last_mut(), prev_id)
            && p == id
            && last.end + 1 == *line
        {
            last.end = *line;
            continue;
        }
        let origin = match messages.get(id) {
            Some(msg) if !is_null_id(id) => {
                let (tags, kind) = parse_trailers(msg);
                RawOrigin::Commit {
                    commit: id.clone(),
                    kind,
                    tags,
                }
            }
            _ => RawOrigin::Unrecorded,
        };
        ranges.push(RawRange {
            start: *line,
            end: *line,
            origin,
        });
        prev_id = Some(id);
    }
    let raw = Arc::new(RawBlame {
        path: rel.to_owned(),
        ranges,
    });
    cache.put(key, raw.clone());
    Ok(raw)
}

/// Turns a raw blame into the protocol result. `lookup` gives the origin of
/// a step commit from its tags (`None`: unknown run or step, reported as
/// unrecorded); baseline commits are `base`, safety commits `unrecorded`.
pub fn resolve(
    raw: &RawBlame,
    mut lookup: impl FnMut(&[StepTag]) -> Option<BlameOrigin>,
) -> BlameResult {
    let mut origins: Vec<BlameOrigin> = Vec::new();
    let mut ranges: Vec<BlameRange> = Vec::new();
    let mut memo: HashMap<String, BlameOrigin> = HashMap::new();
    for r in &raw.ranges {
        let origin = match &r.origin {
            RawOrigin::Unrecorded => BlameOrigin::Unrecorded,
            RawOrigin::Commit { commit, kind, tags } => {
                if let Some(o) = memo.get(commit) {
                    o.clone()
                } else {
                    let o = match kind {
                        Some(CommitKind::Baseline) => BlameOrigin::Base,
                        Some(CommitKind::Safety) | None => BlameOrigin::Unrecorded,
                        Some(CommitKind::Step | CommitKind::Rewind) => {
                            lookup(tags).unwrap_or(BlameOrigin::Unrecorded)
                        }
                    };
                    memo.insert(commit.clone(), o.clone());
                    o
                }
            }
        };
        let index = match origins.iter().position(|o| *o == origin) {
            Some(i) => i,
            None => {
                origins.push(origin);
                origins.len() - 1
            }
        };
        let index = u32::try_from(index).unwrap_or(u32::MAX);
        if let Some(last) = ranges.last_mut()
            && last.origin == index
            && last.end + 1 == r.start
        {
            last.end = r.end;
            continue;
        }
        ranges.push(BlameRange {
            start: r.start,
            end: r.end,
            origin: index,
        });
    }
    BlameResult {
        path: raw.path.clone(),
        origins,
        ranges,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn porcelain_parse() {
        let a = "a".repeat(40);
        let b = "b".repeat(40);
        let out = format!(
            "{a} 1 1 2\nauthor x\nsummary s\nfilename f\n\tline one\n{a} 2 2\n\tline two\n{b} 1 3 1\nauthor y\nfilename f\n\t{b} 9 9 looks like a header\n"
        );
        let lines = parse_porcelain(out.as_bytes());
        assert_eq!(lines, vec![(1, a.clone()), (2, a), (3, b)]);
    }

    #[test]
    fn counts_lines() {
        assert_eq!(line_count(b""), 0);
        assert_eq!(line_count(b"a"), 1);
        assert_eq!(line_count(b"a\n"), 1);
        assert_eq!(line_count(b"a\nb"), 2);
    }
}
