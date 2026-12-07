# Harness matrix (Spike C: harness reachability)

Status: research spike, 2026-12-07. Sources are listed at the end; each claim is tagged with
the source it comes from. Items marked **(unverified)** were not confirmed against primary
documentation or by running the tool, and must be checked with a contract test before an adapter
relies on them.

Scope: how the control plane can (1) talk to each harness, (2) inject its own MCP server,
(3) see and answer permission requests, (4) read telemetry, (5) run headless in CI.

Versions checked (latest releases on GitHub on 2026-12-07 unless noted):

| Harness | Version referenced | How checked |
|---|---|---|
| Claude Code | 2.1.337 | installed locally; `claude --help`, `claude mcp --help` run (no sessions started) |
| claude-agent-acp (ACP adapter for Claude) | v0.115.0 (2026-12-04) | GitHub releases, README |
| OpenAI Codex CLI | rust-v0.174.0 stable (2026-12-04); 0.176.0 alphas exist | GitHub releases, official docs (not installed) |
| codex-acp (ACP adapter for Codex) | v2.13.0 (2026-12-02) | GitHub releases, README |
| Gemini CLI | v0.72.1 (2026-12-07) | GitHub releases, official docs (not installed) |
| Antigravity CLI (`agy`, Gemini CLI successor) | not pinned | official docs only |
| OpenCode | v2.4.5 (2026-12-04), repo `anomalyco/opencode` | official docs |
| Goose | v1.62.0 (2026-12-04), repo `aaif-goose/goose` | docs + secondary sources |
| Aider | v0.86.0 (2025-08-09, no release since) | GitHub releases |
| Rust `agent-client-protocol` crate | 5.6.1 (2026-11-25), Apache-2.0 | crates.io API |

## 1. Comparison table

| | Claude Code | Codex CLI | Gemini CLI | Antigravity CLI (`agy`) | OpenCode | Goose | Aider |
|---|---|---|---|---|---|---|---|
| **ACP** | Via adapter `@agentclientprotocol/claude-agent-acp` (built on the Claude Agent SDK). Active, frequent releases. | Via adapter `@agentclientprotocol/codex-acp` (wraps `codex app-server`). Active. Not native. | **Native**: `gemini --acp` (older builds: `--experimental-acp`). | **Native**: `agy acp` (ACP v1). | **Native**: `opencode acp` (ACP v1). | **Native**: `goose acp`. | None. |
| **Own structured protocol** | `claude -p --input-format stream-json --output-format stream-json` (Agent SDK wire protocol) | `codex app-server` (JSON-RPC over stdio JSONL; experimental label) and `codex exec --json` | `-o stream-json` (headless, output only) | `-p --input-format stream-json --output-format stream-json` | HTTP server/SDK (not researched) | n/a | none (PTY only) |
| **MCP injection without touching user config** | `--mcp-config <json-or-file>` (+ `--strict-mcp-config`); ACP `session/new.mcpServers` via adapter | `-c mcp_servers.<name>.<key>=...` per-invocation overrides; ACP `mcpServers` via adapter; or a private `CODEX_HOME` | ACP `session/new.mcpServers`; otherwise `GEMINI_CLI_SYSTEM_SETTINGS_PATH` / `GEMINI_CLI_HOME` to point at a generated settings file | ACP only (`--process-per-session` needed for client HTTP servers); no documented CLI flag/env | ACP `session/new.mcpServers` (stdio + HTTP) | ACP `session/new.mcpServers` | n/a |
| **Permission surface an outside process can answer** | ACP `session/request_permission` (adapter); `PermissionRequest` / `PreToolUse` hooks (incl. `http` hook type) injectable via `--settings`; `--permission-prompt-tool` (MCP tool answers) | ACP `session/request_permission` (adapter); app-server `item/commandExecution/requestApproval`, `item/fileChange/requestApproval`; `PermissionRequest` / `PreToolUse` hooks (need hook trust) | ACP `session/request_permission`; `BeforeTool` hook (deny/allow); policy engine TOML (`allow`/`deny`/`ask_user`) | ACP permission requests; `PreToolUse` hook with `auto_approve`/`deny`/`ask` ... | ACP permission requests (once / always / reject, with diffs) | ACP permission requests | none: PTY prompt scraping |
| **Token usage** | yes: stream-json `result` (`usage`, `total_cost_usd`, per-model); OTel `claude_code.token.usage` | yes: `exec --json` `turn.completed.usage`; app-server `thread/tokenUsage/updated`; OTel | yes: stream-json `result` stats per model; OTel | yes: json `usage` | yes (ACP updates / `_meta`) | (unverified) | no structured output |
| **Cost (USD)** | yes, client-side estimate (`total_cost_usd`, OTel `claude_code.cost.usage`) | no direct USD field found | no USD field found | no USD field found | (unverified) | (unverified) | no |
| **Context window** | (unverified) via statusLine JSON / ACP `usage_update` from adapter | (unverified) via ACP `usage_update` from adapter | config only (`contextManagement.*`) | (unverified) | reported via ACP (docs say "usage") | (unverified) | no |
| **OTel export** | yes, opt-in env vars (`CLAUDE_CODE_ENABLE_TELEMETRY=1`, `OTEL_*`) | yes, `[otel]` in user config (not allowed in project config) | yes, `telemetry.*` settings / `GEMINI_TELEMETRY_*` env | `--disable-telemetry` flag exists; export (unverified) | (not researched) | (not researched) | no |
| **Resume** | `--resume <id>`, `--continue`, `--session-id`, `--fork-session`; ACP load via adapter (unverified) | `codex exec resume`, `codex resume`, `exec fork`; app-server `thread/resume`/`thread/fork` | `--resume latest|<idx>`; ACP `loadSession` | `--continue`, `--conversation <id>`; ACP load/resume | ACP load/resume/fork | (unverified) | `--restore-chat-history` (unverified) |
| **Headless auth for CI** | `ANTHROPIC_API_KEY` (with `--bare` only API key / `apiKeyHelper`); subscription token via `claude setup-token` | `CODEX_API_KEY` (per-run), `OPENAI_API_KEY` | `GEMINI_API_KEY`; Vertex ADC | cached login from an interactive run, or `GEMINI_API_KEY` in ACP | `opencode auth login` (provider keys) | provider keys | provider keys |

Legend: "via adapter" = a separate process that speaks ACP on one side and the harness's own
SDK/protocol on the other.

## 2. Agent Client Protocol (ACP) baseline

- Spec: agentclientprotocol.com. Stable v1; v2 is in **preview** (2026-12). [S1][S2]
- `session/new` params: `cwd`, `mcpServers` (clients MAY send; agents SHOULD connect to all),
  `additionalDirectories` and `systemPrompt` (capability-gated). Stdio MCP transport is mandatory
  for agents; HTTP and SSE are gated by `mcpCapabilities.http` / `.sse` in the `initialize`
  response. Stdio entries need an absolute `command`. `env`/`headers` are lists of
  `{name, value}`. [S2]
- `session/load` (gated by `agentCapabilities.loadSession`) replays history; `session/resume`
  (gated by `sessionCapabilities.resume`) does not. Both re-take `mcpServers`. [S2]
- `session/request_permission`: params `sessionId`, `toolCall`, `options[]`; option `kind` is
  `allow_once | allow_always | reject_once | reject_always` (a UI hint; the **agent** stores and
  scopes "always" decisions). Response `{"outcome":{"outcome":"selected","optionId":...}}` or
  `{"outcome":{"outcome":"cancelled"}}` (mandatory on turn cancel). Tool call kinds: `read`,
  `edit`, `delete`, `move`, `search`, `execute`, `think`, `fetch`, `switch_mode`, `other`. [S3]
- Telemetry: `session/update` with `sessionUpdate: "usage_update"` (context `used`/`size`,
  optional cumulative `cost`) was **stabilized on 2026-06-05**. Per-turn token usage is a separate
  draft RFD. Emission is optional per agent; adoption varies. [S4]
- MCP-over-ACP (`"type": "acp"` server served back over the ACP connection) exists in v2 preview
  and is supported by claude-agent-acp and codex-acp, not by OpenCode. [S5][S6][S20]
- Rust SDK: `agent-client-protocol` 5.6.1 (2026-11-25, Apache-2.0, ~7.2M downloads), repo
  `agentclientprotocol/rust-sdk`. Provides Client, Agent, Proxy and Conductor roles; v1 default,
  v2 behind `unstable_protocol_v2`; MCP-over-ACP behind `unstable_mcp_over_acp`; sibling crates
  `agent-client-protocol-rmcp` (bridges to the `rmcp` MCP SDK), `-http`, `-test`, `-conductor`.
  Runtime requirements (tokio, `Send` bounds, `LocalSet`) were **not documented on the README**;
  check docs.rs before Phase 4 design. [S7][S8]

## 3. Claude Code

**Version targeted:** 2.1.337 (local). Help output and docs at code.claude.com.

### 3.1 ACP
- No native ACP mode in the CLI (`claude --help` lists none). [local]
- Adapter: `@agentclientprotocol/claude-agent-acp` (repo `agentclientprotocol/claude-agent-acp`,
  formerly under `zed-industries`; the older npm name `claude-code-acp` is believed to be its
  predecessor, **(unverified)**). v0.115.0 on 2026-12-04, ~2.8k stars, Apache-2.0, standalone
  binaries for Linux/macOS/Windows. Built on the official Claude Agent SDK. Supports tool calls
  with permission requests, edit review and diffs, plans/TODOs, subagent transcripts, terminals,
  client MCP servers including MCP-over-ACP, ACP v1 and v2 (preview). If pointed at an existing
  CLI via `CLAUDE_CODE_EXECUTABLE`, it requires Claude Code >= 2.1.328. Organization managed
  setting `disableSideloadFlags` can block client-provided MCP servers (session starts without
  them and shows a notice). [S5]
- Maturity: high release cadence, used by Zed and JetBrains; still pre-1.0.

### 3.2 MCP injection (non-invasive options)
1. `--mcp-config <configs...>`: JSON files **or inline JSON strings**, per launch; nothing
   written to disk. [local]
2. `--strict-mcp-config`: ignore all other MCP configs (user, project `.mcp.json`, plugins).
   Use it only when we want an isolated agent; default should be additive. [local]
3. In stream-json mode the `system/init` event lists `mcp_servers` (`name`, `status`) and
   `mcp_server_errors`; invalid `--mcp-config` entries are skipped silently otherwise, so the
   adapter must check this field. [S10]
4. Via ACP adapter: `session/new.mcpServers`. [S5]
- Avoid: `claude mcp add` (writes to `~/.claude.json` or `.mcp.json`; scopes `local|user|project`). [local]

### 3.3 Permissions and hooks
- Permission modes (`--permission-mode`): `acceptEdits`, `auto`, `bypassPermissions`, `manual`,
  `dontAsk`, `plan`. Since v2.1.302, `-p` runs start in Manual mode when nothing sets a mode.
  [local][S10]
- Outside answering, three options:
  - **ACP adapter**: `session/request_permission` to our client. [S5]
  - **`--permission-prompt-tool <mcp tool>`**: an MCP tool (which `forge-bus` could host)
    answers each permission prompt. Documented in the CLI reference and headless page; hidden from
    the main `--help` list but referenced by `--permission-prompts`. Exact input/output schema
    **(unverified in this spike)**. [S10][local]
  - **Hooks**: `PreToolUse` (`hookSpecificOutput.permissionDecision`: `allow|deny|ask|defer`)
    and `PermissionRequest` (`hookSpecificOutput.decision.behavior`: `allow|deny`, plus
    `updatedInput`, `updatedPermissions`, `message`, `interrupt`). Hook types: `command`,
    `http`, `mcp_tool`, `prompt`, `agent`. Default timeout 600 s for command/http/mcp_tool;
    `PreToolUse` timeout does not block unless `"onFailure": "block"` (>= v2.1.295). [S9]
- Hooks can be supplied per launch with `--settings <file-or-json>` (they run, except under
  `--bare`, where `--settings` hooks are skipped). [S10][local]
- `--permission-prompts none` (>= v2.1.259) denies anything that would prompt; denials appear as
  `permission_denied` system messages and in `result.permission_denials`. [S10]
- **Risk found:** `claude -p` without `--bare` runs the hooks in a project's
  `.claude/settings.json` and connects MCP servers in its `.mcp.json` **even in an untrusted
  folder**, with no trust dialog. Relevant for Phase 7 (a repo can add its own hooks/servers). [S10]

### 3.4 Telemetry
- `--output-format json|stream-json` (with `-p`): `result` carries `usage`, `total_cost_usd`
  (client-side estimate) and a per-model breakdown; `system/init` carries model, tools, MCP
  servers, plugins and a `capabilities` array for feature detection; `system/api_retry` events. [S10]
- `--include-hook-events` adds hook lifecycle events to stream-json. [local]
- OTel (opt-in, env vars): metrics `claude_code.token.usage`, `claude_code.cost.usage`,
  `claude_code.code_edit_tool.decision`, ...; events `claude_code.api_request`,
  `claude_code.tool_decision` (sources `config|hook|user_permanent|user_temporary|user_abort|user_reject`),
  `claude_code.tool_result`. Prompt/response content redacted unless explicitly enabled. Repos
  cannot enable telemetry via project settings. [S11]
- Context window: not reported in the stream-json fields read for this spike; the statusLine
  command input and the ACP adapter's `usage_update` are candidates **(unverified)**.
- Resume: `--resume <id|path>`, `--continue`, `--session-id <uuid>`, `--fork-session`,
  `--no-session-persistence`. [local][S10]

### 3.5 Headless and auth
- `-p` plus `--input-format stream-json` / `--output-format stream-json` gives a bidirectional
  structured session (this is the Agent SDK transport). [local][S10]
- `--bare`: skip hooks, plugins, CLAUDE.md, auto-memory, keychain; auth strictly
  `ANTHROPIC_API_KEY` or `apiKeyHelper` via `--settings`. Recommended for scripted calls; docs say
  it will become the default for `-p`. [local][S10]
- Subscription auth: OAuth login, or `claude setup-token` (long-lived token, requires a
  subscription). Bedrock/Vertex/Foundry use their own credentials. [local]
- `--max-budget-usd` caps spend in `-p`. [local]

## 4. OpenAI Codex CLI

**Version targeted:** 0.174.x (docs as of 2026-12). Not installed locally.

### 4.1 ACP
- **Not native.** Adapter `@agentclientprotocol/codex-acp` (repo `agentclientprotocol/codex-acp`,
  formerly `zed-industries/codex-acp`), v2.13.0 on 2026-12-02. It starts `codex app-server` and
  maps it to ACP over stdio. Supports model/effort/approval/sandbox/permission-profile selection,
  streaming of shell/file/MCP/plan events, permission requests, subagent sessions, mid-turn
  steering, history replay, client MCP servers over stdio, HTTP and MCP-over-ACP. Auth via ACP
  auth methods: ChatGPT login (`NO_BROWSER=1` hides it), `CODEX_API_KEY` / `OPENAI_API_KEY`.
  `CODEX_PATH` selects the Codex binary; `INITIAL_AGENT_MODE` sets `read-only`, `workspace-write`,
  `agent`, `agent-full-access` or `permission-profile:<id>`. [S6][S12]
- Language looks like TypeScript/Node (`package.json`, `tsconfig.json`) **(unverified)**.

### 4.2 Own protocol: `codex app-server`
- JSON-RPC 2.0 (no `jsonrpc` header on the wire), stdio JSONL by default; also `ws://` and
  `unix://` listeners (WebSocket labelled experimental). Thread/turn/item model: `thread/start`,
  `thread/resume`, `thread/fork`, `turn/start`, `turn/steer`, `turn/interrupt`. [S13]
- Server-to-client approvals: `item/commandExecution/requestApproval`,
  `item/fileChange/requestApproval`, `item/permissions/requestApproval`,
  `mcpServer/elicitation/request`, `tool/requestUserInput`. Usage:
  `thread/tokenUsage/updated`. Login: `account/login/start` with `apiKey`, `chatgpt`,
  `chatgptDeviceCode`. [S13]
- Schema is generated per version: `codex app-server generate-json-schema --out <dir>`; good
  basis for contract tests. [S14]
- `thread/start` params seen: `model`, `cwd`, `approvalPolicy`, `sandbox`, `serviceName`
  (+ experimental `permissions`, `dynamicTools`, `historyMode`). A per-thread MCP config field was
  **not found** in the docs read. [S13]

### 4.3 MCP injection
- Config lives in `config.toml` under `[mcp_servers.<name>]` (stdio: `command`, `args`, `env`,
  `env_vars`, `cwd`; HTTP: `url`, `bearer_token_env_var`, `http_headers`, `env_http_headers`;
  plus `enabled`, `required`, `startup_timeout_sec`, `tool_timeout_sec`, `enabled_tools`,
  `disabled_tools`, `default_tools_approval_mode`, `tools.<tool>.approval_mode`). [S15]
- Non-invasive options:
  1. `-c/--config key=value` per invocation, dot notation, TOML-parsed values, e.g.
     `-c 'mcp_servers.forge.command="/abs/forge-bus"'`. The docs show `-c` for arbitrary keys and
     an `mcp_servers.<name>.enabled=false` example; full-table injection via `-c` is
     **(unverified)** until tested. [S16][S17]
  2. ACP adapter `session/new.mcpServers`. [S6]
  3. A private `CODEX_HOME` (holds `config.toml`, auth, history). Downside: auth lives there too,
     so we would have to copy or link credentials; avoid unless 1 and 2 fail. [S16]
  4. Project `.codex/config.toml` loads **only in trusted projects** and is mutating; avoid. [S16]
- `required = true` makes `thread/start` fail if the server does not start: useful to fail closed
  when `forge-bus` is mandatory. [S13][S15]

### 4.4 Permissions and hooks
- `--ask-for-approval/-a`: `on-request | never` (`untrusted` is retired). Config
  `approval_policy` also accepts `{ granular = {...} }`; `approvals_reviewer = "user" | "auto_review"`.
  [S16][S17]
- `--sandbox/-s`: `read-only | workspace-write | danger-full-access`. `--full-auto` is no longer
  supported; `--approve-for-me` = automatic review + workspace-write;
  `--dangerously-bypass-approvals-and-sandbox` (`--yolo`). `codex exec` defaults to read-only. [S17][S18]
- Hooks (`hooks.json` or inline `[hooks]` in `$CODEX_HOME`, `/etc/codex`, trusted `.codex/`):
  `PreToolUse` (deny via `hookSpecificOutput.permissionDecision: "deny"` or exit 2; `"ask"` not
  supported yet), `PermissionRequest` (`hookSpecificOutput.decision.behavior: allow|deny`),
  `PostToolUse`, `UserPromptSubmit`, `Stop`, `SessionStart/End`, `Pre/PostModelRequest` (Post
  has `token_usage`), and more. Non-managed hooks must be **trusted by hash** before they run;
  `--dangerously-bypass-hook-trust` skips that for one invocation. Injecting hooks via `-c` is
  **(unverified)**. [S19]
- Codex's own sandbox (Landlock/Seatbelt based) is independent of ours; when we enforce at the OS
  level, nested sandboxing must be tested (Spike D / Phase 7).

### 4.5 Telemetry
- `codex exec --json`: JSONL events `thread.started`, `turn.started`, `turn.completed`
  (`usage.input_tokens`, `cached_input_tokens`, `output_tokens`, `reasoning_output_tokens`),
  `turn.failed`, `item.*`, `error`. No USD cost field. [S18]
- OTel (`[otel]`, user config only; project config may not set it): `codex.sse_event` (token
  counts), `turn.token_usage` histogram, `codex.tool_decision` (approved/denied, by config or
  user), `codex.tool_result`. [S16]
- `notify = [...]`: program run on `agent-turn-complete` only; notification, not gating. [S16]
- Resume: `codex resume`, `codex exec resume [ID] --last|--all`, `codex exec fork`;
  `--ephemeral` disables persistence. [S17]

### 4.6 Headless and auth
- `codex exec` (non-interactive), `--json`, `-o <file>`, `--output-schema`,
  `--ignore-user-config` (auth still from `CODEX_HOME`), `--skip-git-repo-check`. [S17]
- CI auth: `CODEX_API_KEY=... codex exec ...` per run (docs warn not to set it job-wide where repo
  code runs); `OPENAI_API_KEY`; ChatGPT-managed auth is possible but discouraged for public repos. [S18]

## 5. Gemini CLI (and Antigravity CLI)

**Status change:** Google announced on 2026-05-19 that Gemini CLI is being replaced by
**Antigravity CLI** (`agy`, written in Go, closed source **(unverified)**). From 2026-06-18 Gemini
CLI stopped serving free-tier, Google AI Pro/Ultra and Google One users. It remains usable with
paid Gemini API keys, Gemini Enterprise Agent Platform keys and Code Assist Standard/Enterprise.
The open-source repo is still releasing (v0.72.1 on 2026-12-07). [S21][S22][S23]
Consequence: our "Gemini" adapter must cover both `gemini` and `agy`. Both speak ACP natively,
so the ACP adapter covers both with per-harness launch args.

### 5.1 Gemini CLI
- **ACP: native**, `gemini --acp` (docs list `--experimental-acp` on older builds, so detect by
  version/help). JSON-RPC over stdio; methods `initialize`, `authenticate`, `newSession`,
  `loadSession`, `prompt`, `cancel`, `setSessionMode`, `unstable_setSessionModel`. File reads and
  writes are proxied through the ACP client. Permission requests for MCP tools carry
  `toolCall._meta['gemini-cli'].mcp.{server_name,tool_name}`. [S24][S25]
- MCP from the ACP client: the docs describe the client providing MCP connection details;
  whether they are honored on `session/new.mcpServers` (spec) is believed yes but
  **(unverified)**: test with the fake client. [S24]
- MCP config: `mcpServers.<name>` in `settings.json` (`command`, `args`, `env`, `cwd`, `url`,
  `httpUrl`, `headers`, `timeout`, `trust`, `includeTools`, `excludeTools`); `mcp.allowed`,
  `mcp.excluded`; `--allowed-mcp-server-names`. Avoid underscores in server names (policy
  parser splits on `_`), so name ours `forge-bus`, not `forge_bus`. [S26][S27]
- Non-invasive file-based injection: settings precedence is defaults < system-defaults < user <
  project < **system settings** < env < CLI args. `GEMINI_CLI_SYSTEM_SETTINGS_PATH` points the
  highest-precedence settings file at a file we generate; `GEMINI_CLI_HOME` relocates the whole
  user dir (auth too). `GEMINI_CLI_TRUST_WORKSPACE=true` trusts the workspace for a session. [S27]
  Using the "system" slot for our file means it overrides user values; merge semantics for
  `mcpServers` across layers are **(unverified)**.
- Permissions: `--approval-mode default|auto_edit|yolo|plan`; policy engine TOML rules
  (`allow|deny|ask_user`, priority tiers default<extension<workspace<user<admin; workspace tier
  currently disabled; `--admin-policy <path>` adds admin policy paths). In non-interactive mode
  `ask_user` is treated as `deny`. [S25][S28]
  `--admin-policy` is a candidate for injecting our policy-derived rules per launch.
- Hooks (`hooks` in settings.json): `BeforeTool`, `AfterTool`, `BeforeAgent`, `AfterAgent`,
  `BeforeModel`, `AfterModel`, `BeforeToolSelection`, `SessionStart/End`, `PreCompress`,
  `Notification`. JSON `{"decision":"deny"}` on exit 0, or exit 2 to block; invalid JSON =
  allow (fail-open, note for Phase 7). Project hooks are fingerprinted and need trust. No
  documented hook that answers the interactive permission prompt. [S27][S29]
- Telemetry: headless `-o json` (`response`, `stats`, `error`) and `-o stream-json` (`init`,
  `message`, `tool_use`, `tool_result`, `error`, `result` with per-model token usage). OTel via
  `telemetry.*` or `GEMINI_TELEMETRY_*` env (target `local|gcp`, `otlpEndpoint`, `outfile`).
  No USD cost. [S27][S30]
- Resume: `--resume latest|<index>`, `--list-sessions`; ACP `loadSession`. [S25]
- Headless/auth: `-p`, non-TTY auto-headless; `GEMINI_API_KEY` or Vertex ADC
  (`GOOGLE_CLOUD_PROJECT`, `GOOGLE_CLOUD_LOCATION`). [S25][S30] (auth page not re-read: details
  **(unverified)**)

### 5.2 Antigravity CLI (`agy`)
- **ACP: native**, `agy acp` (ACP v1, stdio, "Antigravity ACP Server"). Flags: `--add-dir`,
  `--agent`, `--sandbox`, `--dangerously-skip-permissions`, `--process-per-session` (required
  for client-configured HTTP MCP servers), `--ide-mcp-port`, `--login`, `--log-file`,
  `--disable-telemetry`. Load/resume/list/close supported. Auth methods: `oauth-personal`,
  `oauth-business`, `gemini-api-key` (`GEMINI_API_KEY`), `agent-platform` (ADC),
  `terminal-login`. Missing credentials -> error `-32000` "Authentication required". [S31][S32]
- MCP config files: `~/.gemini/config/mcp_config.json`, `<workspace>/.agents/mcp_config.json`
  (stdio `command`; HTTP `serverUrl`/`url`; no SSE). No documented flag/env for an alternate
  file, so ACP is the only non-invasive path. [S33]
- Hooks: `.agents/hooks.json`, `~/.gemini/config/hooks.json`; events `SessionStart`,
  `PreToolUse`, `PostToolUse`, `PreInvocation`, `PostInvocation`, `Stop`; `PreToolUse`
  decisions `allow | auto_approve | deny | ask | force_ask | deny_unless_prior_grant`. No
  per-session hook flag documented. [S34]
- Headless: `agy -p`, `--output-format text|json|stream-json` (`init`, `step_update`, `result`),
  `--input-format stream-json`, `--continue`, `--conversation <id>`; unapproved actions are
  soft-denied and the run exits 0. Needs a prior interactive login (cached credentials). [S35]
- ToS caution: a Google forum reply treats wrapping `agy` behind third-party agents as an
  unauthorized client layer; we launch it as the user's own tool, but this should get a legal
  check before we ship an `agy` adapter. **(secondary source)** [S36]

## 6. Others (brief)

- **OpenCode** (`anomalyco/opencode`, v2.4.5): native `opencode acp` (ACP v1). Sessions
  create/load/resume/fork/list/close/delete; client MCP servers (stdio + HTTP, not SSE, not
  MCP-over-ACP) accepted on `session/new|load|resume|fork`, but they are **added to the session's
  directory for the life of the process** (shared with other sessions in that directory). Name
  collision replaces the configured server. Permission requests offer once/always/reject with
  diffs. Usage reported via ACP updates/`_meta`. Auth: `opencode auth login` first. Config:
  `~/.config/opencode/opencode.json`, project `opencode.json` / `.opencode/`, system dir, MDM;
  env-var overrides (`OPENCODE_CONFIG`, `OPENCODE_CONFIG_CONTENT`) are believed to exist but are
  **(unverified)**. [S20][S37]
- **Goose** (`aaif-goose/goose`, v1.62.0, now under the Agentic AI Foundation): native
  `goose acp`; loads client MCP servers from `session/new`; custom `_extensions/add` method to add
  MCP extensions to a running session. Telemetry details not researched. [S38][S39]
- **Aider** (v0.86.0, last release 2025-08-09): no ACP, no structured protocol found; treat as a
  generic PTY agent. MCP support not confirmed **(unverified)**. [S40]

## 7. Implications for our design

### 7.1 Adapter path per harness (Phase 4)

| Harness | Primary adapter | Fallback | Notes |
|---|---|---|---|
| Claude Code | ACP client -> `claude-agent-acp` (pinned version) | "Claude stream-json" adapter (`claude -p --input-format stream-json --output-format stream-json --permission-prompt-tool ...`), then generic PTY | The adapter is a Node dependency or a standalone binary; detect + pin, do not bundle by default. |
| Codex CLI | ACP client -> `codex-acp` (pinned) | `codex app-server` adapter (generated JSON schema, contract tests), then generic PTY | app-server gives richer approvals (`requestApproval`) and `thread/tokenUsage/updated` if ACP is lossy. |
| Gemini CLI | ACP client -> `gemini --acp` (native; `--experimental-acp` on old versions) | generic PTY | Same ACP adapter as others; per-harness launch spec only. |
| Antigravity CLI | ACP client -> `agy acp` | generic PTY | Add as a separate harness entry; legal check first. |
| OpenCode, Goose | ACP client (native) | generic PTY | Cheap wins once the ACP client exists. |
| Aider, others | generic PTY | none | Heuristic status only. |

Result: **one ACP client adapter covers every major harness** (two via third-party adapters). The
`Agent` trait should be shaped around ACP concepts (session, prompt turn, `session/update`
stream, tool calls with kinds, permission request/response, optional `usage_update`), with
capability flags for things ACP agents may or may not provide: `load_session`, `resume`,
`mcp_http`, `mcp_over_acp`, `usage`, `cost`, `context_window`, `permissions`.
Per-harness differences live in a small "launch spec" (binary, args, env, version range,
how to inject MCP, how to detect auth) inside each adapter module.

### 7.2 MCP injection per harness (Phase 6)

Preferred everywhere: **ACP `session/new.mcpServers`** with a stdio entry pointing at a tiny
`forge-bus` shim binary (absolute path) that connects to the daemon socket, plus a per-agent token
in `env`. Stdio is the only transport every ACP agent MUST support; HTTP depends on
`mcpCapabilities.http` (and on `--process-per-session` for `agy`). MCP-over-ACP (`type: "acp"`)
would avoid the shim entirely but is v2-preview only and not universal; keep as a later
optimization.

| Harness | ACP path | Non-ACP path (fallback adapters) | Never |
|---|---|---|---|
| Claude Code | `session/new.mcpServers` via claude-agent-acp | `--mcp-config '<inline json>'` (no file) | `claude mcp add`, editing `~/.claude.json` / `.mcp.json` |
| Codex | `session/new.mcpServers` via codex-acp | `-c mcp_servers.forge-bus.*=...` (verify), with `required=true`; last resort private `CODEX_HOME` | editing `~/.codex/config.toml`, `.codex/config.toml` |
| Gemini CLI | `session/new.mcpServers` (verify) | `GEMINI_CLI_SYSTEM_SETTINGS_PATH=<generated file>` | `gemini mcp add`, editing `~/.gemini/settings.json` |
| Antigravity | `session/new.mcpServers` (stdio; HTTP needs `--process-per-session`) | none documented | editing `mcp_config.json` |
| OpenCode | `session/new.mcpServers` (note: leaks to other sessions in same dir; one worktree per agent avoids it) | env override (verify) | editing `opencode.json` |
| Goose | `session/new.mcpServers` | n/a | |

Fail closed: after session start, verify the bus is connected (Claude: `system/init.mcp_servers`;
Codex: `required = true`; ACP agents: bus sees the shim's `initialize` with the agent token within
a timeout). If not, mark the agent `error` or "bus unavailable", never silently continue when the
policy requires the bus.

### 7.3 Approval routing (Phase 7)

- Single path: every harness permission prompt becomes an ACP-shaped `PermissionRequest`
  (tool call kind, title, raw input, options) inside `forge-agents`; the policy engine decides
  `allow | deny | ask(inbox)`; the answer maps back to the chosen `optionId`.
- ACP harnesses: answer `session/request_permission`. Map our "approve always" to the agent's
  `allow_always` option only when the policy wants the harness to remember it; otherwise answer
  `allow_once` and remember it in **our** policy store, so the decision is ours and recorded.
- Non-ACP fallbacks: Claude `--permission-prompt-tool` served by `forge-bus` (or a
  `PermissionRequest` hook of type `http`/`command` injected with `--settings`); Codex app-server
  `item/*/requestApproval`.
- Harness approvals are advisory; OS-level enforcement (Landlock/Seatbelt/proxy) stays the real
  boundary, because every harness has a bypass mode (`bypassPermissions`, `--yolo`,
  `approval-mode=yolo`, `--dangerously-skip-permissions`) and some hooks fail open (Gemini: invalid
  JSON = allow; Claude: `PreToolUse` timeout does not block by default).
- Launch harnesses in a mode where risky actions still produce a prompt we can see (Claude
  `manual`/`default`, Codex `-a on-request`, Gemini `--approval-mode default`), never in their
  bypass modes, unless the user explicitly asks and the OS sandbox is active.

### 7.4 Telemetry (side feature, never required)

- Model everything as optional: `usage_update` (ACP, stable since 2026-06-05) when present; Claude
  stream-json `result.usage` / `total_cost_usd`; Codex `turn.completed.usage` /
  `thread/tokenUsage/updated`; Gemini `result` stats. USD cost is available only from Claude
  (estimate) and from ACP agents that choose to send it.
- OTel export from the harnesses is opt-in per harness via env/user config; our own OTel exporter
  (Phase 10) should consume our recorder data, not depend on harness OTel.

### 7.5 CI fake-agent tests

- No harness can run headless without credentials, so CI must never call the real binaries.
  Write a **fake ACP agent** binary (using `agent-client-protocol`'s Agent role, or
  `agent-client-protocol-test`) that scripts: tool calls of each kind, permission requests,
  `usage_update`, MCP connection to the `mcpServers` it receives, cancel, load/resume.
- Add per-harness **contract tests** that run only when the binary and credentials are present
  (opt-in, local or a gated job): check help/flags (`--acp`, `--mcp-config`), `initialize`
  capabilities, and that injected MCP servers connect. For Codex, diff
  `codex app-server generate-json-schema` output against a pinned copy.

### 7.6 Gaps and risks

1. Two of three priority harnesses (Claude Code, Codex) depend on third-party ACP adapters
   (`agentclientprotocol` org). Pin versions, run contract tests, keep the vendor-protocol
   fallbacks designed (not necessarily built) so we are not stuck if an adapter lags.
2. Gemini CLI is being sunset for consumer users; `agy` is the successor and may be closed
   source with stricter ToS. Track both; prioritise ACP-generic code over Gemini-specific code.
3. Adapters are Node programs: runtime dependency on Node (or the standalone binaries) for Claude
   and Codex via ACP. Detection must report it.
4. Repo-controlled config runs code: Claude `-p` loads project hooks/MCP servers without trust;
   Codex/Gemini project config needs trust. Our policy must consider repo-supplied hooks as
   untrusted code (sandboxed like the agent).
5. Several facts here are **(unverified)** (listed inline): Codex MCP via `-c`, Gemini ACP
   `mcpServers` honoring, Claude `--permission-prompt-tool` schema, context-window reporting,
   OpenCode env overrides. Each needs a contract test before the adapter depends on it.
6. Nested sandboxes: Codex, Gemini, `agy` and Claude have their own sandboxes; running them inside
   our Landlock/Seatbelt sandbox may conflict (e.g. Seatbelt inside Seatbelt). Spike D should
   include one harness sandbox nested in ours.
7. OpenCode's client MCP servers are shared per directory for the process lifetime: per-agent
   bus tokens could leak across sessions in the same worktree. One agent per worktree, one
   process per agent avoids it.

## 8. Sources (accessed 2026-12-07)

- [S1] ACP agents list: https://agentclientprotocol.com/overview/agents
- [S2] ACP session setup (`session/new`, load, resume): https://agentclientprotocol.com/protocol/session-setup
- [S3] ACP tool calls and `session/request_permission`: https://agentclientprotocol.com/protocol/tool-calls
- [S4] ACP session usage stabilized (2026-06-05): https://agentclientprotocol.com/announcements/session-usage-stabilized ; RFD: https://agentclientprotocol.com/rfds/session-usage
- [S5] claude-agent-acp README: https://github.com/agentclientprotocol/claude-agent-acp (release v0.115.0, 2026-12-04, GitHub API)
- [S6] codex-acp README: https://github.com/agentclientprotocol/codex-acp (release v2.13.0, 2026-12-02, GitHub API)
- [S7] Rust SDK: https://github.com/agentclientprotocol/rust-sdk
- [S8] crates.io `agent-client-protocol` 5.6.1: https://crates.io/crates/agent-client-protocol
- [S9] Claude Code hooks reference: https://code.claude.com/docs/en/hooks
- [S10] Claude Code headless / programmatic use: https://code.claude.com/docs/en/headless
- [S11] Claude Code monitoring (OTel): https://code.claude.com/docs/en/monitoring-usage
- [local] `claude --help`, `claude mcp --help`, `claude mcp add --help`, Claude Code 2.1.337
- [S12] Zed blog, Codex in Zed via ACP: https://zed.dev/blog/codex-is-live-in-zed
- [S13] Codex app-server: https://learn.chatgpt.com/docs/app-server (formerly developers.openai.com/codex/app-server)
- [S14] Codex app-server schema generation: https://developers.openai.com/codex/app-server
- [S15] Codex MCP: https://learn.chatgpt.com/docs/extend/mcp?surface=cli
- [S16] Codex advanced config: https://learn.chatgpt.com/docs/config-file/config-advanced
- [S17] Codex CLI reference: https://learn.chatgpt.com/docs/developer-commands?surface=cli
- [S18] Codex non-interactive mode: https://learn.chatgpt.com/docs/non-interactive-mode
- [S19] Codex hooks: https://learn.chatgpt.com/docs/hooks
- [S20] OpenCode ACP: https://opencode.ai/docs/acp/
- [S21] Google Developers Blog, Gemini CLI to Antigravity CLI (2026-05-19): https://developers.googleblog.com/an-important-update-transitioning-gemini-cli-to-antigravity-cli/
- [S22] 9to5Google (2026-06-17): https://9to5google.com/2026-06-17/gemini-cli-code-assist-shutting-down/
- [S23] Gemini CLI releases (v0.72.1, 2026-12-07): https://github.com/google-gemini/gemini-cli/releases
- [S24] Gemini CLI ACP mode: https://geminicli.com/docs/cli/acp-mode/
- [S25] Gemini CLI reference: https://geminicli.com/docs/cli/cli-reference/
- [S26] Gemini CLI MCP servers: https://geminicli.com/docs/tools/mcp-server/
- [S27] Gemini CLI configuration reference: https://github.com/google-gemini/gemini-cli/blob/main/docs/reference/configuration.md
- [S28] Gemini CLI policy engine: https://github.com/google-gemini/gemini-cli/blob/main/docs/reference/policy-engine.md
- [S29] Gemini CLI hooks: https://github.com/google-gemini/gemini-cli/blob/main/docs/hooks/index.md
- [S30] Gemini CLI headless: https://geminicli.com/docs/cli/headless/
- [S31] Antigravity CLI ACP: https://antigravity.google/docs/cli/acp
- [S32] Antigravity "Other editors (ACP)": https://antigravity.google/docs/ide/extensions/acp/
- [S33] Antigravity MCP: https://antigravity.google/docs/mcp
- [S34] Antigravity hooks: https://antigravity.google/docs/hooks
- [S35] Antigravity CLI headless: https://antigravity.google/docs/cli/headless
- [S36] Google AI developer forum thread on `agy` wrappers (secondary): https://discuss.ai.google.dev/t/is-using-the-official-agy-cli-through-a-local-mcp-server-with-third-party-ai-agents-permitted/184829
- [S37] OpenCode config: https://opencode.ai/docs/config/
- [S38] Goose ACP docs (secondary mirror): https://mintlify.com/block/goose/advanced/acp-protocol
- [S39] Goose releases (v1.62.0): https://github.com/aaif-goose/goose/releases
- [S40] Aider releases (v0.86.0): https://github.com/Aider-AI/aider/releases
