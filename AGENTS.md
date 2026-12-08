# AGENTS.md — Rules for every AI agent working on this repo

These rules apply to **every** coding agent (Claude Code, Codex, Gemini CLI, OpenCode, Aider, …).
Claude Code additionally reads `CLAUDE.md`, which imports this file.

## 0. Start here

1. Read `plan.md` at the repo root **before doing anything**. It is the single source of truth for
   vision, architecture, decisions and progress.
   - `plan.md` is **gitignored on purpose**. Never commit it, never remove it from `.gitignore`,
     never copy its contents into committed files wholesale.
   - If `plan.md` is missing, stop and ask the human.
2. Find the current phase and the next unchecked task (`- [ ]`). Work on that unless the human
   says otherwise.
3. When a task is done, tick it (`- [x]`) and add a one-line entry to the **Progress log** in
   `plan.md`. Architectural choices go in the **Decision log** (`D-NNN`).

## 1. Product rules (do not drift)

- The product is a **control plane for coding agents** with a first-class terminal at its core.
  Core idea: *"The harness asks. The terminal knows, and the terminal enforces."*
- Core pillars, in priority order: flight recorder + rewind, coordination bus (MCP) + conflict
  radar, policy enforcement, orchestration, harness arena.
- **It is a terminal, never an IDE.** Agents and shells are real terminal tabs, and terminal behaviour
  (keys, scrollback, splits, copy/paste, TUIs) always stays intact and takes priority over app
  features. Rich views (agent activity, timeline, inbox, diffs) are layers or extra tabs on top.
  No code editor, no file-editing explorer, no language tooling; review is read-only.
- UI layout is inspired by Orca (projects → worktrees sidebar, per-worktree tabs/panes, agents as
  terminal tabs). Inspiration only: write original code, keep our own visual identity, never copy
  another product's assets, names or branding.
- **Observability / telemetry export (Langfuse, OpenTelemetry, cost dashboards) is a SIDE
  FEATURE.** Never let it drive architecture or shift the roadmap. It consumes data the core
  already produces; it never adds requirements to the core.
- Harness-neutral: no feature may depend on a single vendor (Anthropic, OpenAI, Google, …).
  Vendor-specific code lives only in its adapter.
- Local-first: no mandatory cloud account, no telemetry sent anywhere without explicit opt-in.

## 2. Architecture rules

- `forged` (Rust daemon) owns all state: PTYs, terminal state, agents, git, storage, policy.
  The UI is a **thin client**. No business logic in the UI.
- UI ↔ daemon communication is JSON-RPC 2.0 over a Unix domain socket (binary frames for PTY data).
  Protocol types are defined in Rust (`crates/forge-protocol`) and **generated** for TypeScript.
  Never hand-write protocol types in TS.
- Keep the three concepts separate: **Terminal** (where processes run), **Harness** (the agent
  tool), **Orchestrator** (coordinates agents).
- Every OS-specific code path must exist for **both Linux and macOS** (`#[cfg(target_os = ...)]`)
  or be explicitly marked unsupported in `plan.md`. Targets: x86_64 + aarch64 on both OSes.
- Don't use Linux-only or macOS-only APIs in shared code. Keep the Windows door open
  (prefer `portable-pty`, `directories`, `keyring`, `notify`).

## 3. Code quality

- Rust: `cargo fmt`, `cargo clippy --all-targets -- -D warnings`, `cargo test` must pass.
  No `unwrap()`/`expect()` in daemon code paths outside tests and startup; use `thiserror` /
  `anyhow` properly.
- TypeScript: `strict` mode, ESLint + Prettier clean, `pnpm typecheck` and `pnpm test` pass.
- Every new feature ships with tests. PTY/process code gets integration tests that run on both
  Linux and macOS CI.
- New dependencies: justify in the PR/commit body. Prefer well-maintained, permissively
  licensed crates/packages (MIT/Apache-2.0/BSD). No GPL in the core without a decision entry.
- No secrets, tokens or personal data in code, fixtures, logs or commits.

## 4. Git rules

### 4.1 Attribution (hard rule)

- **No AI attribution, anywhere.** No `Co-Authored-By:` trailer naming Claude or any other AI,
  no "Generated with …" / "🤖" lines, no AI-tool bylines in commits, PR titles/descriptions,
  review comments, tags, release notes, code comments or docs. Commits are authored by the
  human only; never change `user.name` / `user.email` or pass `--author`.
- Enforced by `.githooks/commit-msg` (enable once per clone: `git config core.hooksPath .githooks`)
  and by the reviewer. Never bypass hooks (`--no-verify`) unless the human asks for it.

### 4.2 Commits

- **Conventional Commits**: `type(scope): summary`. Types: `feat`, `fix`, `refactor`, `perf`,
  `test`, `docs`, `build`, `ci`, `chore`, `revert`. Scopes: `core`, `pty`, `protocol`, `agents`,
  `recorder`, `bus`, `policy`, `git`, `ui`, `ci`, `release`, `deps`.
- Summary: imperative mood ("add", not "added"), lower case, no trailing period, ≤ 72 chars.
- Body (wrapped at 72): *why* the change is made, notable trade-offs, and a justification for
  every new dependency. Reference the plan task or decision (`D-NNN`) in words, not by pasting
  `plan.md` content.
- Breaking protocol/config changes: `!` after the scope and a `BREAKING CHANGE:` footer.
- **Atomic commits**: one logical change per commit; each commit builds and passes tests. Don't
  mix refactors, formatting churn and features. Split unrelated work into separate commits.
- **Stage explicitly** (`git add <paths>`); never `git add -A` / `git add .` blindly. Review
  `git diff --staged` before committing.
- Never commit: `plan.md`, `master-prompt.md`, `.env*`, `.claude/settings.local.json`, secrets,
  build output, large binaries, editor/OS junk. Lockfiles (`Cargo.lock`, `pnpm-lock.yaml`) **are**
  committed and updated in the same commit as the manifest change.

### 4.3 Branches and history

- `main` is always releasable. Once the repo has a remote, never commit to `main` directly:
  branch as `feat/<phase>-<slug>`, `fix/<slug>`, `chore/<slug>`, `docs/<slug>`.
- Keep branches short-lived and up to date by **rebasing** your own unpublished branch on `main`;
  don't merge `main` into feature branches.
- Merge to `main` through a PR with CI green; prefer squash or rebase merges for a linear history.
- Never force-push to shared branches, rewrite published history, delete branches or tags, or run
  `git reset --hard` / `git clean -fdx` / `git checkout -- .` on uncommitted work without the
  human's explicit ask. `--force-with-lease` on your own feature branch only, when asked.
- Releases are annotated tags `vMAJOR.MINOR.PATCH` created by the release workflow or the human.

### 4.4 Pull requests

- Title in Conventional Commit form. Description: what, why, how it was tested, linked plan task,
  screenshots for UI changes, new dependencies with justification. No AI attribution (4.1).
- Small and focused; one PR per task where possible.

### 4.5 When to commit

- Commit only when the human asks (or the workflow they set up says so). Subagents never commit;
  the orchestrator commits after the reviewer has passed the change.

## 5. Safety

- Never run destructive commands (`rm -rf` outside build dirs, `git reset --hard`, dropping data)
  without explicit confirmation.
- When testing agent spawning, sandboxing or policy code, use throwaway directories under the
  system temp dir, never the user's real projects.
