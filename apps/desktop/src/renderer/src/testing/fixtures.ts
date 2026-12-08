// Typed agent/inbox fixtures for tests and the offscreen screenshot preview. Shapes come from the
// generated protocol types, so any protocol change breaks the build here first.
import type {
  AgentGetResult,
  AgentInfo,
  AgentUpdateRecord,
  Capabilities,
  HarnessInfo,
  InboxItem,
  Project,
  WorktreeEntry,
} from '@forge/protocol';

export const T0 = 1765190500000;
const CWD = '/tmp/forge-demo-7Qx2aB';

export const ACP_CAPS: Capabilities = {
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

export const DEMO_AGENT: AgentInfo = {
  id: '01938b00-1a2b-7c3d-8e4f-5a6b7c8d9e01',
  name: 'Demo agent',
  harnessId: 'demo',
  status: 'waitingApproval',
  activity: 'Run make test',
  cwd: CWD,
  capabilities: ACP_CAPS,
  createdAt: T0,
};

export const WORKTREE_AGENT: AgentInfo = {
  id: '01938b00-3c4d-7e5f-a061-7c8d9e0f1a23',
  name: 'refactor-parser',
  harnessId: 'claude-acp',
  status: 'working',
  activity: 'Editing src/parser/lexer.rs',
  cwd: '/home/user/.local/share/forge/worktrees/3f2a9c1e/01938b00',
  worktree: {
    path: '/home/user/.local/share/forge/worktrees/3f2a9c1e/01938b00',
    branch: 'forge/refactor-parser-01938b00',
    repo: '/home/user/project',
  },
  capabilities: ACP_CAPS,
  createdAt: T0 + 1000,
};

export const IDLE_AGENT: AgentInfo = {
  id: '01938b00-5e6f-7a8b-9c0d-1e2f3a4b5c6d',
  name: 'docs',
  harnessId: 'demo',
  status: 'idle',
  cwd: '/tmp/forge-demo-k2Lm9z',
  capabilities: ACP_CAPS,
  createdAt: T0 + 2000,
};

export const ERROR_AGENT: AgentInfo = {
  id: '01938b00-7a8b-7c9d-8e0f-1a2b3c4d5e6f',
  name: 'flaky-tests',
  harnessId: 'demo',
  status: 'error',
  cwd: '/tmp/forge-demo-Zp0qW1',
  capabilities: ACP_CAPS,
  createdAt: T0 + 3000,
  lastError: 'agent exited with code 1',
};

export const AGENTS: readonly AgentInfo[] = [DEMO_AGENT, WORKTREE_AGENT, IDLE_AGENT, ERROR_AGENT];

/** Capabilities of a terminal (PTY) agent: live terminal, heuristic status. */
export const PTY_CAPS: Capabilities = {
  ...ACP_CAPS,
  acp: false,
  permissions: false,
  structuredUpdates: false,
  liveTerminal: true,
  usage: false,
  contextWindow: false,
};

/** A `claude-cli` terminal agent in its own worktree, stopped at an approval prompt. */
export const PTY_AGENT: AgentInfo = {
  id: '01938b00-9c0d-7e1f-8a2b-3c4d5e6f7a8b',
  name: 'claude: fix flaky test',
  harnessId: 'claude-cli',
  status: 'waitingApproval',
  activity: 'Do you want to proceed?',
  cwd: '/home/user/.local/share/forge/worktrees/3f2a9c1e/01938b00-9c0d',
  worktree: {
    path: '/home/user/.local/share/forge/worktrees/3f2a9c1e/01938b00-9c0d',
    branch: 'forge/fix-flaky-test-9c0d',
    repo: '/home/user/project',
  },
  sessionId: '01938b00-aaaa-7bbb-8ccc-dddddddddddd',
  capabilities: PTY_CAPS,
  createdAt: T0 + 4000,
};

/** The attention item a PTY agent's approval prompt becomes. */
export const PTY_ATTENTION: InboxItem = {
  id: '01938b01-7a8b-7c9d-8e0f-1a2b3c4d5e70',
  agentId: PTY_AGENT.id,
  kind: 'attention',
  blockedSince: T0 + 9000,
  title: 'Do you want to proceed?',
  options: [],
  excerpt:
    '● Bash(cargo test -p parser)\n  ⎿  Running...\n\n Do you want to proceed?\n ❯ 1. Yes\n   2. No, and tell Claude what to do differently (esc)\n',
};

function rec(seq: number, update: AgentUpdateRecord['update']): AgentUpdateRecord {
  return { seq, at: T0 + seq * 400, update };
}

export const DEMO_HISTORY: readonly AgentUpdateRecord[] = [
  rec(1, { kind: 'userMessage', text: 'demo' }),
  rec(2, {
    kind: 'plan',
    entries: [
      { content: 'Read the README', priority: 'high', status: 'completed' },
      { content: 'Write DEMO.md', priority: 'medium', status: 'completed' },
      { content: 'Run the tests', priority: 'low', status: 'inProgress' },
    ],
  }),
  rec(3, { kind: 'thoughtChunk', text: 'The README describes the layout. ' }),
  rec(4, { kind: 'thoughtChunk', text: 'A short DEMO.md next to it is enough.' }),
  rec(5, { kind: 'agentMessageChunk', text: 'I will read the README first, ' }),
  rec(6, { kind: 'agentMessageChunk', text: 'then add a short DEMO.md.' }),
  rec(7, {
    kind: 'toolCall',
    toolCallId: 'call-1',
    title: 'Read README.md',
    toolKind: 'read',
    status: 'completed',
    locations: [{ path: `${CWD}/README.md`, line: 1 }],
    content: [{ kind: 'text', text: '# Project\n\nA small example project.' }],
  }),
  rec(8, {
    kind: 'toolCall',
    toolCallId: 'call-2',
    title: 'Edit README.md',
    toolKind: 'edit',
    status: 'pending',
    locations: [{ path: `${CWD}/README.md` }],
    content: [
      {
        kind: 'diff',
        path: `${CWD}/README.md`,
        oldText: '# Project\n\nA small example project.\n\n## Usage\n\nRun it.\n',
        newText:
          '# Project\n\nA small example project.\n\nSee DEMO.md for a tour.\n\n## Usage\n\nRun it with make.\n',
      },
    ],
  }),
  rec(9, { kind: 'toolCallUpdate', toolCallId: 'call-2', status: 'completed' }),
  rec(10, {
    kind: 'toolCall',
    toolCallId: 'call-3',
    title: 'Write DEMO.md',
    toolKind: 'edit',
    status: 'completed',
    locations: [{ path: `${CWD}/DEMO.md` }],
    content: [
      {
        kind: 'diff',
        path: `${CWD}/DEMO.md`,
        newText: '# Demo\n\nWritten by the Demo agent.\n',
      },
    ],
  }),
  rec(11, {
    kind: 'filesChanged',
    paths: [`${CWD}/DEMO.md`, `${CWD}/README.md`],
  }),
  rec(12, { kind: 'agentMessageChunk', text: 'Both files are written. Running the tests now.' }),
  rec(13, {
    kind: 'toolCall',
    toolCallId: 'call-4',
    title: 'Run make test',
    toolKind: 'execute',
    status: 'pending',
    locations: [],
    content: [],
  }),
  rec(14, { kind: 'usage', used: 5120, size: 200000 }),
  rec(15, { kind: 'stderr', text: 'demo: scenario demo, speed 1\n' }),
];

/** A last (or only) `agent.get` page holding `updates`. */
export function getResult(
  info: AgentInfo,
  updates: readonly AgentUpdateRecord[],
  sinceSeq = 0,
): AgentGetResult {
  return { info, updates: [...updates], more: false, nextSeq: updates.at(-1)?.seq ?? sinceSeq };
}

export const DEMO_GET: AgentGetResult = getResult(DEMO_AGENT, DEMO_HISTORY);

export const INBOX: readonly InboxItem[] = [
  {
    id: '01938b01-2b3c-7d4e-9f50-6b7c8d9e0f12',
    agentId: DEMO_AGENT.id,
    kind: 'permission',
    blockedSince: T0 + 6000,
    title: 'Run make test',
    toolCallId: 'call-4',
    toolKind: 'execute',
    command: 'make test',
    paths: [CWD],
    options: [
      { optionId: 'allow', name: 'Allow', kind: 'allowOnce' },
      { optionId: 'always', name: 'Always allow', kind: 'allowAlways' },
      { optionId: 'reject', name: 'Reject', kind: 'rejectOnce' },
    ],
  },
  {
    id: '01938b01-5e6f-7071-8283-9e0f1a2b3c45',
    agentId: WORKTREE_AGENT.id,
    kind: 'permission',
    blockedSince: T0 + 4000,
    title: 'Edit src/parser/lexer.rs',
    toolCallId: 'call-9',
    toolKind: 'edit',
    paths: [`${WORKTREE_AGENT.cwd}/src/parser/lexer.rs`],
    diff: {
      path: `${WORKTREE_AGENT.cwd}/src/parser/lexer.rs`,
      oldText: 'fn next(&mut self) -> Token {\n    self.pos += 1;\n    self.peek()\n}\n',
      newText:
        'fn next(&mut self) -> Option<Token> {\n    let t = self.peek()?;\n    self.pos += 1;\n    Some(t)\n}\n',
    },
    options: [
      { optionId: 'allow', name: 'Allow', kind: 'allowOnce' },
      { optionId: 'reject', name: 'Reject', kind: 'rejectOnce' },
    ],
  },
  {
    id: '01938b01-6f70-7182-9394-0f1a2b3c4d56',
    agentId: IDLE_AGENT.id,
    kind: 'attention',
    blockedSince: T0 + 8000,
    title: 'Do you want to make this edit?',
    options: [],
  },
];

export const HARNESSES: readonly HarnessInfo[] = [
  { id: 'demo', name: 'Demo agent', kind: 'demo', available: true, version: '0.1.0' },
  {
    id: 'claude-acp',
    name: 'Claude Code (ACP)',
    kind: 'acp',
    available: false,
    missingReason: 'claude-agent-acp not found on PATH',
    installHint: 'npm install -g @agentclientprotocol/claude-agent-acp',
  },
  {
    id: 'aider',
    name: 'Aider',
    kind: 'pty',
    available: false,
    missingReason: 'aider not found on PATH',
    installHint: 'pipx install aider-chat',
  },
];

// ---------------------------------------------------------------------------------------------
// Projects and worktrees (sidebar)

export const PROJECT_PATH = '/home/user/forge-demo';

export const PROJECT: Project = {
  path: PROJECT_PATH,
  name: 'forge-demo',
  addedAt: T0,
  defaultBase: 'origin/main',
};

export const MAIN_WORKTREE: WorktreeEntry = {
  project: PROJECT_PATH,
  path: PROJECT_PATH,
  branch: 'main',
  head: '1a2b3c4',
  isMain: true,
  managed: false,
  state: 'ready',
};

export const FEATURE_WORKTREE: WorktreeEntry = {
  project: PROJECT_PATH,
  path: '/home/user/.local/share/forge/worktrees/3f2a9c1e/parser-9d8c7b6a',
  branch: 'forge/parser-9d8c7b6a',
  head: '5e6f7a8',
  isMain: false,
  managed: true,
  baseRef: 'origin/main',
  state: 'ready',
  changedFiles: 3,
};

export const WORKTREES: readonly WorktreeEntry[] = [MAIN_WORKTREE, FEATURE_WORKTREE];
