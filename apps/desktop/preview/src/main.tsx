// Fixture preview: the real App, wired to a FakeBridge serving typed protocol fixtures. The hash
// picks the view: #agents (control room), #detail (agent detail pane), #inbox, #new (dialog).
import type { AgentGetResult, AgentInfo, InboxItem, MethodName } from '@forge/protocol';
import { StrictMode } from 'react';
import { createRoot } from 'react-dom/client';
import { App } from '../../src/renderer/src/App';
import { startDaemonSync } from '../../src/renderer/src/sync';
import { useAgents } from '../../src/renderer/src/store/agents';
import { useApp } from '../../src/renderer/src/store/app';
import { FakeBridge } from '../../src/renderer/src/testing/fake-bridge';
import {
  AGENTS,
  DEMO_AGENT,
  DEMO_GET,
  HARNESSES,
  INBOX,
  T0,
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
// One tab with the Demo agent's detail pane (shown by #detail, behind the other views).
const layout = {
  version: 1,
  tabs: [
    {
      id: 'tab-1',
      root: { type: 'pane', kind: 'agent', id: 'pane-1', agentId: DEMO_AGENT.id },
      focusedPaneId: 'pane-1',
    },
  ],
  activeTabId: 'tab-1',
};

const bridge = new FakeBridge((method: MethodName) => {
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
    default:
      return undefined;
  }
});
Object.defineProperty(window, 'forge', { value: bridge });

startDaemonSync(bridge);
useApp.getState().setView(view === 'detail' ? 'terminals' : view === 'inbox' ? 'inbox' : 'agents');
if (view === 'new') useAgents.getState().setNewAgentOpen(true);
bridge.setConnection({ status: 'ready', epoch: 1, daemonVersion: '0.0.0' });

const root = document.getElementById('root');
if (root === null) throw new Error('Missing #root element');
createRoot(root).render(
  <StrictMode>
    <App />
  </StrictMode>,
);
