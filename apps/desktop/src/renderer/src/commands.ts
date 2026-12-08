import { cancelAgent, inboxTarget, respondInbox, showAgent } from './agents/controller';
import { agentPaneView, isTerminalAgent } from './agents/format';
import type { CommandId } from './keymap';
import {
  activeTab,
  findPane,
  addTab,
  closePane,
  closeTab,
  cycleTab,
  focusAdjacentPane,
  splitFocused,
  type LayoutState,
  type PaneNode,
} from './layout/tree';
import { useAgents } from './store/agents';
import { useApp } from './store/app';
import { useLayout } from './store/layout';
import { disposePaneTerminal, findPaneTerminal } from './terminal/registry';

/** Applies a layout change that removes panes, then closes their sessions. Never leaves zero tabs. */
function removing(fn: (l: LayoutState) => { state: LayoutState; closed: PaneNode[] }): void {
  let closed: PaneNode[] = [];
  useLayout.getState().update((l) => {
    const r = fn(l);
    closed = r.closed;
    return r.state.tabs.length === 0 ? addTab(r.state) : r.state;
  });
  for (const p of closed) disposePaneTerminal(p.id, true);
}

/** Agent of the focused pane, while the terminals area shows and that pane is an agent pane. */
function focusedAgentId(): string | null {
  if (useApp.getState().view !== 'terminals') return null;
  const tab = activeTab(useLayout.getState().layout);
  const pane = tab === null ? null : findPane(tab.root, tab.focusedPaneId);
  return pane?.kind === 'agent' ? pane.agentId : null;
}

/** Runs a command from the keymap (shortcut or palette). */
export function runCommand(id: CommandId): void {
  const layout = useLayout.getState();
  const app = useApp.getState();
  switch (id) {
    case 'palette.toggle':
      app.setPaletteOpen(!app.paletteOpen);
      return;
    case 'tab.new':
      layout.update((l) => addTab(l));
      return;
    case 'tab.close':
      removing((l) =>
        l.activeTabId === null ? { state: l, closed: [] } : closeTab(l, l.activeTabId),
      );
      return;
    case 'tab.next':
      layout.update((l) => cycleTab(l, 1));
      return;
    case 'tab.prev':
      layout.update((l) => cycleTab(l, -1));
      return;
    case 'pane.splitRight':
      layout.update((l) => splitFocused(l, 'row'));
      return;
    case 'pane.splitDown':
      layout.update((l) => splitFocused(l, 'column'));
      return;
    case 'pane.close':
      removing((l) => {
        const tab = activeTab(l);
        return tab === null ? { state: l, closed: [] } : closePane(l, tab.focusedPaneId);
      });
      return;
    case 'pane.focusNext':
      layout.update((l) => focusAdjacentPane(l, 1));
      return;
    case 'pane.focusPrev':
      layout.update((l) => focusAdjacentPane(l, -1));
      return;
    case 'pane.reattach': {
      const tab = activeTab(layout.layout);
      if (tab !== null) findPaneTerminal(tab.focusedPaneId)?.retry();
      return;
    }
    case 'view.terminals':
      app.setView('terminals');
      return;
    case 'view.agents':
      app.setView('agents');
      return;
    case 'view.inbox':
      app.setView('inbox');
      return;
    case 'agent.new':
      useAgents.getState().setNewAgentOpen(true);
      return;
    case 'agent.interrupt': {
      const agentId = focusedAgentId();
      if (agentId !== null) {
        cancelAgent(agentId).catch((err: unknown) => {
          console.error('interrupt failed', err);
        });
      }
      return;
    }
    case 'agent.toggleView': {
      const agentId = focusedAgentId();
      const info = agentId === null ? undefined : useAgents.getState().agents[agentId];
      if (info === undefined || !isTerminalAgent(info)) return;
      const current = agentPaneView(info, useAgents.getState().agentView[info.id]);
      useAgents.getState().setAgentView(info.id, current === 'terminal' ? 'activity' : 'terminal');
      return;
    }
    case 'agent.remove': {
      const agentId = focusedAgentId();
      if (agentId !== null && useAgents.getState().agents[agentId] !== undefined) {
        useAgents.getState().setRemoveTarget(agentId);
      }
      return;
    }
    case 'inbox.allowOnce':
    case 'inbox.allowAlways':
    case 'inbox.reject': {
      const item = inboxTarget();
      if (item?.kind !== 'permission') return;
      const decision =
        id === 'inbox.allowOnce'
          ? 'allowOnce'
          : id === 'inbox.allowAlways'
            ? 'allowAlways'
            : 'reject';
      void respondInbox(item.id, decision);
      return;
    }
    case 'inbox.goToAgent': {
      const item = inboxTarget();
      if (item !== null) showAgent(item.agentId, 'tab', 'terminal');
      return;
    }
    case 'window.reload':
      window.location.reload();
      return;
    case 'window.toggleDevTools':
      window.forge.toggleDevTools();
      return;
  }
}

/** Closes one specific pane (e.g. an agent pane whose agent is gone). */
export function closePaneById(paneId: string): void {
  removing((l) => closePane(l, paneId));
}

/** Closes one specific tab (tab bar close button). */
export function closeTabById(tabId: string): void {
  removing((l) => closeTab(l, tabId));
}
