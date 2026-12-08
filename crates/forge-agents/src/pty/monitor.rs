//! Output monitor for terminal agents: turns the lossy output tap into a
//! debounced, best-effort observation (busy, quiet, waiting for an answer).
//!
//! Pure and clock-free: every call takes `now`, so tests replay byte fixtures
//! on a synthetic timeline.

use std::collections::VecDeque;
use std::io::{self, Write};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use super::preset::{self, Detected, Preset, PromptKind};

/// Bytes of ANSI-stripped output kept for prompt matching.
pub const TAIL_BYTES: usize = 8 * 1024;
/// Max chars of the activity line.
pub const ACTIVITY_MAX: usize = 80;
/// Visible (non-blank) chars needed inside the busy window to count as
/// working; filters out single keystroke echoes and cursor-only redraws.
const MIN_BUSY_CHARS: usize = 8;

/// Timing of the heuristics.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PtyTiming {
    /// Output within this window means the agent is working.
    pub busy_window: Duration,
    /// No output for this long means the agent is idle.
    pub idle_after: Duration,
    /// A new observation must hold this long before it is reported.
    pub debounce: Duration,
    /// How often the actor re-evaluates.
    pub tick: Duration,
    /// Min time between two activity-only status updates.
    pub activity_every: Duration,
    /// Delay between the prompt text and the `\r` that submits it.
    pub submit_delay: Duration,
    /// How long to wait for the session to end after `close`.
    pub stop_wait: Duration,
    /// How long to wait for the exit status after the output closed.
    pub exit_wait: Duration,
}

impl Default for PtyTiming {
    fn default() -> Self {
        Self {
            busy_window: Duration::from_millis(1500),
            idle_after: Duration::from_secs(3),
            debounce: Duration::from_millis(300),
            tick: Duration::from_millis(100),
            activity_every: Duration::from_secs(1),
            submit_delay: Duration::from_millis(40),
            stop_wait: Duration::from_secs(10),
            exit_wait: Duration::from_secs(2),
        }
    }
}

/// What the terminal looks like right now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Observed {
    /// Output is flowing.
    Busy,
    /// No output for `idle_after`.
    Quiet,
    /// A prompt is shown.
    Prompt(Detected),
}

impl Observed {
    /// Same state for debouncing: prompts compare by kind and title, and a
    /// title that only grew (a typed answer echoed after `(y/n)`) is still
    /// the same prompt.
    fn same(&self, other: &Observed) -> bool {
        match (self, other) {
            (Observed::Busy, Observed::Busy) | (Observed::Quiet, Observed::Quiet) => true,
            (Observed::Prompt(a), Observed::Prompt(b)) => {
                a.kind == b.kind && (a.title.starts_with(&b.title) || b.title.starts_with(&a.title))
            }
            _ => false,
        }
    }

    /// The prompt kind, if this is a prompt.
    pub fn prompt_kind(&self) -> Option<PromptKind> {
        match self {
            Observed::Prompt(d) => Some(d.kind),
            _ => None,
        }
    }
}

/// `Write` sink shared with the ANSI stripper.
#[derive(Clone, Default)]
struct Sink(Arc<Mutex<Vec<u8>>>);

impl Sink {
    fn take(&self) -> Vec<u8> {
        let mut g = self.0.lock().unwrap_or_else(|e| e.into_inner());
        std::mem::take(&mut *g)
    }
}

impl Write for Sink {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let mut g = self.0.lock().unwrap_or_else(|e| e.into_inner());
        g.extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

const PASTE_ON: &[u8] = b"\x1b[?2004h";
const PASTE_OFF: &[u8] = b"\x1b[?2004l";

/// The monitor.
pub struct Monitor {
    preset: &'static Preset,
    timing: PtyTiming,
    stripper: strip_ansi_escapes::Writer<Sink>,
    sink: Sink,
    tail: String,
    recent: VecDeque<(Instant, usize)>,
    last_visible: Instant,
    reported: Option<Observed>,
    candidate: Option<(Observed, Instant)>,
    bracketed_paste: bool,
    carry: Vec<u8>,
    seen_output: bool,
}

impl std::fmt::Debug for Monitor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Monitor")
            .field("preset", &self.preset.id())
            .field("reported", &self.reported)
            .field("tail_len", &self.tail.len())
            .finish_non_exhaustive()
    }
}

impl Monitor {
    /// A monitor for a session that started at `now`.
    pub fn new(preset: &'static Preset, timing: PtyTiming, now: Instant) -> Self {
        let sink = Sink::default();
        Self {
            preset,
            timing,
            stripper: strip_ansi_escapes::Writer::new(sink.clone()),
            sink,
            tail: String::new(),
            recent: VecDeque::new(),
            last_visible: now,
            reported: None,
            candidate: None,
            bracketed_paste: false,
            carry: Vec::new(),
            seen_output: false,
        }
    }

    /// Feeds raw PTY output received at `now`.
    pub fn feed(&mut self, bytes: &[u8], now: Instant) {
        self.track_paste_mode(bytes);
        // The stripper keeps its parser state, so escape sequences split
        // across chunks are handled. Writing to the in-memory sink never
        // fails; flushing pushes out a partial last line.
        let _ = self.stripper.write_all(bytes);
        let _ = self.stripper.flush();
        let text = String::from_utf8_lossy(&self.sink.take()).into_owned();
        let visible = text.chars().filter(|c| !c.is_whitespace()).count();
        if visible > 0 {
            self.seen_output = true;
            self.recent.push_back((now, visible));
            self.last_visible = now;
        }
        self.tail.push_str(&text);
        trim_front(&mut self.tail, TAIL_BYTES);
    }

    /// Notes that output was lost (lagging tap) at `now`: counts as
    /// activity and breaks the current line.
    pub fn note_lost(&mut self, now: Instant) {
        self.recent.push_back((now, MIN_BUSY_CHARS));
        self.last_visible = now;
        self.seen_output = true;
        self.tail.push('\n');
        trim_front(&mut self.tail, TAIL_BYTES);
    }

    /// Notes that a prompt was submitted at `now`: the quiet timer restarts
    /// and the next quiet period is reported again even if the terminal was
    /// already quiet before.
    pub fn note_prompt(&mut self, now: Instant) {
        self.last_visible = now;
        self.reported = Some(Observed::Busy);
        self.candidate = None;
    }

    /// `true` once the program has shown any visible output (lost output
    /// counts too).
    pub fn seen_output(&self) -> bool {
        self.seen_output
    }

    /// The last lines of the terminal (cleaned), for attention excerpts.
    pub fn excerpt(&self) -> String {
        preset::excerpt(&self.tail)
    }

    /// `true` when the program enabled bracketed paste mode.
    pub fn bracketed_paste(&self) -> bool {
        self.bracketed_paste
    }

    /// The ANSI-stripped tail.
    pub fn tail(&self) -> &str {
        &self.tail
    }

    /// Last meaningful output line, for the activity text.
    pub fn activity(&self) -> Option<String> {
        preset::last_meaningful_line(&self.tail, ACTIVITY_MAX)
    }

    /// Current raw observation; `None` in the grey zone between busy and
    /// idle (keep whatever was reported).
    pub fn observe(&mut self, now: Instant) -> Option<Observed> {
        let window = self.timing.busy_window;
        while let Some(&(t, _)) = self.recent.front() {
            if now.saturating_duration_since(t) > window {
                self.recent.pop_front();
            } else {
                break;
            }
        }
        if let Some(d) = self.preset.classify(&self.tail) {
            return Some(Observed::Prompt(d));
        }
        let busy: usize = self.recent.iter().map(|&(_, n)| n).sum();
        if busy >= MIN_BUSY_CHARS {
            return Some(Observed::Busy);
        }
        if now.saturating_duration_since(self.last_visible) >= self.timing.idle_after {
            return Some(Observed::Quiet);
        }
        None
    }

    /// Debounced change: returns the new observation once it has held for
    /// `debounce`, else `None`.
    pub fn poll(&mut self, now: Instant) -> Option<Observed> {
        let Some(obs) = self.observe(now) else {
            self.candidate = None;
            return None;
        };
        if self.reported.as_ref().is_some_and(|r| r.same(&obs)) {
            self.candidate = None;
            // Refresh the excerpt without reporting a change.
            self.reported = Some(obs);
            return None;
        }
        match &self.candidate {
            Some((c, since)) if c.same(&obs) => {
                if now.saturating_duration_since(*since) >= self.timing.debounce {
                    self.candidate = None;
                    self.reported = Some(obs.clone());
                    return Some(obs);
                }
            }
            _ => self.candidate = Some((obs, now)),
        }
        None
    }

    fn track_paste_mode(&mut self, bytes: &[u8]) {
        let mut buf = std::mem::take(&mut self.carry);
        buf.extend_from_slice(bytes);
        let on = rfind(&buf, PASTE_ON);
        let off = rfind(&buf, PASTE_OFF);
        match (on, off) {
            (Some(a), Some(b)) => self.bracketed_paste = a > b,
            (Some(_), None) => self.bracketed_paste = true,
            (None, Some(_)) => self.bracketed_paste = false,
            (None, None) => {}
        }
        let keep = PASTE_ON.len() - 1;
        self.carry = buf[buf.len().saturating_sub(keep)..].to_vec();
    }
}

fn rfind(hay: &[u8], needle: &[u8]) -> Option<usize> {
    hay.windows(needle.len()).rposition(|w| w == needle)
}

/// Drops bytes from the front of `s` until it is at most `max` bytes, on a
/// char boundary.
fn trim_front(s: &mut String, max: usize) {
    if s.len() <= max {
        return;
    }
    let mut cut = s.len() - max;
    while !s.is_char_boundary(cut) {
        cut += 1;
    }
    s.drain(..cut);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pty::preset::PresetId;

    const CLAUDE_APPROVAL: &[u8] = include_bytes!("../../tests/fixtures/pty/claude-approval.ansi");
    const CLAUDE_IDLE: &[u8] = include_bytes!("../../tests/fixtures/pty/claude-idle.ansi");
    const YN_PROMPT: &[u8] = include_bytes!("../../tests/fixtures/pty/yn-prompt.ansi");
    const BUSY_OUTPUT: &[u8] = include_bytes!("../../tests/fixtures/pty/busy-output.ansi");

    fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    struct Clock {
        t0: Instant,
        m: Monitor,
        seen: Vec<Observed>,
    }

    impl Clock {
        fn new(id: PresetId) -> Self {
            let t0 = Instant::now();
            Self {
                t0,
                m: Monitor::new(id.preset(), PtyTiming::default(), t0),
                seen: Vec::new(),
            }
        }

        fn at(&self, t: u64) -> Instant {
            self.t0 + ms(t)
        }

        /// Feeds `bytes` in chunks of `chunk`, one chunk every `every` ms
        /// from `start`, polling after each.
        fn stream(&mut self, bytes: &[u8], start: u64, chunk: usize, every: u64) -> u64 {
            let mut t = start;
            for c in bytes.chunks(chunk) {
                let now = self.at(t);
                self.m.feed(c, now);
                self.poll(t);
                t += every;
            }
            t
        }

        /// Polls every 100 ms from `from` to `to` (inclusive).
        fn idle(&mut self, from: u64, to: u64) {
            let mut t = from;
            while t <= to {
                self.poll(t);
                t += 100;
            }
        }

        fn poll(&mut self, t: u64) {
            let now = self.at(t);
            if let Some(o) = self.m.poll(now) {
                self.seen.push(o);
            }
        }

        fn kinds(&self) -> Vec<&'static str> {
            self.seen
                .iter()
                .map(|o| match o {
                    Observed::Busy => "busy",
                    Observed::Quiet => "quiet",
                    Observed::Prompt(d) if d.kind == PromptKind::Approval => "approval",
                    Observed::Prompt(_) => "input",
                })
                .collect()
        }
    }

    #[test]
    fn busy_output_then_idle() {
        let mut c = Clock::new(PresetId::Generic);
        let end = c.stream(BUSY_OUTPUT, 0, 64, 50);
        c.idle(end, end + 4000);
        assert_eq!(c.kinds(), ["busy", "quiet"]);
        assert_eq!(
            c.m.activity().as_deref(),
            Some("Finished dev profile in 4.20s")
        );
    }

    #[test]
    fn silence_from_start_is_quiet() {
        let mut c = Clock::new(PresetId::Generic);
        c.idle(0, 3500);
        assert_eq!(c.kinds(), ["quiet"]);
    }

    #[test]
    fn keystrokes_and_redraws_are_not_work() {
        let mut c = Clock::new(PresetId::Generic);
        c.idle(0, 3500);
        // Keystroke echoes and cursor-only redraws: too little visible
        // output to count as work.
        for (i, b) in [&b"l"[..], b"s", b"\x1b[2K\x1b[1A\x1b[G", b" "]
            .iter()
            .enumerate()
        {
            let t = 3600 + 200 * i as u64;
            c.m.feed(b, c.at(t));
            c.idle(t, t + 100);
        }
        c.idle(4400, 9000);
        assert_eq!(c.kinds(), ["quiet"]);
        // Real output is reported once, after the debounce.
        c.m.feed(b"Compiling foo\n", c.at(9100));
        c.poll(9100);
        assert_eq!(c.kinds(), ["quiet"], "not before the debounce");
        c.idle(9200, 9500);
        assert_eq!(c.kinds(), ["quiet", "busy"]);
    }

    #[test]
    fn yn_prompt_waits_for_approval_until_answered() {
        let mut c = Clock::new(PresetId::Generic);
        let end = c.stream(YN_PROMPT, 0, 4, 20);
        c.idle(end, end + 1000);
        assert_eq!(c.kinds(), ["busy", "approval"]);
        let Some(Observed::Prompt(d)) = c.seen.last() else {
            panic!("no prompt")
        };
        assert_eq!(d.title, "Remove 3 files from build/? (y/n)");
        assert!(d.excerpt.contains("build/c.o"), "{}", d.excerpt);

        // The user types "y" + Enter in the terminal; the script goes on.
        let t = end + 1100;
        c.m.feed(b"y", c.at(t));
        c.idle(t, t + 500);
        assert_eq!(c.kinds().len(), 2, "typed answer alone changes nothing");
        c.m.feed(b"\r\nremoved 3 files\r\n", c.at(t + 600));
        c.idle(t + 600, t + 5000);
        assert_eq!(c.kinds(), ["busy", "approval", "busy", "quiet"]);
    }

    #[test]
    fn claude_like_dialog_is_an_approval() {
        let mut c = Clock::new(PresetId::ClaudeCli);
        let end = c.stream(CLAUDE_APPROVAL, 0, 48, 10);
        c.idle(end, end + 5000);
        assert_eq!(c.kinds(), ["approval"]);
        let Some(Observed::Prompt(d)) = c.seen.last() else {
            panic!("no prompt")
        };
        assert_eq!(d.title, "Do you want to proceed?");
        assert!(d.excerpt.contains("rm -rf build"), "{}", d.excerpt);
    }

    #[test]
    fn claude_like_idle_screen_is_quiet() {
        let mut c = Clock::new(PresetId::ClaudeCli);
        let end = c.stream(CLAUDE_IDLE, 0, 16, 10);
        c.idle(end, end + 5000);
        assert_eq!(c.kinds(), ["busy", "quiet"]);
    }

    #[test]
    fn split_escape_sequences_are_stripped() {
        let mut c = Clock::new(PresetId::Generic);
        let now = c.at(0);
        c.m.feed(b"\x1b[3", now);
        c.m.feed(b"2mgreen\x1b", now);
        c.m.feed(b"[0m text\n", now);
        assert_eq!(c.m.tail(), "green text\n");
    }

    #[test]
    fn tail_is_bounded() {
        let mut c = Clock::new(PresetId::Generic);
        let line = "é".repeat(100) + "\n";
        for i in 0..100 {
            c.m.feed(line.as_bytes(), c.at(i));
        }
        assert!(c.m.tail().len() <= TAIL_BYTES);
    }

    #[test]
    fn bracketed_paste_mode_is_tracked() {
        let mut c = Clock::new(PresetId::Generic);
        assert!(!c.m.bracketed_paste());
        c.m.feed(b"\x1b[?20", c.at(0));
        c.m.feed(b"04h> ", c.at(0));
        assert!(c.m.bracketed_paste());
        c.m.feed(b"\x1b[?2004l", c.at(0));
        assert!(!c.m.bracketed_paste());
    }

    #[test]
    fn prompt_restarts_the_quiet_timer() {
        let mut c = Clock::new(PresetId::Generic);
        c.idle(0, 3500);
        c.m.note_prompt(c.at(3600));
        c.idle(3600, 7000);
        assert_eq!(c.kinds(), ["quiet", "quiet"]);
    }
}
