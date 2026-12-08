//! Recorder limits (D-064). Every limit is a field so tests can shrink it.

use std::time::Duration;

use forge_protocol::recorder::{BLAME_PROMPT_MAX_BYTES, STEP_LIST_TEXT_BYTES, STEP_MAX_TEXT_BYTES};

/// Size, count and time limits of the flight recorder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Limits {
    /// Files larger than this are left out of snapshots (`skippedPaths`).
    pub max_file_bytes: u64,
    /// A snapshot of more files than this is skipped (reason recorded).
    pub max_snapshot_files: u64,
    /// A snapshot adding more new blob bytes than this is skipped.
    pub max_snapshot_new_bytes: u64,
    /// Most text one recorded step keeps (`truncated` beyond it).
    pub max_step_text_bytes: usize,
    /// Text cut applied to steps returned by a list (`recorder.steps`).
    pub list_text_bytes: usize,
    /// Once a run's log reaches this size, further steps are written
    /// summary-only (text cut to `list_text_bytes`).
    pub max_run_log_bytes: u64,
    /// Shadow storage soft cap; GC prunes ended runs past it.
    pub shadow_soft_cap_bytes: u64,
    /// Ended runs older than this are pruned by GC.
    pub ended_run_max_age: Duration,
    /// Periodic GC interval.
    pub gc_interval: Duration,
    /// Snapshot debounce (the caller's job; kept here so it is tunable).
    pub snapshot_debounce: Duration,
    /// Ended runs kept loaded in memory (LRU).
    pub ended_run_cache: usize,
    /// Most bytes of the thought kept as a tool call's `reasoning`.
    pub reasoning_max_bytes: usize,
    /// Most terminal lines kept in a `fileChange` step excerpt.
    pub excerpt_max_lines: usize,
    /// Most bytes of a fork summary (the instruction comes on top).
    pub fork_summary_max_bytes: usize,
    /// Blame refuses files larger than this.
    pub blame_max_file_bytes: u64,
    /// Blame git timeout.
    pub blame_timeout: Duration,
    /// Most bytes of the prompt carried by a blame origin.
    pub blame_prompt_max_bytes: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Limits {
            max_file_bytes: 8 * 1024 * 1024,
            max_snapshot_files: 100_000,
            max_snapshot_new_bytes: 256 * 1024 * 1024,
            max_step_text_bytes: STEP_MAX_TEXT_BYTES as usize,
            list_text_bytes: STEP_LIST_TEXT_BYTES as usize,
            max_run_log_bytes: 64 * 1024 * 1024,
            shadow_soft_cap_bytes: 2 * 1024 * 1024 * 1024,
            ended_run_max_age: Duration::from_secs(14 * 24 * 60 * 60),
            gc_interval: Duration::from_secs(6 * 60 * 60),
            snapshot_debounce: Duration::from_millis(250),
            ended_run_cache: 8,
            reasoning_max_bytes: 500,
            excerpt_max_lines: 20,
            fork_summary_max_bytes: 8 * 1024,
            blame_max_file_bytes: 1024 * 1024,
            blame_timeout: Duration::from_secs(10),
            blame_prompt_max_bytes: BLAME_PROMPT_MAX_BYTES as usize,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_match_d064() {
        let l = Limits::default();
        assert_eq!(l.max_file_bytes, 8 << 20);
        assert_eq!(l.max_step_text_bytes, 64 << 10);
        assert_eq!(l.max_run_log_bytes, 64 << 20);
        assert_eq!(l.shadow_soft_cap_bytes, 2 << 30);
        assert_eq!(l.ended_run_cache, 8);
        assert_eq!(l.fork_summary_max_bytes, 8 << 10);
    }
}
