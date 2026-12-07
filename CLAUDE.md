# CLAUDE.md

@AGENTS.md

Everything in `AGENTS.md` applies. The rules below are specific to Claude Code.

## You MUST use a sub-agent architecture

The main session is the **orchestrator**. It plans, delegates, integrates and verifies. It does
not do large implementation work itself.

### Orchestrator workflow (every non-trivial task)

1. **Load context**: read `plan.md`, find the current phase and the next unchecked task.
2. **Plan**: for anything touching more than one area or more than ~50 lines, delegate design to
   the `architect` subagent first and get a short plan (files, interfaces, tests).
3. **Split** the work into subtasks that each belong to exactly one area (table below).
4. **Delegate** each subtask to its subagent. Run **independent subtasks in parallel** (several
   Agent calls in one message). Run dependent ones in order (e.g. `forge-protocol` changes
   before UI work that uses them).
5. **Integrate**: check the pieces fit (build, generated types, protocol versions).
6. **Verify**: always run the `reviewer` subagent on the combined change before reporting done
   or committing. Fix what it finds by delegating back to the owning subagent.
7. **Record**: the orchestrator (only) ticks tasks and updates the Progress / Decision logs in
   `plan.md`, then commits if the human asked.

Trivial edits (typo, one-line config, renaming) may be done directly without delegating.

### Subagents (`.claude/agents/`)

| Subagent | Owns |
|---|---|
| `architect` | Design, ADRs, interfaces, breaking work into tasks. Read-only. |
| `rust-core` | `crates/forged`, `forge-pty`, `forge-protocol`, `forge-store`, `forge-git`, `forge-recorder` |
| `agent-integrations` | `crates/forge-agents`, `forge-bus` (MCP server), harness adapters (ACP, Claude Code, Codex, Gemini, generic PTY) |
| `security-policy` | `crates/forge-policy`: sandboxing (Landlock, Seatbelt), network proxy, policy engine |
| `frontend` | `apps/desktop`: Electron main/preload, React UI, xterm.js, React Flow, diff views |
| `platform-release` | CI, cross-arch builds, packaging (AppImage/deb/rpm/dmg), signing, notarization, auto-update |
| `reviewer` | Reviews diffs against `AGENTS.md`, runs fmt/clippy/tests/typecheck. Read-only for code. |

### Rules for subagents

- Stay inside your area. If a change is needed elsewhere, report it instead of making it.
- Never commit, never edit `plan.md`. Report back: files changed, tests added/run (with
  results), open issues, follow-ups for other areas.
- Briefs from the orchestrator must be self-contained: goal, relevant `plan.md` section, files,
  interfaces to respect, acceptance criteria.

## Committing (orchestrator only, when the human asks)

Follow `AGENTS.md` §4. Concretely:

1. Reviewer has passed the change; fmt/clippy/tests/typecheck/lint are green.
2. Make sure the hook is active: `git config core.hooksPath .githooks`.
3. Stage explicit paths only, then check `git diff --staged --stat` and `git status`: `plan.md`,
   `master-prompt.md`, `.env*`, `.claude/settings.local.json` and build output must not appear.
4. One logical change per commit (Conventional Commits, imperative, ≤ 72-char summary, body
   explains why and justifies new dependencies). Split unrelated work into several commits.
5. **Never** add `Co-Authored-By: Claude` (or any AI) trailers, "Generated with Claude Code" or 🤖
   lines, in commits or PRs. `.claude/settings.json` disables Claude Code's attribution; never
   re-enable it, never pass `--no-verify`, never set `--author` or change git identity.
6. Once a remote exists: work on a branch, push, open a PR; never push to `main`, never force-push
   unless the human asks.

