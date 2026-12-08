//! Passive OSC 133 (FinalTerm semantic prompt) scanner (D-059).
//!
//! Shells with shell integration mark their prompt and commands with
//! `OSC 133 ; A` (prompt start), `; B` (prompt end: the command line
//! follows), `; C` (command executed: its output follows) and `; D [; exit]`
//! (command finished). [`Osc133Scanner`] reads a terminal output stream,
//! chunk by chunk, and reports those marks (plus `OSC 7` working directory
//! reports); [`CommandTracker`] turns them into finished command blocks.
//!
//! Both are pure: no I/O, no clock (times are passed in), and robust to
//! sequences split across chunks. Nothing is ever written to the terminal:
//! Forge only listens. Sequences may end with BEL or ST (`ESC \`).

/// Longest OSC payload kept; longer ones are skipped.
pub const MAX_OSC_BYTES: usize = 4096;
/// Longest command line captured between `B` and `C`.
pub const MAX_COMMAND_BYTES: usize = 4096;

/// A semantic mark found in the output.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Osc133Mark {
    /// `A`: a prompt starts.
    PromptStart,
    /// `B`: the prompt ends; what is typed next is the command line.
    CommandStart,
    /// `C`: the command runs. `command` is the text echoed between `B` and
    /// `C` (control sequences removed), when any.
    CommandExecuted {
        /// Command line.
        command: Option<String>,
    },
    /// `D`: the command finished, with its exit code when reported.
    CommandFinished {
        /// Exit code.
        exit: Option<i32>,
    },
    /// `OSC 7`: the shell's working directory (percent-decoded path).
    Cwd(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum State {
    Ground,
    Esc,
    Csi,
    Osc,
    OscEsc,
}

/// Incremental OSC 133 / OSC 7 scanner. See the module docs.
#[derive(Debug, Clone)]
pub struct Osc133Scanner {
    state: State,
    osc: Vec<u8>,
    osc_overflow: bool,
    capturing: bool,
    command: Vec<u8>,
}

impl Default for Osc133Scanner {
    fn default() -> Self {
        Self::new()
    }
}

impl Osc133Scanner {
    /// A scanner in its initial state.
    pub fn new() -> Self {
        Osc133Scanner {
            state: State::Ground,
            osc: Vec::new(),
            osc_overflow: false,
            capturing: false,
            command: Vec::new(),
        }
    }

    /// Forgets any partial sequence (call after output was lost).
    pub fn reset(&mut self) {
        *self = Self::new();
    }

    /// Scans one chunk of output; returns the marks completed in it.
    pub fn feed(&mut self, data: &[u8]) -> Vec<Osc133Mark> {
        let mut out = Vec::new();
        for &b in data {
            self.byte(b, &mut out);
        }
        out
    }

    fn byte(&mut self, b: u8, out: &mut Vec<Osc133Mark>) {
        match self.state {
            State::Ground => match b {
                0x1b => self.state = State::Esc,
                0x08 | 0x7f if self.capturing => {
                    self.command.pop();
                }
                b'\r' | b'\n' => {}
                _ if self.capturing
                    && (b >= 0x20 || b == b'\t')
                    && self.command.len() < MAX_COMMAND_BYTES =>
                {
                    self.command.push(b);
                }
                _ => {}
            },
            State::Esc => match b {
                b']' => {
                    self.osc.clear();
                    self.osc_overflow = false;
                    self.state = State::Osc;
                }
                b'[' => self.state = State::Csi,
                0x1b => {}
                _ => self.state = State::Ground,
            },
            State::Csi => {
                if (0x40..=0x7e).contains(&b) {
                    self.state = State::Ground;
                } else if b == 0x1b {
                    self.state = State::Esc;
                }
            }
            State::Osc => match b {
                0x07 => self.finish_osc(out),
                0x1b => self.state = State::OscEsc,
                _ => {
                    if self.osc.len() < MAX_OSC_BYTES {
                        self.osc.push(b);
                    } else {
                        self.osc_overflow = true;
                    }
                }
            },
            State::OscEsc => {
                if b == b'\\' {
                    self.finish_osc(out);
                } else {
                    // An unterminated OSC: drop it and read `b` as the byte
                    // after a fresh ESC.
                    self.state = State::Esc;
                    self.byte(b, out);
                }
            }
        }
    }

    fn finish_osc(&mut self, out: &mut Vec<Osc133Mark>) {
        self.state = State::Ground;
        if self.osc_overflow {
            return;
        }
        let payload = String::from_utf8_lossy(&self.osc).into_owned();
        let mut parts = payload.split(';');
        match parts.next() {
            Some("133") => {
                let mark = match parts.next().map(str::trim) {
                    Some("A") => Osc133Mark::PromptStart,
                    Some("B") => Osc133Mark::CommandStart,
                    Some("C") => {
                        let text = String::from_utf8_lossy(&self.command).trim().to_owned();
                        let command = if self.capturing && !text.is_empty() {
                            Some(text)
                        } else {
                            None
                        };
                        Osc133Mark::CommandExecuted { command }
                    }
                    Some("D") => Osc133Mark::CommandFinished {
                        exit: parts.next().and_then(|e| e.trim().parse().ok()),
                    },
                    _ => return,
                };
                self.capturing = mark == Osc133Mark::CommandStart;
                if self.capturing || matches!(mark, Osc133Mark::CommandExecuted { .. }) {
                    self.command.clear();
                }
                out.push(mark);
            }
            Some("7") => {
                let rest: Vec<&str> = parts.collect();
                if let Some(path) = file_url_path(&rest.join(";")) {
                    out.push(Osc133Mark::Cwd(path));
                }
            }
            _ => {}
        }
    }
}

/// Path of a `file://host/path` URL, percent-decoded.
fn file_url_path(url: &str) -> Option<String> {
    let rest = url.strip_prefix("file://")?;
    let path = &rest[rest.find('/')?..];
    let bytes = path.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let Some(v) = std::str::from_utf8(&bytes[i + 1..i + 3])
                .ok()
                .and_then(|h| u8::from_str_radix(h, 16).ok())
        {
            out.push(v);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8(out).ok()
}

/// A command that ran between `C` and `D`.
#[derive(Debug, Clone, PartialEq)]
pub struct CommandBlock {
    /// Command line (`None` when the shell did not echo one between `B`
    /// and `C`).
    pub command: Option<String>,
    /// Working directory last reported by `OSC 7`.
    pub cwd: Option<String>,
    /// Exit code from `D`.
    pub exit: Option<i32>,
    /// When `C` was seen (ms since the epoch, as passed in).
    pub start: f64,
    /// When `D` was seen.
    pub end: f64,
}

/// Turns marks into finished [`CommandBlock`]s.
#[derive(Debug, Clone, Default)]
pub struct CommandTracker {
    scanner: Osc133Scanner,
    cwd: Option<String>,
    running: Option<(Option<String>, f64)>,
}

impl CommandTracker {
    /// A fresh tracker.
    pub fn new() -> Self {
        Self::default()
    }

    /// Forgets partial sequences and the running command (output was
    /// lost); the last known working directory is kept.
    pub fn reset(&mut self) {
        self.scanner.reset();
        self.running = None;
    }

    /// Scans a chunk of output seen at `at`; returns the commands that
    /// finished in it.
    pub fn feed(&mut self, data: &[u8], at: f64) -> Vec<CommandBlock> {
        let mut done = Vec::new();
        for mark in self.scanner.feed(data) {
            match mark {
                Osc133Mark::Cwd(c) => self.cwd = Some(c),
                Osc133Mark::CommandExecuted { command } => self.running = Some((command, at)),
                Osc133Mark::CommandFinished { exit } => {
                    if let Some((command, start)) = self.running.take() {
                        done.push(CommandBlock {
                            command,
                            cwd: self.cwd.clone(),
                            exit,
                            start,
                            end: at,
                        });
                    }
                }
                Osc133Mark::PromptStart | Osc133Mark::CommandStart => {}
            }
        }
        done
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FULL: &[u8] =
        b"\x1b]7;file://host/tmp/my%20dir\x07\x1b]133;A\x07$ \x1b]133;B\x07ls -l\r\n\
\x1b]133;C\x07total 0\r\n\x1b]133;D;2\x1b\\";

    fn marks_in_pieces(data: &[u8], size: usize) -> Vec<Osc133Mark> {
        let mut s = Osc133Scanner::new();
        data.chunks(size).flat_map(|c| s.feed(c)).collect()
    }

    #[test]
    fn finds_marks_whatever_the_chunking() {
        let want = vec![
            Osc133Mark::Cwd("/tmp/my dir".into()),
            Osc133Mark::PromptStart,
            Osc133Mark::CommandStart,
            Osc133Mark::CommandExecuted {
                command: Some("ls -l".into()),
            },
            Osc133Mark::CommandFinished { exit: Some(2) },
        ];
        for size in 1..=FULL.len() {
            assert_eq!(marks_in_pieces(FULL, size), want, "chunk size {size}");
        }
    }

    #[test]
    fn command_text_skips_control_sequences_and_backspace() {
        let mut s = Osc133Scanner::new();
        let data = b"\x1b]133;B\x07\x1b[32mgit\x1b[0m statuz\x08s\x1b]133;C\x07";
        assert_eq!(
            s.feed(data).last(),
            Some(&Osc133Mark::CommandExecuted {
                command: Some("git status".into())
            })
        );
        // C without B: no command text.
        assert_eq!(
            s.feed(b"\x1b]133;C;\x07"),
            vec![Osc133Mark::CommandExecuted { command: None }]
        );
    }

    #[test]
    fn ignores_other_and_broken_sequences() {
        let mut s = Osc133Scanner::new();
        assert!(
            s.feed(b"\x1b]0;title\x07\x1b]133;Z\x07plain text")
                .is_empty()
        );
        // An OSC cut by a new ESC sequence is dropped, the next one counts.
        assert_eq!(
            s.feed(b"\x1b]133;A\x1b]133;D;0\x07"),
            vec![Osc133Mark::CommandFinished { exit: Some(0) }]
        );
        // Oversized payloads are skipped.
        let mut big = b"\x1b]133;D;".to_vec();
        big.extend(std::iter::repeat_n(b'9', MAX_OSC_BYTES));
        big.push(0x07);
        assert!(s.feed(&big).is_empty());
        assert_eq!(
            s.feed(b"\x1b]133;D\x07"),
            vec![Osc133Mark::CommandFinished { exit: None }]
        );
    }

    #[test]
    fn tracker_builds_blocks() {
        let mut t = CommandTracker::new();
        let mut blocks = Vec::new();
        for (i, c) in FULL.chunks(5).enumerate() {
            blocks.extend(t.feed(c, i as f64));
        }
        assert_eq!(blocks.len(), 1);
        let b = &blocks[0];
        assert_eq!(b.command.as_deref(), Some("ls -l"));
        assert_eq!(b.cwd.as_deref(), Some("/tmp/my dir"));
        assert_eq!(b.exit, Some(2));
        assert!(b.start < b.end);
        // D without C is ignored; a reset drops the running command.
        assert!(t.feed(b"\x1b]133;D;0\x07", 50.0).is_empty());
        t.feed(b"\x1b]133;C\x07", 60.0);
        t.reset();
        assert!(t.feed(b"\x1b]133;D;0\x07", 70.0).is_empty());
    }
}
