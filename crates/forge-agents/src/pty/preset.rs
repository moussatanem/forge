//! Per-harness prompt heuristics for terminal (PTY) agents (D-040).
//!
//! A [`Preset`] is a list of [`Rule`]s matched against the ANSI-stripped
//! tail of the terminal output. Vendor knowledge (the exact wording of a
//! harness's approval dialogs) lives only here. Every preset ends with the
//! generic rules, so a `(y/n)` question is caught for any harness.
//!
//! Everything is best-effort: a missed prompt only means the agent shows as
//! idle instead of waiting; a false positive only adds an inbox `attention`
//! item. Forge never answers a prompt itself.

use std::sync::OnceLock;

use regex::Regex;

/// What a matched prompt asks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PromptKind {
    /// A yes/no style approval (maps to `WaitingApproval` + an attention item).
    Approval,
    /// Free input such as a password or "press Enter" (maps to `WaitingInput`).
    Input,
}

/// Which part of the tail a rule looks at.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scope {
    /// Only the unterminated last line (the text after the last newline).
    /// Right for line-oriented prompts: once the user presses Enter the
    /// prompt is no longer the current line.
    CurrentLine,
    /// The last `n` non-empty lines. Right for full-screen TUIs that draw a
    /// dialog and then park the cursor elsewhere.
    Recent(usize),
}

/// One heuristic.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rule {
    /// Regex, matched per cleaned line (see [`clean_line`]).
    pub pattern: &'static str,
    /// What a match means.
    pub kind: PromptKind,
    /// Where to look.
    pub scope: Scope,
}

/// Lines (from the matching one upwards) searched for a question to use as
/// the attention title.
const TITLE_LOOKBACK: usize = 6;
/// Max chars in an attention title.
const TITLE_MAX: usize = 120;
/// Max non-empty lines in an attention excerpt.
const EXCERPT_LINES: usize = 10;
/// Max chars in an attention excerpt.
const EXCERPT_MAX: usize = 800;

const fn approval(pattern: &'static str, scope: Scope) -> Rule {
    Rule {
        pattern,
        kind: PromptKind::Approval,
        scope,
    }
}

const fn input(pattern: &'static str, scope: Scope) -> Rule {
    Rule {
        pattern,
        kind: PromptKind::Input,
        scope,
    }
}

/// Dialog window for full-screen TUIs.
const TUI: Scope = Scope::Recent(10);

/// Claude Code (`claude`, interactive TUI). Wording checked against the
/// strings shipped in Claude Code 2.1.339: "Do you want to proceed?",
/// "Do you want to allow …", "Yes, and don't ask again …",
/// "No, and tell Claude what to do differently", the startup
/// "Do you trust the files in this folder?" dialog. The question line itself
/// is used as the title, not as a trigger: a reply that merely ends with
/// "Do you want me to …?" is not a dialog.
pub const CLAUDE_RULES: &[Rule] = &[
    approval(r"^(?:[❯›>]\s*)?1\.\s*(?:Yes|Allow)\b", TUI),
    approval(r"\bYes, and don't ask again\b", TUI),
    approval(r"\bNo, and tell Claude what to do differently\b", TUI),
    approval(r"\bDo you trust the files in this folder\?", TUI),
];

/// Codex CLI (`codex`, interactive TUI): approval overlay ("Would you like
/// to run the following command?", numbered options, "No, and tell Codex
/// what to do differently") and the older `[y] Yes / [n] No` overlay.
pub const CODEX_RULES: &[Rule] = &[
    approval(r"^(?:[❯›>]\s*)?1\.\s*(?:Yes|Allow)\b", TUI),
    approval(r"\bNo, and tell Codex what to do differently\b", TUI),
    approval(
        r"\bWould you like to (?:run|make|apply) the following\b",
        TUI,
    ),
    approval(r"\bAllow command\?", TUI),
];

/// Aider: `confirm_ask` prompts such as
/// `Add file to the chat? (Y)es/(N)o/(A)ll/(S)kip all/(D)on't ask again [Yes]:`.
pub const AIDER_RULES: &[Rule] = &[approval(r"\(Y\)es/\(N\)o\b", Scope::CurrentLine)];

/// Any CLI: line-oriented yes/no questions and input prompts.
pub const GENERIC_RULES: &[Rule] = &[
    approval(r"(?i)\((?:y/n|yes/no)\)", Scope::CurrentLine),
    approval(r"(?i)\[(?:y/n|yes/no)\]", Scope::CurrentLine),
    approval(
        r"(?i)\b(?:continue|proceed)\?\s*\S{0,8}$",
        Scope::CurrentLine,
    ),
    approval(r"(?i)\bare you sure\b.*\?", Scope::CurrentLine),
    input(
        r"(?i)\bpress (?:enter|return|any key)\b",
        Scope::CurrentLine,
    ),
    input(
        r"(?i)\b(?:password|passphrase)\b[^:]*:\s*$",
        Scope::CurrentLine,
    ),
];

/// How a terminal harness gets the agent's first prompt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InitialPromptMode {
    /// As the last command-line argument, after `--` (Claude Code:
    /// `claude [options] [command] [prompt]`, checked against
    /// `claude --help` of 2.1.339). Nothing is typed into the terminal.
    Argument,
    /// Typed into the terminal, but only once the program has shown output,
    /// gone quiet, and no approval or input rule matches; otherwise the
    /// prompt is dropped and an attention item raised. Never typed into a
    /// dialog.
    TypeWhenReady,
}

/// Longest first prompt passed as an argument; longer ones fall back to
/// [`InitialPromptMode::TypeWhenReady`]. Well below Linux's 128 KiB
/// per-argument limit.
pub const PROMPT_ARG_MAX: usize = 64 * 1024;

/// `true` when `prompt` can be passed as a command-line argument: no NUL,
/// within [`PROMPT_ARG_MAX`], and at least two words. A single word could
/// equal a subcommand name (`claude update`) and run that instead, even
/// after `--`.
pub fn prompt_fits_argument(prompt: &str) -> bool {
    !prompt.contains('\0')
        && prompt.len() <= PROMPT_ARG_MAX
        && prompt.split_whitespace().nth(1).is_some()
}

/// Which heuristics to use for a harness.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum PresetId {
    /// Claude Code in its terminal UI.
    ClaudeCli,
    /// Codex CLI in its terminal UI.
    CodexCli,
    /// Aider.
    Aider,
    /// Any other command.
    Generic,
}

impl PresetId {
    /// Every preset, for tests.
    pub const ALL: [PresetId; 4] = [
        PresetId::ClaudeCli,
        PresetId::CodexCli,
        PresetId::Aider,
        PresetId::Generic,
    ];

    /// Preset for a registry harness id; unknown ids get [`PresetId::Generic`].
    pub fn for_harness(harness_id: &str) -> Self {
        match harness_id {
            "claude-cli" => Self::ClaudeCli,
            "codex-cli" => Self::CodexCli,
            "aider" => Self::Aider,
            _ => Self::Generic,
        }
    }

    /// Harness-specific rules (generic rules are appended by [`Preset`]).
    pub fn specific_rules(self) -> &'static [Rule] {
        match self {
            Self::ClaudeCli => CLAUDE_RULES,
            Self::CodexCli => CODEX_RULES,
            Self::Aider => AIDER_RULES,
            Self::Generic => &[],
        }
    }

    /// Bytes that interrupt the running turn. Claude Code and Codex use Esc
    /// (a second Ctrl-C can quit Claude Code; Codex shows "esc to
    /// interrupt"); everything else gets Ctrl-C.
    pub fn cancel_sequence(self) -> &'static [u8] {
        match self {
            Self::ClaudeCli | Self::CodexCli => b"\x1b",
            Self::Aider | Self::Generic => b"\x03",
        }
    }

    /// `true` when the harness takes its first prompt as a command-line
    /// argument ([`InitialPromptMode::Argument`]), so a primer such as fork
    /// context can be handed over without typing anything into the
    /// terminal. Presets without it get the primer as a file instead (see
    /// [`crate::primer`]); a primer is never typed (D-040, D-062).
    pub fn accepts_prompt_argument(self) -> bool {
        self.initial_prompt_mode() == InitialPromptMode::Argument
    }

    /// How the first prompt reaches the harness.
    pub fn initial_prompt_mode(self) -> InitialPromptMode {
        match self {
            Self::ClaudeCli => InitialPromptMode::Argument,
            Self::CodexCli | Self::Aider | Self::Generic => InitialPromptMode::TypeWhenReady,
        }
    }

    /// The compiled preset (built once per process).
    pub fn preset(self) -> &'static Preset {
        static CELLS: [OnceLock<Preset>; 4] = [
            OnceLock::new(),
            OnceLock::new(),
            OnceLock::new(),
            OnceLock::new(),
        ];
        let i = match self {
            Self::ClaudeCli => 0,
            Self::CodexCli => 1,
            Self::Aider => 2,
            Self::Generic => 3,
        };
        CELLS[i].get_or_init(|| Preset::compile(self))
    }
}

/// A detected prompt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Detected {
    /// What it asks for.
    pub kind: PromptKind,
    /// Short title: the question line when there is one, else the matching
    /// line.
    pub title: String,
    /// The last lines of the terminal around the prompt (cleaned text).
    pub excerpt: String,
}

struct Compiled {
    re: Regex,
    kind: PromptKind,
    scope: Scope,
}

/// Compiled rules of one preset.
pub struct Preset {
    id: PresetId,
    rules: Vec<Compiled>,
}

impl std::fmt::Debug for Preset {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Preset")
            .field("id", &self.id)
            .field("rules", &self.rules.len())
            .finish()
    }
}

impl Preset {
    fn compile(id: PresetId) -> Self {
        let rules = id
            .specific_rules()
            .iter()
            .chain(GENERIC_RULES)
            .filter_map(|r| match Regex::new(r.pattern) {
                Ok(re) => Some(Compiled {
                    re,
                    kind: r.kind,
                    scope: r.scope,
                }),
                Err(e) => {
                    // Patterns are constants covered by tests; never fatal.
                    tracing::warn!(pattern = r.pattern, "pty preset: bad regex: {e}");
                    None
                }
            })
            .collect();
        Self { id, rules }
    }

    /// Which preset this is.
    pub fn id(&self) -> PresetId {
        self.id
    }

    /// Number of compiled rules (generic ones included).
    pub fn rule_count(&self) -> usize {
        self.rules.len()
    }

    /// Looks for a prompt at the end of `tail` (ANSI-stripped text). Rules
    /// are tried in order; the first match wins.
    pub fn classify(&self, tail: &str) -> Option<Detected> {
        let lines: Vec<String> = tail.split('\n').map(clean_line).collect();
        // Index of the last line that is not blank, plus the current line.
        let current = lines.last().map(String::as_str).unwrap_or("");
        let non_empty: Vec<&str> = lines
            .iter()
            .map(String::as_str)
            .filter(|l| !l.is_empty())
            .collect();
        for rule in &self.rules {
            match rule.scope {
                Scope::CurrentLine => {
                    if !current.is_empty() && rule.re.is_match(current) {
                        let n = non_empty.len();
                        return Some(detected(rule.kind, &non_empty, n.saturating_sub(1)));
                    }
                }
                Scope::Recent(n) => {
                    let start = non_empty.len().saturating_sub(n);
                    let hit = (start..non_empty.len())
                        .rev()
                        .find(|&i| rule.re.is_match(non_empty[i]));
                    if let Some(i) = hit {
                        return Some(detected(rule.kind, &non_empty, i));
                    }
                }
            }
        }
        None
    }
}

/// The last lines of `tail` (cleaned, non-empty), bounded like an
/// attention excerpt.
pub fn excerpt(tail: &str) -> String {
    let lines: Vec<String> = tail
        .split('\n')
        .map(clean_line)
        .filter(|l| !l.is_empty())
        .collect();
    let start = lines.len().saturating_sub(EXCERPT_LINES);
    truncate_front(&lines[start..].join("\n"), EXCERPT_MAX)
}

fn detected(kind: PromptKind, lines: &[&str], hit: usize) -> Detected {
    let from = hit.saturating_sub(TITLE_LOOKBACK - 1);
    let title_line = (from..=hit)
        .rev()
        .map(|i| lines.get(i).copied().unwrap_or(""))
        .find(|l| l.ends_with('?'))
        .or_else(|| lines.get(hit).copied())
        .unwrap_or("");
    let start = lines.len().saturating_sub(EXCERPT_LINES);
    let excerpt = lines.get(start..).unwrap_or(&[]).join("\n");
    Detected {
        kind,
        title: truncate(title_line, TITLE_MAX),
        excerpt: truncate_front(&excerpt, EXCERPT_MAX),
    }
}

/// Box-drawing and frame characters TUIs put around dialogs.
fn is_frame(c: char) -> bool {
    c.is_whitespace() || ('\u{2500}'..='\u{259F}').contains(&c) || c == '|'
}

/// Trims whitespace and dialog frame characters from both ends of a line.
pub fn clean_line(line: &str) -> String {
    line.trim_matches(is_frame).to_owned()
}

/// The last line of `tail` with a letter or digit, trimmed to `max` chars.
pub fn last_meaningful_line(tail: &str, max: usize) -> Option<String> {
    tail.split('\n')
        .rev()
        .map(clean_line)
        .find(|l| l.chars().any(char::is_alphanumeric))
        .map(|l| truncate(&l, max))
}

/// First `max` chars of `s`, with an ellipsis when cut.
pub fn truncate(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        return s.to_owned();
    }
    let mut out: String = s.chars().take(max.saturating_sub(1)).collect();
    out.push('…');
    out
}

/// Last `max` chars of `s`, with an ellipsis when cut.
fn truncate_front(s: &str, max: usize) -> String {
    let n = s.chars().count();
    if n <= max {
        return s.to_owned();
    }
    let mut out = String::from("…");
    out.extend(s.chars().skip(n - max.saturating_sub(1)));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_pattern_compiles() {
        for id in PresetId::ALL {
            let want = id.specific_rules().len() + GENERIC_RULES.len();
            assert_eq!(id.preset().rule_count(), want, "{id:?}");
        }
    }

    #[test]
    fn cancel_sequences() {
        assert_eq!(PresetId::ClaudeCli.cancel_sequence(), b"\x1b");
        assert_eq!(PresetId::CodexCli.cancel_sequence(), b"\x1b");
        assert_eq!(PresetId::Aider.cancel_sequence(), b"\x03");
        assert_eq!(PresetId::Generic.cancel_sequence(), b"\x03");
    }

    #[test]
    fn harness_ids_map_to_presets() {
        assert_eq!(PresetId::for_harness("claude-cli"), PresetId::ClaudeCli);
        assert_eq!(PresetId::for_harness("codex-cli"), PresetId::CodexCli);
        assert_eq!(PresetId::for_harness("aider"), PresetId::Aider);
        assert_eq!(PresetId::for_harness("custom"), PresetId::Generic);
        assert_eq!(PresetId::for_harness("whatever"), PresetId::Generic);
    }

    fn classify(id: PresetId, tail: &str) -> Option<Detected> {
        id.preset().classify(tail)
    }

    #[test]
    fn generic_yes_no_on_the_current_line() {
        for tail in [
            "building...\nDelete 3 files? (y/n) ",
            "Overwrite config [Y/n] ",
            "Overwrite config [y/N]",
            "Proceed? (yes/no) ",
            "Continue? ",
            "Are you sure you want to drop the table? ",
        ] {
            let d = classify(PresetId::Generic, tail).unwrap_or_else(|| panic!("{tail:?}"));
            assert_eq!(d.kind, PromptKind::Approval, "{tail:?}");
        }
        let d = classify(PresetId::Generic, "x\nDelete 3 files? (y/n) ").unwrap();
        assert_eq!(d.title, "Delete 3 files? (y/n)");
    }

    #[test]
    fn answered_prompt_no_longer_matches() {
        // Enter pressed: the prompt is no longer the current line.
        assert_eq!(classify(PresetId::Generic, "Delete? (y/n) y\n"), None);
        assert_eq!(classify(PresetId::Generic, "Delete? (y/n) y\ndone\n"), None);
        // Answer typed but not submitted yet: still waiting.
        assert!(classify(PresetId::Generic, "Delete? (y/n) y").is_some());
    }

    #[test]
    fn generic_input_prompts() {
        for tail in [
            "Password: ",
            "Enter passphrase for key '/k': ",
            "Press Enter to continue",
        ] {
            let d = classify(PresetId::Generic, tail).unwrap_or_else(|| panic!("{tail:?}"));
            assert_eq!(d.kind, PromptKind::Input, "{tail:?}");
        }
    }

    #[test]
    fn ordinary_output_is_not_a_prompt() {
        for tail in [
            "",
            "Compiling forge v0.1\n",
            "the y/n flag is documented here\n",
            "Should we continue? I think so.\n",
            "1. Yes we can\n",
        ] {
            assert_eq!(classify(PresetId::Generic, tail), None, "{tail:?}");
        }
    }

    #[test]
    fn claude_dialog_inside_a_frame() {
        let tail = "╭────────╮\n│ Bash command │\n│   rm -rf build │\n│ Do you want to proceed? │\n\
                    │ ❯ 1. Yes │\n│   2. Yes, and don't ask again for rm commands │\n\
                    │   3. No, and tell Claude what to do differently (esc) │\n╰────────╯\n";
        let d = classify(PresetId::ClaudeCli, tail).unwrap();
        assert_eq!(d.kind, PromptKind::Approval);
        assert_eq!(d.title, "Do you want to proceed?");
        assert!(d.excerpt.contains("rm -rf build"), "{}", d.excerpt);
        // The generic preset does not know this dialog.
        assert_eq!(classify(PresetId::Generic, tail), None);
    }

    #[test]
    fn claude_reply_ending_in_a_question_is_not_a_dialog() {
        let tail =
            "⏺ Done. Do you want me to add tests too?\n\n╭──╮\n│ > │\n╰──╯\n  ? for shortcuts\n";
        assert_eq!(classify(PresetId::ClaudeCli, tail), None);
    }

    #[test]
    fn aider_confirm() {
        let tail = "Add file to the chat? (Y)es/(N)o/(A)ll/(S)kip all/(D)on't ask again [Yes]: ";
        let d = classify(PresetId::Aider, tail).unwrap();
        assert_eq!(d.kind, PromptKind::Approval);
    }

    #[test]
    fn initial_prompt_modes() {
        assert_eq!(
            PresetId::ClaudeCli.initial_prompt_mode(),
            InitialPromptMode::Argument
        );
        assert!(PresetId::ClaudeCli.accepts_prompt_argument());
        for id in [PresetId::CodexCli, PresetId::Aider, PresetId::Generic] {
            assert_eq!(id.initial_prompt_mode(), InitialPromptMode::TypeWhenReady);
            assert!(!id.accepts_prompt_argument());
        }
        assert!(prompt_fits_argument("fix the build"));
        assert!(prompt_fits_argument("-p looks like a flag"));
        assert!(!prompt_fits_argument("update"), "could be a subcommand");
        assert!(!prompt_fits_argument("  doctor \n"));
        assert!(!prompt_fits_argument("a\0b c"));
        assert!(!prompt_fits_argument(&"word ".repeat(PROMPT_ARG_MAX)));
    }

    #[test]
    fn excerpt_keeps_last_lines() {
        let tail: String = (0..30).map(|i| format!("line {i}\n")).collect();
        let e = excerpt(&tail);
        assert!(e.starts_with("line 20") && e.ends_with("line 29"), "{e}");
        assert_eq!(excerpt(""), "");
    }

    #[test]
    fn helpers() {
        assert_eq!(clean_line("│  hi │ "), "hi");
        assert_eq!(truncate("abcdef", 4), "abc…");
        assert_eq!(truncate("abc", 4), "abc");
        assert_eq!(truncate_front("abcdef", 4), "…def");
        assert_eq!(
            last_meaningful_line("a\nworking on it\n╰──╯\n\n", 80).as_deref(),
            Some("working on it")
        );
    }
}
