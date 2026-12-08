// Decodes the golden fixtures in crates/forge-protocol/tests/fixtures (also checked by the
// Rust test suite) and compares them with typed literals. The literals are type-checked
// against the generated types by `pnpm typecheck`, so a shape change on either side fails.
import { readFileSync, readdirSync } from 'node:fs';
import { fileURLToPath } from 'node:url';
import { describe, expect, it } from 'vitest';

import {
  type AgentInfo,
  type AgentUpdate,
  type AgentUpdateRecord,
  type Capabilities,
  ErrorCode,
  EVENT_METHOD,
  FrameDecoder,
  FrameError,
  FrameKind,
  MAX_FRAME_LEN,
  METHODS,
  encodeFrame,
  type Event,
  type FileDiff,
  type Frame,
  type HarnessUnavailableData,
  type InboxItem,
  type InboxOption,
  type MethodName,
  type MethodParams,
  type MethodResult,
  type Project,
  type RunInfo,
  type StepInfo,
  type RpcFailure,
  type RpcNotification,
  type SessionInfo,
  type WorktreeEntry,
  type WorktreeInfo,
} from '../src/index';

const FIXTURES = fileURLToPath(
  new URL('../../../crates/forge-protocol/tests/fixtures/', import.meta.url),
);

function load(name: string): unknown {
  return JSON.parse(readFileSync(`${FIXTURES}${name}.json`, 'utf8')) as unknown;
}

type Req<M extends MethodName> = {
  jsonrpc: '2.0';
  id: number | string;
  method: M;
  params: MethodParams<M>;
};
type Res<M extends MethodName> = { jsonrpc: '2.0'; id: number | string; result: MethodResult<M> };
type Pair<M extends MethodName> = { request: Req<M>; result: Res<M> };
type EventNote = Omit<RpcNotification, 'params'> & { method: typeof EVENT_METHOD; params: Event };

const SID = '01938a6e-7c4a-7d2b-9f10-3b5e8c2d4a11';
const SIZE = { cols: 120, rows: 32 };
const INFO: SessionInfo = {
  id: SID,
  title: 'zsh',
  cwd: '/home/user/project',
  size: SIZE,
  state: { kind: 'running' },
  pid: 4242,
  createdAtMs: 1765190400123.5,
};

const AID = '01938b00-1a2b-7c3d-8e4f-5a6b7c8d9e01';
const AID2 = '01938b00-3c4d-7e5f-a061-7c8d9e0f1a23';
const AID3 = '01938b00-4d5e-7f60-b172-8d9e0f1a2b34';
const IID = '01938b01-2b3c-7d4e-9f50-6b7c8d9e0f12';
const WT = '/home/user/.local/share/forge/worktrees/3f2a9c1e/01938b00';
const CAPS: Capabilities = {
  acp: true,
  permissions: true,
  structuredUpdates: true,
  liveTerminal: false,
  cancel: true,
  loadSession: false,
  resume: false,
  mcpHttp: false,
  mcpOverAcp: false,
  usage: true,
  cost: false,
  contextWindow: true,
};
const PTY_CAPS: Capabilities = {
  acp: false,
  permissions: false,
  structuredUpdates: false,
  liveTerminal: true,
  cancel: true,
  loadSession: false,
  resume: false,
  mcpHttp: false,
  mcpOverAcp: false,
  usage: false,
  cost: false,
  contextWindow: false,
};
const STARTING: AgentInfo = {
  id: AID,
  name: 'Demo agent',
  harnessId: 'demo',
  status: 'starting',
  cwd: WT,
  worktree: { path: WT, branch: 'forge/demo-01938b00', repo: '/home/user/project' },
  capabilities: CAPS,
  createdAt: 1765190500123.5,
};
const WORKING: AgentInfo = { ...STARTING, status: 'working', activity: 'Editing DEMO.md' };
const DIFF_NEW: FileDiff = {
  path: `${WT}/DEMO.md`,
  newText: '# Demo\n\nWritten by the Demo agent.\n',
};
const DIFF_EDIT: FileDiff = {
  path: `${WT}/README.md`,
  oldText: '# Project\n',
  newText: '# Project\n\nSee DEMO.md.\n',
};
const EDIT_CALL: AgentUpdate = {
  kind: 'toolCall',
  toolCallId: 'call-2',
  title: 'Write DEMO.md',
  toolKind: 'edit',
  status: 'pending',
  locations: [{ path: `${WT}/DEMO.md` }],
  content: [{ kind: 'diff', ...DIFF_NEW }],
};
const T0 = 1765190501000.25;
const UPDATES: AgentUpdate[] = [
  { kind: 'userMessage', text: 'Write DEMO.md' },
  {
    kind: 'plan',
    entries: [
      { content: 'Read the README', priority: 'high', status: 'completed' },
      { content: 'Write DEMO.md', priority: 'medium', status: 'inProgress' },
      { content: 'Run the tests', priority: 'low', status: 'pending' },
    ],
  },
  { kind: 'thoughtChunk', text: 'The README describes the layout.' },
  { kind: 'agentMessageChunk', text: 'I will add a short **DEMO.md**.' },
  {
    kind: 'toolCall',
    toolCallId: 'call-1',
    title: 'Read README.md',
    toolKind: 'read',
    status: 'completed',
    locations: [{ path: `${WT}/README.md`, line: 1 }],
    content: [{ kind: 'text', text: '# Project' }],
  },
  EDIT_CALL,
  { kind: 'toolCallUpdate', toolCallId: 'call-2', status: 'completed' },
  {
    kind: 'toolCallUpdate',
    toolCallId: 'call-3',
    title: 'Link DEMO.md from README.md',
    toolKind: 'edit',
    status: 'inProgress',
    locations: [{ path: `${WT}/README.md` }],
    content: [{ kind: 'diff', ...DIFF_EDIT }],
  },
  { kind: 'filesChanged', paths: [`${WT}/DEMO.md`, `${WT}/README.md`] },
  {
    kind: 'toolCall',
    toolCallId: 'call-4',
    title: 'Run make test',
    toolKind: 'execute',
    status: 'pending',
    locations: [],
    content: [],
    command: 'make test',
  },
  { kind: 'toolCallUpdate', toolCallId: 'call-4', status: 'inProgress', command: 'make test' },
  { kind: 'usage', used: 5120, size: 200000, cost: { amount: 0, currency: 'USD' } },
  { kind: 'stderr', text: 'warning: telemetry disabled\n[truncated: 1048576 more bytes]' },
];
const RECORDS: AgentUpdateRecord[] = UPDATES.map((update, i) => ({
  seq: 3 + i,
  at: T0 + 100 * i,
  update,
  // The last one was cut to the size limit by the daemon.
  ...(i === UPDATES.length - 1 ? { truncated: true } : {}),
}));
const ALLOW: InboxOption = { optionId: 'allow', name: 'Allow', kind: 'allowOnce' };
const REJECT: InboxOption = { optionId: 'reject', name: 'Reject', kind: 'rejectOnce' };
const OPTIONS: InboxOption[] = [
  ALLOW,
  { optionId: 'always', name: 'Always allow', kind: 'allowAlways' },
  REJECT,
  { optionId: 'never', name: 'Never', kind: 'rejectAlways' },
];
const ITEM: InboxItem = {
  id: IID,
  agentId: AID,
  kind: 'permission',
  blockedSince: 1765190502000.5,
  title: 'Run make test',
  toolCallId: 'call-4',
  toolKind: 'execute',
  command: 'make test',
  paths: [WT],
  options: OPTIONS,
};

const REPO = '/home/user/project';
const WS = '/home/user/.local/share/forge/worktrees/3f2a9c1e/fix-login-01938c10';
const PROJECT: Project = {
  path: REPO,
  name: 'project',
  addedAt: 1765190600000,
  defaultBase: 'origin/main',
};
const MAIN_WT: WorktreeEntry = {
  project: REPO,
  path: REPO,
  branch: 'main',
  head: '4b825dc',
  isMain: true,
  managed: false,
  state: 'ready',
};
const READY_WT: WorktreeEntry = {
  project: REPO,
  path: WS,
  branch: 'forge/fix-login-01938c10',
  head: '9f3e2a1',
  isMain: false,
  managed: true,
  baseRef: 'origin/main',
  state: 'ready',
};
const CREATING_WT: WorktreeEntry = {
  project: REPO,
  path: WS,
  branch: 'forge/fix-login-01938c10',
  isMain: false,
  managed: true,
  baseRef: 'origin/main',
  state: 'creating',
  opId: '01938c10-0a1b-7c2d-8e3f-4a5b6c7d8e9f',
};
const FAILED_WT: WorktreeEntry = {
  project: REPO,
  path: WS,
  branch: 'forge/fix-login-01938c10',
  isMain: false,
  managed: true,
  baseRef: 'origin/main',
  state: 'failed',
  error: "git worktree add failed: fatal: a branch named 'forge/fix-login-01938c10' already exists",
};

const RID = '01938d00-1a2b-7c3d-8e4f-5a6b7c8d9e01';
const RID2 = '01938d10-2b3c-7d4e-9f50-6b7c8d9e0f12';
const AID4 = '01938d10-5e6f-7071-8283-9e0f1a2b3c45';
const FWT = '/home/user/.local/share/forge/worktrees/3f2a9c1e/fork-demo-01938d10';
const BASE = '4b825dc642cb6eb9a060e54bf8d69288fbee4904';
const RT = 1765190500200.5;
const WTI: WorktreeInfo = { path: WT, branch: 'forge/demo-01938b00', repo: REPO };
const FWTI: WorktreeInfo = { path: FWT, branch: 'forge/fork-demo-01938d10', repo: REPO };
const RUN: RunInfo = {
  id: RID,
  agentId: AID,
  agentName: 'Demo agent',
  harnessId: 'demo',
  harnessKind: 'demo',
  dir: WT,
  worktree: WTI,
  baseCommit: BASE,
  startedAt: RT,
  status: 'active',
  stepCount: 9,
  headSeq: 9,
};
const FORK_RUN: RunInfo = {
  id: RID2,
  agentId: AID4,
  agentName: 'Demo fork',
  harnessId: 'demo-alt',
  harnessKind: 'demo',
  dir: FWT,
  worktree: FWTI,
  baseCommit: BASE,
  startedAt: RT + 60000,
  endedAt: RT + 90000,
  status: 'ended',
  stepCount: 1,
  headSeq: 1,
  forkedFrom: { runId: RID, seq: 4 },
};
const STEP_TOOL: StepInfo = {
  seq: 4,
  at: RT + 4000,
  endAt: RT + 4350.25,
  kind: 'toolCall',
  turn: 1,
  title: 'Write DEMO.md',
  detail: {
    type: 'toolCall',
    toolCallId: 'call-2',
    toolKind: 'edit',
    status: 'completed',
    reasoning: 'The README describes the layout.',
  },
  snapshot: {
    state: 'taken',
    commit: '3c9d5e7f9a1b3c5d7e9f1a3b5c7d9e1f3a5b7c9d',
    tree: '4d0e6f8a0b2c4d6e8f0a2b4c6d8e0f2a4b6c8d0e',
    files: 1,
    insertions: 3,
    deletions: 0,
  },
  paths: ['DEMO.md'],
  attribution: 'exact',
  promptSeq: 2,
};
const STEP_FILE: StepInfo = {
  seq: 7,
  at: RT + 7000,
  kind: 'fileChange',
  turn: 1,
  title: 'Edited 2 files',
  detail: { type: 'fileChange', excerpt: 'Updated README.md\nUpdated docs/usage.md' },
  snapshot: { state: 'pending', files: 0, insertions: 0, deletions: 0 },
  paths: ['README.md', 'docs/usage.md'],
  promptSeq: 2,
};
const STEPS: StepInfo[] = [
  {
    seq: 1,
    at: RT,
    kind: 'baseline',
    turn: 0,
    title: 'Baseline',
    detail: { type: 'baseline' },
    snapshot: {
      state: 'taken',
      commit: '1f7a3c5e9b2d4f6a8c0e1b3d5f7a9c1e3b5d7f9a',
      tree: '2a8b4c6d8e0f1a3b5c7d9e1f3a5b7c9d1e3f5a7b',
      files: 12,
      insertions: 340,
      deletions: 0,
      skippedPaths: ['assets/demo.mp4'],
      reason: 'file over 8 MiB',
    },
    paths: [],
    attribution: 'exact',
  },
  {
    seq: 2,
    at: RT + 2000,
    kind: 'message',
    turn: 1,
    title: 'Write DEMO.md',
    detail: { type: 'message', role: 'user', text: 'Write DEMO.md' },
    paths: [],
  },
  {
    seq: 3,
    at: RT + 3000,
    kind: 'plan',
    turn: 1,
    title: 'Plan: 2 entries',
    detail: {
      type: 'plan',
      entries: [
        { content: 'Write DEMO.md', priority: 'high', status: 'inProgress' },
        { content: 'Run the tests', priority: 'medium', status: 'pending' },
      ],
    },
    paths: [],
    promptSeq: 2,
  },
  STEP_TOOL,
  {
    seq: 5,
    at: RT + 5000,
    kind: 'permission',
    turn: 1,
    title: 'Run make test',
    detail: {
      type: 'permission',
      inboxItemId: IID,
      request: 'Run make test',
      outcome: { kind: 'decision', decision: 'allowOnce' },
      by: 'user',
    },
    paths: [],
    promptSeq: 2,
  },
  {
    seq: 6,
    at: RT + 5100,
    endAt: RT + 6900,
    kind: 'command',
    turn: 1,
    title: 'make test',
    detail: { type: 'command', command: 'make test', cwd: WT, exitCode: 2, source: 'acp' },
    snapshot: { state: 'unchanged', files: 0, insertions: 0, deletions: 0 },
    paths: [],
    attribution: 'exact',
    promptSeq: 2,
  },
  STEP_FILE,
  {
    seq: 8,
    at: RT + 8000,
    kind: 'policyDecision',
    turn: 1,
    title: 'Denied network access to example.com',
    detail: { type: 'policyDecision', rule: 'network.allow', outcome: 'deny' },
    paths: [],
    promptSeq: 2,
    truncated: true,
  },
];
const SAFETY = '5e1f7a9b1c3d5e7f9a1b3c5d7e9f1a3b5c7d9e1f';
const TOKEN = '9d3c1e5a7b9c1d3e5f7a9b1c3d5e7f9a1b3c5d7e';

function pair<M extends MethodName>(
  id: number | string,
  method: M,
  params: MethodParams<M>,
  result: MethodResult<M>,
): Pair<M> {
  return {
    request: { jsonrpc: '2.0', id, method, params },
    result: { jsonrpc: '2.0', id, result },
  };
}

const methods: { [M in MethodName]: Pair<M> } = {
  'system.hello': pair(
    1,
    'system.hello',
    {
      protocolVersion: 1,
      client: { name: 'forge-desktop', version: '0.0.0' },
      token: '5f0c3e9a7b2d4c6e8a1f3b5d7c9e0a2b4d6f8a0c2e4b6d8f0a1c3e5b7d9f1a3c',
    },
    {
      protocolVersion: 1,
      daemonVersion: '0.0.0',
      capabilities: ['session.binaryFrames', 'ui.state'],
    },
  ),
  'system.ping': pair(2, 'system.ping', {}, null),
  'session.create': pair(
    3,
    'session.create',
    {
      cwd: '/home/user/project',
      command: ['/bin/zsh', '-l'],
      env: { FORGE_DEMO: '1' },
      size: SIZE,
    },
    INFO,
  ),
  'session.list': pair(4, 'session.list', {}, [
    INFO,
    {
      id: '01938a6e-9e01-7aa0-8c55-0f2e6b7d9c22',
      title: 'cargo',
      size: { cols: 80, rows: 24 },
      state: { kind: 'exited', code: 0 },
      createdAtMs: 1765190300000,
      workspace: '/home/user/project',
    },
    {
      id: '01938a6f-0000-7000-8000-000000000003',
      title: 'sleep',
      size: { cols: 80, rows: 24 },
      state: { kind: 'exited', signal: 'SIGHUP' },
      createdAtMs: 1765190200000,
    },
    {
      id: '01938a6f-0000-7000-8000-000000000004',
      title: 'lost',
      size: { cols: 80, rows: 24 },
      state: { kind: 'ended' },
      createdAtMs: 1765190100000,
    },
  ]),
  'session.attach': pair(5, 'session.attach', { id: SID }, { channel: 1, size: SIZE }),
  'session.detach': pair(6, 'session.detach', { channel: 1 }, null),
  'session.resize': pair(7, 'session.resize', { id: SID, size: { cols: 100, rows: 40 } }, null),
  'session.write': pair(8, 'session.write', { id: SID, data: 'echo hi\n' }, null),
  'session.close': pair(9, 'session.close', { id: SID, force: false }, null),
  subscribe: pair(10, 'subscribe', { topics: ['sessions'] }, { topics: ['sessions'] }),
  unsubscribe: pair(11, 'unsubscribe', { topics: ['sessions'] }, { topics: [] }),
  'ui.state.get': pair(
    12,
    'ui.state.get',
    { key: 'layout' },
    { version: 1, tabs: [{ sessionId: SID }] },
  ),
  'ui.state.set': pair(
    'set-1',
    'ui.state.set',
    { key: 'layout', value: { version: 1, tabs: [] } },
    null,
  ),
  'agent.harnesses': pair(13, 'agent.harnesses', { refresh: true }, [
    { id: 'demo', name: 'Demo agent', kind: 'demo', available: true, version: '0.0.0' },
    {
      id: 'claude-acp',
      name: 'Claude Code (ACP)',
      kind: 'acp',
      available: true,
      viaNpx: true,
      installHint: 'npm install -g @agentclientprotocol/claude-agent-acp',
      alternative: 'claude-cli',
    },
    {
      id: 'aider',
      name: 'Aider',
      kind: 'pty',
      available: false,
      missingReason: 'aider not found on PATH',
      installHint: 'pipx install aider-chat',
    },
  ]),
  'agent.create': pair(
    14,
    'agent.create',
    {
      harnessId: 'demo',
      name: 'Demo agent',
      location: { kind: 'worktree', repo: '/home/user/project', branch: 'forge/demo-01938b00' },
      prompt: 'Write DEMO.md',
      allowNpx: false,
    },
    STARTING,
  ),
  'agent.list': pair(15, 'agent.list', {}, [
    { ...WORKING, runId: RID },
    {
      id: AID2,
      name: 'claude',
      harnessId: 'claude-cli',
      status: 'idle',
      cwd: '/home/user/project',
      sessionId: SID,
      capabilities: PTY_CAPS,
      createdAt: 1765190400000,
      workspace: '/home/user/project',
    },
    {
      id: AID3,
      name: 'Gemini',
      harnessId: 'gemini',
      status: 'error',
      cwd: '/home/user/other',
      capabilities: CAPS,
      createdAt: 1765190300000,
      lastError: 'initialize failed: process exited with code 1',
    },
  ]),
  'agent.get': pair(
    16,
    'agent.get',
    { id: AID, sinceSeq: 2, limit: 13 },
    { info: WORKING, updates: RECORDS, more: true, nextSeq: 15 },
  ),
  'agent.prompt': pair(17, 'agent.prompt', { id: AID, text: 'Now run the tests' }, null),
  'agent.cancel': pair(18, 'agent.cancel', { id: AID }, null),
  'agent.stop': pair(19, 'agent.stop', { id: AID, force: true }, null),
  'agent.remove': pair(20, 'agent.remove', { id: AID, removeWorktree: true }, null),
  'inbox.list': pair(21, 'inbox.list', {}, [
    ITEM,
    {
      id: '01938b01-5e6f-7071-8283-9e0f1a2b3c45',
      agentId: AID,
      kind: 'permission',
      blockedSince: 1765190503000,
      title: 'Write DEMO.md',
      toolCallId: 'call-2',
      toolKind: 'edit',
      paths: [`${WT}/DEMO.md`],
      diff: DIFF_NEW,
      options: [ALLOW, REJECT],
    },
    {
      id: '01938b01-6f70-7182-9394-0f1a2b3c4d56',
      agentId: AID2,
      kind: 'attention',
      blockedSince: 1765190504000,
      title: 'Do you want to make this edit?',
      options: [],
      excerpt: 'Edit src/main.rs?\n[truncated: 300000 more bytes]',
      truncated: true,
    },
  ]),
  'inbox.respond': pair(22, 'inbox.respond', { itemId: IID, decision: 'allowAlways' }, null),
  'workspace.detect': pair(
    40,
    'workspace.detect',
    { path: `${REPO}/src` },
    {
      path: `${REPO}/src`,
      isRepo: true,
      root: REPO,
      mainWorktree: REPO,
      branch: 'main',
      project: REPO,
    },
  ),
  'workspace.projects.list': pair(41, 'workspace.projects.list', {}, [
    PROJECT,
    { path: '/home/user/other', name: 'other', addedAt: 1765190700000 },
  ]),
  'workspace.projects.add': pair(42, 'workspace.projects.add', { path: `${REPO}/src` }, PROJECT),
  'workspace.projects.remove': pair(
    43,
    'workspace.projects.remove',
    { path: '/home/user/other' },
    null,
  ),
  'workspace.worktrees.list': pair(
    44,
    'workspace.worktrees.list',
    { project: REPO, status: true },
    [
      { ...MAIN_WT, changedFiles: 0 },
      { ...READY_WT, changedFiles: 3 },
      {
        project: REPO,
        path: '/home/user/project-hotfix',
        head: 'c0ffee1',
        isMain: false,
        managed: false,
        state: 'ready',
        locked: true,
        prunable: true,
      },
    ],
  ),
  'workspace.worktrees.create': pair(
    45,
    'workspace.worktrees.create',
    { project: REPO, name: 'Fix login', base: 'origin/main' },
    CREATING_WT,
  ),
  'workspace.worktrees.remove': pair(
    46,
    'workspace.worktrees.remove',
    { path: WS, force: true, deleteBranch: true },
    null,
  ),
  'workspace.diff': pair(
    47,
    'workspace.diff',
    {
      worktree: WS,
      base: 'origin/main',
      paths: ['src/login.rs', 'assets/logo.png', 'NOTES.md', 'docs/old name.md'],
    },
    {
      worktree: WS,
      base: 'origin/main',
      mergeBase: '4b825dc642cb6eb9a060e54bf8d69288fbee4904',
      files: [
        {
          path: 'src/login.rs',
          status: 'modified',
          binary: false,
          additions: 2,
          deletions: 1,
          hunks: [
            {
              oldStart: 10,
              oldLines: 4,
              newStart: 10,
              newLines: 5,
              header: '@@ -10,4 +10,5 @@ fn login(user: &str) {',
              lines: [
                { kind: 'context', text: '    let ok = check(user);', oldNo: 10, newNo: 10 },
                { kind: 'del', text: '    if ok {', oldNo: 11 },
                { kind: 'add', text: '    if ok && !locked(user) {', newNo: 11 },
                { kind: 'add', text: '        audit(user);', newNo: 12 },
                { kind: 'context', text: '        session(user)', oldNo: 12, newNo: 13 },
                { kind: 'context', text: '    }', oldNo: 13, newNo: 14 },
              ],
            },
          ],
        },
        { path: 'assets/logo.png', status: 'added', binary: true, additions: 0, deletions: 0 },
        {
          path: 'NOTES.md',
          status: 'untracked',
          binary: false,
          additions: 1,
          deletions: 0,
          hunks: [
            {
              oldStart: 0,
              oldLines: 0,
              newStart: 1,
              newLines: 1,
              header: '@@ -0,0 +1 @@',
              lines: [
                { kind: 'add', text: 'todo: rate limit', newNo: 1 },
                { kind: 'noNewline', text: '\\ No newline at end of file' },
              ],
            },
          ],
        },
        {
          path: 'docs/new name.md',
          oldPath: 'docs/old name.md',
          status: 'renamed',
          binary: false,
          additions: 120,
          deletions: 3,
          truncated: true,
        },
      ],
      truncated: true,
    },
  ),
  'recorder.runs': pair(60, 'recorder.runs', {}, [FORK_RUN, RUN]),
  'recorder.steps': pair(
    61,
    'recorder.steps',
    {
      runId: RID,
      since: 0,
      limit: 8,
      kinds: [
        'baseline',
        'message',
        'plan',
        'toolCall',
        'command',
        'fileChange',
        'permission',
        'policyDecision',
      ],
    },
    { steps: STEPS, more: true },
  ),
  'recorder.step': pair(62, 'recorder.step', { runId: RID, seq: 4 }, STEP_TOOL),
  'recorder.stepDiff': pair(
    63,
    'recorder.stepDiff',
    { runId: RID, seq: 4, against: 'previous' },
    {
      files: [
        {
          path: 'DEMO.md',
          status: 'added',
          binary: false,
          additions: 3,
          deletions: 0,
          hunks: [
            {
              oldStart: 0,
              oldLines: 0,
              newStart: 1,
              newLines: 3,
              header: '@@ -0,0 +1,3 @@',
              lines: [
                { kind: 'add', text: '# Demo', newNo: 1 },
                { kind: 'add', text: '', newNo: 2 },
                { kind: 'add', text: 'Written by the Demo agent.', newNo: 3 },
              ],
            },
          ],
        },
      ],
      truncated: true,
    },
  ),
  'recorder.rewindPreview': pair(
    64,
    'recorder.rewindPreview',
    { runId: RID, seq: 4 },
    {
      confirmToken: TOKEN,
      files: [
        { path: 'README.md', status: 'modified', binary: false, additions: 1, deletions: 4 },
        { path: 'assets/logo.png', status: 'deleted', binary: true, additions: 0, deletions: 0 },
        {
          path: 'docs/old name.md',
          oldPath: 'docs/usage.md',
          status: 'renamed',
          binary: false,
          additions: 0,
          deletions: 10,
        },
      ],
      blockedBy: AID,
    },
  ),
  'recorder.rewind': pair(
    65,
    'recorder.rewind',
    { runId: RID, seq: 4, confirmToken: TOKEN },
    { rewindSeq: 9, safetyCommit: SAFETY },
  ),
  'recorder.fork': pair(
    66,
    'recorder.fork',
    {
      runId: RID,
      seq: 4,
      harnessId: 'demo-alt',
      name: 'Demo fork',
      prompt: 'Try a different layout',
      allowNpx: false,
    },
    {
      agent: {
        id: AID4,
        name: 'Demo fork',
        harnessId: 'demo-alt',
        status: 'starting',
        cwd: FWT,
        worktree: FWTI,
        capabilities: CAPS,
        createdAt: RT + 60000,
        workspace: FWT,
        runId: RID2,
      },
      runId: RID2,
      worktree: FWTI,
      primerPath: `${FWT}/forge-fork-context.md`,
    },
  ),
  'recorder.blame': pair(
    67,
    'recorder.blame',
    { dir: FWT, path: 'forge-long/log.md' },
    {
      path: 'forge-long/log.md',
      origins: [
        {
          type: 'step',
          runId: RID,
          seq: 4,
          kind: 'toolCall',
          title: 'Write DEMO.md',
          agentId: AID,
          agentName: 'Demo agent',
          harnessId: 'demo',
          at: RT + 4000,
          prompt: 'Write DEMO.md',
          reasoning: 'The README describes the layout.',
        },
        {
          type: 'step',
          runId: RID2,
          seq: 1,
          kind: 'baseline',
          title: 'Baseline',
          agentId: AID4,
          agentName: 'Demo fork',
          harnessId: 'demo-alt',
          at: RT + 60000,
        },
        { type: 'base' },
        { type: 'unrecorded' },
      ],
      ranges: [
        { start: 1, end: 2, origin: 2 },
        { start: 3, end: 8, origin: 0 },
        { start: 9, end: 13, origin: 1 },
        { start: 14, end: 14, origin: 3 },
      ],
    },
  ),
  'recorder.export': pair(
    68,
    'recorder.export',
    { runId: RID, dest: '/home/user/exports' },
    { path: `/home/user/exports/${RID}.forge-run.jsonl`, bytes: 48213 },
  ),
  'recorder.gc': pair(
    69,
    'recorder.gc',
    { dryRun: true },
    { runsPruned: 3, bytesBefore: 2254857830, bytesAfter: 1610612736 },
  ),
};

function note(params: Event): EventNote {
  return { jsonrpc: '2.0', method: EVENT_METHOD, params };
}

const events: Record<string, EventNote> = {
  'event.sessionCreated': note({ kind: 'sessionCreated', info: INFO }),
  'event.sessionExited': note({ kind: 'sessionExited', id: SID, code: 130 }),
  'event.sessionClosed': note({ kind: 'sessionClosed', id: SID }),
  'event.sessionTitleChanged': note({ kind: 'sessionTitleChanged', id: SID, title: 'vim main.rs' }),
  'event.sessionCwdChanged': note({
    kind: 'sessionCwdChanged',
    id: SID,
    cwd: '/home/user/project/src',
  }),
  'event.sessionDetached': note({
    kind: 'sessionDetached',
    id: SID,
    channel: 2,
    reason: 'slowConsumer',
  }),
  'event.agentCreated': note({ kind: 'agentCreated', info: STARTING }),
  'event.agentStatusChanged': note({
    kind: 'agentStatusChanged',
    id: AID,
    status: 'error',
    lastError: 'exited with code 1\nboom',
  }),
  'event.agentUpdate': note({
    kind: 'agentUpdate',
    id: AID,
    seq: 8,
    at: T0 + 500,
    update: EDIT_CALL,
  }),
  'event.agentRemoved': note({ kind: 'agentRemoved', id: AID }),
  'event.resync': note({ kind: 'resync', topics: ['agents', 'inbox'] }),
  'event.inboxItemAdded': note({ kind: 'inboxItemAdded', item: ITEM }),
  'event.inboxItemResolved': note({
    kind: 'inboxItemResolved',
    itemId: IID,
    outcome: { kind: 'decision', decision: 'allowOnce' },
    by: 'user',
  }),
  'event.projectAdded': note({ kind: 'projectAdded', project: PROJECT }),
  'event.projectRemoved': note({ kind: 'projectRemoved', path: '/home/user/other' }),
  'event.worktreeAdded': note({ kind: 'worktreeAdded', worktree: CREATING_WT }),
  'event.worktreeUpdated': note({ kind: 'worktreeUpdated', worktree: FAILED_WT }),
  'event.worktreeRemoved': note({ kind: 'worktreeRemoved', project: REPO, path: WS }),
  'event.recorderRunChanged': note({ kind: 'recorderRunChanged', run: FORK_RUN }),
  'event.recorderStepAdded': note({
    kind: 'recorderStepAdded',
    runId: RID,
    step: {
      seq: 9,
      at: RT + 30000,
      kind: 'rewind',
      turn: 1,
      title: 'Rewind to step 4',
      detail: { type: 'rewind', toSeq: 4, safetyCommit: SAFETY },
      snapshot: {
        state: 'taken',
        commit: '6f2a8b0c2d4e6f8a0b2c4d6e8f0a2b4c6d8e0f2a',
        tree: '4d0e6f8a0b2c4d6e8f0a2b4c6d8e0f2a4b6c8d0e',
        files: 2,
        insertions: 0,
        deletions: 14,
      },
      paths: ['README.md', 'docs/usage.md'],
      attribution: 'exact',
    },
  }),
  'event.recorderStepUpdated': note({
    kind: 'recorderStepUpdated',
    runId: RID,
    step: {
      ...STEP_FILE,
      snapshot: {
        state: 'taken',
        commit: '7a3b9c1d3e5f7a9b1c3d5e7f9a1b3c5d7e9f1a3b',
        tree: '8b4c0d2e4f6a8b0c2d4e6f8a0b2c4d6e8f0a2b4c',
        files: 2,
        insertions: 9,
        deletions: 5,
      },
      attribution: 'merged',
      coveredSeqs: [7, 8],
    },
  }),
};

const errors: Record<string, RpcFailure> = {
  'error.parseError': {
    jsonrpc: '2.0',
    id: null,
    error: { code: ErrorCode.ParseError, message: 'expected value at line 1 column 1' },
  },
  'error.unauthorized': {
    jsonrpc: '2.0',
    id: 1,
    error: { code: ErrorCode.Unauthorized, message: 'invalid token' },
  },
  'error.incompatibleVersion': {
    jsonrpc: '2.0',
    id: 1,
    error: {
      code: ErrorCode.IncompatibleVersion,
      message: 'protocol version mismatch',
      data: { daemonProtocolVersion: 1, clientProtocolVersion: 2 },
    },
  },
  'error.sessionNotFound': {
    jsonrpc: '2.0',
    id: 5,
    error: {
      code: ErrorCode.SessionNotFound,
      message: 'no session 01938a6e-0000-7000-8000-000000000000',
    },
  },
  'error.agentNotFound': {
    jsonrpc: '2.0',
    id: 17,
    error: { code: ErrorCode.AgentNotFound, message: `no agent ${AID3}` },
  },
  'error.harnessUnavailable': {
    jsonrpc: '2.0',
    id: 14,
    error: {
      code: ErrorCode.HarnessUnavailable,
      message:
        'harness claude-acp: claude-agent-acp not found on PATH (install: npm install -g @agentclientprotocol/claude-agent-acp)',
      data: {
        harnessId: 'claude-acp',
        reason: 'claude-agent-acp not found on PATH',
        installHint: 'npm install -g @agentclientprotocol/claude-agent-acp',
        alternative: 'claude-cli',
      } satisfies HarnessUnavailableData,
    },
  },
  'error.projectNotFound': {
    jsonrpc: '2.0',
    id: 44,
    error: { code: ErrorCode.ProjectNotFound, message: 'no project /home/user/gone' },
  },
  'error.worktreeNotFound': {
    jsonrpc: '2.0',
    id: 47,
    error: { code: ErrorCode.WorktreeNotFound, message: 'no worktree /home/user/gone-wt' },
  },
  'error.worktreeBusy': {
    jsonrpc: '2.0',
    id: 46,
    error: {
      code: ErrorCode.WorktreeBusy,
      message: `worktree ${WS} has 1 live agent and 2 sessions; retry with force`,
    },
  },
  'error.notARepository': {
    jsonrpc: '2.0',
    id: 42,
    error: {
      code: ErrorCode.NotARepository,
      message: '/home/user/Downloads is not inside a git repository',
    },
  },
  'error.runNotFound': {
    jsonrpc: '2.0',
    id: 61,
    error: { code: ErrorCode.RunNotFound, message: 'no run 01938d00-0000-7000-8000-000000000000' },
  },
  'error.stepNotFound': {
    jsonrpc: '2.0',
    id: 62,
    error: { code: ErrorCode.StepNotFound, message: `run ${RID} has no step 42` },
  },
  'error.snapshotUnavailable': {
    jsonrpc: '2.0',
    id: 63,
    error: { code: ErrorCode.SnapshotUnavailable, message: 'step 3 has no snapshot' },
  },
  'error.rewindConflict': {
    jsonrpc: '2.0',
    id: 65,
    error: {
      code: ErrorCode.RewindConflict,
      message: 'the work tree changed since the preview; preview again',
    },
  },
  'error.recorderError': {
    jsonrpc: '2.0',
    id: 67,
    error: { code: ErrorCode.RecorderError, message: 'recorder disabled: git not found on PATH' },
  },
};

const extraRequests: Record<string, Req<'agent.create'> | Req<'session.create'>> = {
  'agent.create.custom.request': {
    jsonrpc: '2.0',
    id: 26,
    method: 'agent.create',
    params: {
      harnessId: 'custom',
      location: { kind: 'dir', path: '/home/user/project' },
      command: ['my-agent', '--acp'],
    },
  },
  'session.create.workspace.request': {
    jsonrpc: '2.0',
    id: 48,
    method: 'session.create',
    params: { size: SIZE, workspace: WS },
  },
};

const expected: Record<string, unknown> = { ...events, ...errors, ...extraRequests };
for (const m of METHODS) {
  expected[`${m}.request`] = methods[m].request;
  expected[`${m}.result`] = methods[m].result;
}

describe('golden fixtures', () => {
  it('cover every method in the allowlist', () => {
    expect(Object.keys(methods).sort()).toEqual([...METHODS].sort());
  });

  it('every fixture file has a typed expectation and vice versa', () => {
    const files = readdirSync(FIXTURES)
      .filter((f) => f.endsWith('.json'))
      .map((f) => f.slice(0, -'.json'.length))
      .filter((f) => f !== 'frames')
      .sort();
    expect(files).toEqual(Object.keys(expected).sort());
  });

  for (const [name, value] of Object.entries(expected)) {
    it(`decodes ${name}`, () => {
      expect(load(name)).toEqual(value);
    });
  }
});

type FrameVector = {
  name: string;
  kind: number;
  text?: string;
  channel?: number;
  dataHex?: string;
  hex: string;
};

function hex(s: string): Uint8Array {
  const out = new Uint8Array(s.length / 2);
  for (let i = 0; i < out.length; i++) out[i] = parseInt(s.slice(i * 2, i * 2 + 2), 16);
  return out;
}

function vectorFrame(v: FrameVector): Frame {
  if (v.kind === FrameKind.Rpc) return { kind: FrameKind.Rpc, text: v.text ?? '' };
  const kind = v.kind === FrameKind.PtyOutput ? FrameKind.PtyOutput : FrameKind.PtyInput;
  return { kind, channel: v.channel ?? 0, data: hex(v.dataHex ?? '') };
}

describe('frame codec', () => {
  const vectors = (load('frames') as { frames: FrameVector[] }).frames;

  for (const v of vectors) {
    it(`matches Rust vector: ${v.name}`, () => {
      const bytes = hex(v.hex);
      expect(encodeFrame(vectorFrame(v))).toEqual(bytes);
      const dec = new FrameDecoder();
      dec.push(bytes);
      expect(dec.next()).toEqual(vectorFrame(v));
      expect(dec.next()).toBeNull();
      expect(dec.buffered).toBe(0);
    });
  }

  it('decodes a stream fed byte by byte', () => {
    const all = vectors.map((v) => hex(v.hex));
    const stream = new Uint8Array(all.reduce((n, b) => n + b.length, 0));
    let off = 0;
    for (const b of all) {
      stream.set(b, off);
      off += b.length;
    }
    const dec = new FrameDecoder();
    const got: Frame[] = [];
    for (const byte of stream) {
      dec.push(Uint8Array.of(byte));
      for (let f = dec.next(); f !== null; f = dec.next()) got.push(f);
    }
    expect(got).toEqual(vectors.map(vectorFrame));
  });

  it('rejects oversize, unknown kind and short binary frames', () => {
    const big = new FrameDecoder();
    big.push(Uint8Array.of(0, 0, 0x10, 0, 1));
    expect(() => big.next()).toThrow(FrameError);
    const unknown = new FrameDecoder();
    unknown.push(Uint8Array.of(3, 0, 0, 0, 0));
    expect(() => unknown.next()).toThrow(FrameError);
    const short = new FrameDecoder();
    short.push(Uint8Array.of(1, 0, 0, 0, 2, 0, 0));
    expect(() => short.next()).toThrow(FrameError);
    expect(() =>
      encodeFrame({ kind: FrameKind.PtyInput, channel: 1, data: new Uint8Array(MAX_FRAME_LEN) }),
    ).toThrow(FrameError);
  });
});
