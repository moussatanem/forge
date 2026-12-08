// Fixture preview: the real App, wired to a FakeBridge serving typed protocol fixtures. The hash
// picks the view: #detail (a worktree workspace with the agent tab and the sidebar), #agents (control
// room overlay), #inbox (slide-over), #new (composer), #diff (diff tab).
import type { AgentGetResult, AgentInfo, DiffFile, InboxItem, MethodName } from '@forge/protocol';
import { StrictMode } from 'react';
import { createRoot } from 'react-dom/client';
import { App } from '../../src/renderer/src/App';
import { startDaemonSync } from '../../src/renderer/src/sync';
import { useAgents } from '../../src/renderer/src/store/agents';
import { useApp } from '../../src/renderer/src/store/app';
import {
  FakeBridge,
  FakeRecorder,
  fakeWorkspaceDiff,
} from '../../src/renderer/src/testing/fake-bridge';
import {
  AGENTS,
  DEMO_AGENT,
  DEMO_GET,
  FEATURE_WORKTREE,
  HARNESSES,
  INBOX,
  PROJECT,
  T0,
  WORKTREES,
} from '../../src/renderer/src/testing/fixtures';
import './preview.css';

// Shift fixture times so "updated 2m ago" / "blocked 1m 40s" read naturally.
const shift = Date.now() - (T0 + 10 * 60_000);
const ago: Readonly<Record<string, number>> = {
  [AGENTS[0]?.id ?? '']: 4 * 60_000,
  [AGENTS[1]?.id ?? '']: 7 * 60_000,
  [AGENTS[2]?.id ?? '']: 25 * 60_000,
  [AGENTS[3]?.id ?? '']: 52 * 60_000,
};
const agents: AgentInfo[] = AGENTS.map((a) => ({
  ...a,
  createdAt: Date.now() - (ago[a.id] ?? 60_000),
}));
const inbox: InboxItem[] = INBOX.map((i) => ({ ...i, blockedSince: i.blockedSince + shift }));
const demo: AgentGetResult = {
  ...DEMO_GET,
  info: agents[0] ?? DEMO_AGENT,
  updates: DEMO_GET.updates.map((u) => ({ ...u, at: u.at + shift })),
};

const view = window.location.hash.slice(1) || 'agents';
// Layout v2: the feature worktree is the active workspace, with the Demo agent's tab (and, for
// #diff, a diff tab in front of it). Shells stays empty.
const wt = FEATURE_WORKTREE.path;
const agentTab = {
  id: 'tab-1',
  root: { type: 'pane', kind: 'agent', id: 'pane-1', agentId: DEMO_AGENT.id },
  focusedPaneId: 'pane-1',
};
const diffTab = {
  id: 'tab-2',
  root: { type: 'pane', kind: 'diff', id: 'pane-2', worktreePath: wt },
  focusedPaneId: 'pane-2',
};
const layout = {
  version: 2,
  workspaces: {
    [`wt:${wt}`]: {
      tabs: view === 'diff' ? [agentTab, diffTab] : [agentTab],
      activeTabId: view === 'diff' ? 'tab-2' : 'tab-1',
    },
  },
  active: `wt:${wt}`,
};

const diffFiles: DiffFile[] = [
  {
    path: 'src/parser/lexer.rs',
    status: 'modified',
    binary: false,
    additions: 2,
    deletions: 1,
    hunks: [
      {
        oldStart: 10,
        oldLines: 3,
        newStart: 10,
        newLines: 4,
        header: '@@ -10,3 +10,4 @@ fn next_token',
        lines: [
          { kind: 'context', text: 'let c = self.peek();', oldNo: 10, newNo: 10 },
          { kind: 'del', text: 'self.pos += 1;', oldNo: 11 },
          { kind: 'add', text: 'self.advance();', newNo: 11 },
          { kind: 'add', text: 'self.line += (c == 0x0a) as usize;', newNo: 12 },
          { kind: 'context', text: 'Some(c)', oldNo: 12, newNo: 13 },
        ],
      },
    ],
  },
  { path: 'DEMO.md', status: 'untracked', binary: false, additions: 0, deletions: 0, hunks: [] },
];
const diff = fakeWorkspaceDiff(diffFiles, 'origin/main');

const recorder = new FakeRecorder();
const demoAgent = agents[0] ?? DEMO_AGENT;
recorder.runs = [
  {
    id: 'run-preview',
    agentId: demoAgent.id,
    agentName: demoAgent.name,
    harnessId: 'demo',
    harnessKind: 'acp',
    dir: demoAgent.cwd,
    startedAt: Date.now() - 5 * 60_000,
    status: 'active',
    stepCount: 3,
    headSeq: 3,
  },
];
recorder.steps.set(
  'run-preview',
  [
    ['message', 'Prompt: add a demo file'],
    ['toolCall', 'Edit DEMO.md'],
    ['command', 'cargo test'],
  ].map(([kind, title], i) => ({
    seq: i + 1,
    at: Date.now() - (5 - i) * 60_000,
    kind: kind as 'message',
    turn: 1,
    title: title ?? '',
    detail: { type: 'baseline' as const },
    paths: [],
  })),
);

const bridge = new FakeBridge((method: MethodName, params: unknown) => {
  const rec = recorder.handle(method, params);
  if (rec !== undefined) return rec;
  switch (method) {
    case 'session.list':
      return [];
    case 'ui.state.get':
      return layout;
    case 'ui.state.set':
      return null;
    case 'agent.list':
      return agents;
    case 'inbox.list':
      return inbox;
    case 'agent.get':
      return demo;
    case 'agent.harnesses':
      return HARNESSES;
    case 'workspace.projects.list':
      return [PROJECT];
    case 'workspace.worktrees.list':
      return WORKTREES;
    case 'workspace.diff':
      return diff(params);
    default:
      return undefined;
  }
});
Object.defineProperty(window, 'forge', { value: bridge });

startDaemonSync(bridge);
useApp.getState().setInboxOpen(view === 'inbox');
useApp.getState().setControlRoomOpen(view === 'agents');
if (view === 'new') useAgents.getState().setNewAgentOpen(true);
bridge.setConnection({ status: 'ready', epoch: 1, daemonVersion: '0.0.0' });

const root = document.getElementById('root');
if (root === null) throw new Error('Missing #root element');
createRoot(root).render(
  <StrictMode>
    <App />
  </StrictMode>,
);
