# Forge architecture

> **Status: pre-alpha.** Forge is a working name. Much of what this document describes is the
> *target* design: some components exist only as stubs or are still planned. See
> [Status](#status) at the end.

## What Forge is

Forge is a **control plane for coding agents** with a first-class terminal at its core. It runs
agent harnesses such as Claude Code, Codex, Gemini CLI, OpenCode, Aider and custom CLIs side by
side. It records what they actually do, lets them coordinate and enforces one policy on all of
them at the operating-system level. Forge owns the PTY, the filesystem view and (optionally) the
network of every agent, whichever vendor built it:

> *The harness asks. The terminal knows, and the terminal enforces.*

Forge is harness-neutral and local-first. It needs no account and sends no telemetry unless you
opt in.

## Components

```
┌──────────────────── Desktop app (Electron) ────────────────────┐
│ React UI: Control room · Terminals · Inbox · Timeline/Rewind   │
│ Orchestration graph · Git/diffs · Policy center · Settings     │
└───────────────▲────────────────────────────────────────────────┘
                │ JSON-RPC 2.0 over Unix socket (+ binary PTY frames)
┌───────────────┴──────────────── forged (Rust daemon) ──────────┐
│ Session/PTY manager ─ headless terminal state                  │
│ Workspace + worktree manager ─ Git                             │
│ Agent manager ─ adapters (ACP · harness-specific · generic PTY)│
│ forge-bus: MCP server exposed to agents                        │
│ Recorder: event log + shadow-git snapshots                     │
│ Conflict radar ─ file watching                                 │
│ Policy engine: Landlock / Seatbelt / egress proxy / approvals  │
│ Store: SQLite + scrollback files ─ internal event bus          │
│ (optional, side feature) OpenTelemetry exporter                │
└────────────────────────────────────────────────────────────────┘
        ▲                         ▲
        │ PTY / stdio / ACP       │ MCP (per-agent identity)
   agent harness processes, each in its own worktree and sandbox
```

## Three separate concepts

Forge keeps these apart in code, in the protocol and in the UI:

- **Terminal**: where processes run. A PTY session with a shell or command, its screen state and
  scrollback.
- **Harness**: the agent tool, for example Claude Code, Codex or Gemini CLI. Forge talks to it
  through an adapter and never assumes a particular vendor.
- **Orchestrator**: Forge itself, which coordinates agents (tasks, parent/child, handoffs,
  conflicts and policy).

A harness usually runs *inside* a terminal session, but a terminal is not an agent, and Forge's
orchestration is not tied to any one harness's own sub-agent features.

## Daemon owns state, UI is a thin client

`forged` is a per-user Rust daemon (tokio). It owns **all** state: PTYs, terminal state, agents,
git operations, storage, the coordination bus and policy. Clients hold no business logic:

- The **desktop app** (Electron + React) renders state and sends user intents.
- The **`forge` CLI** (`forge ls`, `forge attach`, `forge kill`, `forge policy check`, ...) uses the
  same protocol.

As a result:

- Sessions survive when the UI closes and can be reattached.
- Another UI could replace the current one.
- A remote daemon over SSH can be added later without redesign.

## IPC

- **Transport:** a Unix domain socket per user.
  - Linux: `$XDG_RUNTIME_DIR/forge/forged.sock`
  - macOS: `~/Library/Application Support/forge/forged.sock`
- **Control channel:** JSON-RPC 2.0 requests, responses and notifications, starting with a
  versioned handshake.
- **Data channel:** PTY input and output travel as **binary frames** on the same connection, so
  terminal bytes never get JSON-encoded.
- **Events:** clients call `subscribe(topics)` and receive notifications such as session output
  availability, agent status changes, inbox items and radar alerts.
- **Single source of protocol types:** all request, response and event types are defined in Rust
  in `crates/forge-protocol`. TypeScript types are **generated** from them into
  `packages/protocol-ts`. Never hand-write or hand-edit protocol types in TypeScript.

## Crate map

| Crate | Role |
|---|---|
| `forged` | Daemon binary: lifecycle, socket server, wiring of all subsystems. |
| `forge-protocol` | JSON-RPC types, framing, handshake, TypeScript generation. |
| `forge-pty` | PTY spawn/write/resize/kill (`portable-pty`), process groups, headless terminal state (`alacritty_terminal`). |
| `forge-store` | SQLite storage, migrations, append-only scrollback files. |
| `forge-git` | Worktrees, status, diff, log. Uses the `git` CLI for writes and `gix` for fast reads. |
| `forge-agents` | `Agent` trait, lifecycle state machine, adapters (ACP, harness-specific, generic PTY). |
| `forge-bus` | Local MCP server injected into each agent: identity, coordination and human-in-the-loop tools. |
| `forge-recorder` | Per-run event log, shadow-git snapshots, rewind and fork, agent blame. |
| `forge-radar` | Watches worktrees and detects overlapping edits between agents before merge. |
| `forge-policy` | Policy file engine, OS sandboxes (Landlock, Seatbelt), egress proxy, approval routing. |
| `forge-cli` | The `forge` command-line client. |
| `forge-otel` | *(Optional side feature, off by default)* Exports runs and steps as OpenTelemetry traces. |

Other top-level directories:

- `apps/desktop`: Electron main process, preload and React UI (xterm.js, React Flow, diff views).
- `packages/protocol-ts`: generated protocol types.
- `docs/`: public documentation.

## Data model (overview)

```
Workspace (repo root)
 └─ Worktree (path, branch)
     └─ Session (PTY: command, cwd, env, size, state)

Agent (harness, adapter, parent, worktree, session, status, policy)
 └─ Run (one task execution)
     └─ Step (seq, kind, payload, timestamp)
          kind ∈ message | tool_call | command | file_change | permission | policy_decision
          └─ Snapshot (shadow-git commit for steps that changed files)

Claim   (agent, path glob, expiry)       coordination via the bus
Policy  (parsed policy file + hash)      recorded on every Run
Task / Workflow                          orchestration (planned)
```

Structured data lives in SQLite. Scrollback lives in size-capped append-only files. Snapshots
live in a **separate shadow git directory per worktree** inside Forge's app data. Rewind never
touches the user's own repository history.

By default each agent gets its own worktree, which keeps change attribution and rewind simple.

## Protocol namespaces

| Namespace | Covers |
|---|---|
| `system.*` | Handshake, version, health, shutdown. |
| `workspace.*` | Repos, worktrees, git status and diffs. |
| `session.*` | `create`, `write`, `resize`, `attach`, `detach`, `snapshot`, kill. |
| `agent.*` | Launch, interrupt, stop, status, detected harnesses. |
| `inbox.*` | Permission requests and questions from all agents; approve or reject. |
| `recorder.*` | Runs, steps, timeline, `rewind`, `fork`, blame, export. |
| `bus.*` | Claims, notes, handoffs, bus activity. |
| `radar.*` | Overlap reports and actions. |
| `policy.*` | Effective policy, validation, decision history, emergency stop. |
| `task.*` | Tasks, dependencies, workflows (planned). |
| `arena.*` | Same task on several harnesses, comparison (planned). |

`subscribe(topics)` delivers events.

## Agents and harness neutrality

- The preferred integration is the **Agent Client Protocol (ACP)**.
- Harnesses without ACP get a dedicated adapter.
- Any other CLI agent runs through a **generic PTY adapter** that infers status from the terminal.
- Vendor-specific code lives **only** inside its adapter. No core feature may depend on a single
  vendor.
- Every agent can reach the `forge-bus` MCP server, which offers tools such as `list_agents`,
  `read_terminal`, `ask_human`, `claim_files` and `handoff`. Agents from different vendors can use
  it to coordinate.

## Security model (high level)

- **Daemon socket:** created with `0600` permissions, and every connection must complete a
  per-connection token handshake before any other call.
- **Agent bus:** each agent gets its own identity token on the MCP server, so actions are
  attributable and can be checked against policy.
- **Policy enforcement below the harness:** a repo policy file (plus user defaults) declares
  filesystem scopes, network allow-lists, command rules and approval requirements. Forge enforces
  it at the OS level, regardless of the harness's own permission mode:
  - **Linux:** Landlock filesystem rules applied to the child process before exec. Network goes
    through namespaces and the proxy where available.
  - **macOS:** a generated Seatbelt profile, with network restricted to the local proxy.
  - **Egress proxy:** an in-daemon HTTP(S) CONNECT proxy with a domain allow-list. Each request is
    logged as a recorder step.
  - **Approvals:** harness permission requests go through policy first and are auto-allowed,
    auto-denied or sent to the inbox.
- **Fail closed:** if the requested sandbox cannot be applied (missing kernel support,
  unsupported OS feature), the agent does not start unsandboxed.
- **Emergency stop:** freeze, resume or kill one agent or all agents by process group.
- **Desktop app:** Electron with context isolation, sandboxed renderers, no Node integration and a
  minimal preload bridge.

## Platform support

| OS | x86_64 | aarch64 |
|---|---|---|
| Linux | Supported target | Supported target |
| macOS | Supported target | Supported target |
| Windows | Later (not blocked by design) | Later |

Every OS-specific code path exists for both Linux and macOS, or is explicitly marked unsupported.
Shared code avoids OS-only APIs and prefers portable crates (`portable-pty`, `directories`,
`keyring`, `notify`), which keeps Windows (ConPTY) possible later.

## Performance budgets

These are measured in CI benchmarks once the terminal UI lands:

- Keystroke to glyph on screen: p95 < 16 ms locally.
- `cat` of a 100 MB file does not freeze the UI. The daemon throttles frames.
- Daemon idle RSS < 60 MB, plus less than 15 MB per idle session.
- UI cold start < 1.5 s on a mid-range laptop.
- 20 concurrent agents without UI jank.

## Status

Forge is **pre-alpha** and under active early development.

- **Current work:** repository bootstrap and technical spikes (PTY over a Unix socket, renderer
  performance, sandbox feasibility, harness integration points).
- **Next:** the daemon and terminal core.
- **Later:** agent runtime, flight recorder, coordination bus, conflict radar, policy enforcement,
  orchestration and the harness arena.
- **Not stable yet:** the protocol, policy file format and data model can change.

## License

Apache-2.0. See [`LICENSE`](../LICENSE).
