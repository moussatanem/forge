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
import { worktreePathOf } from './layout/workspaces';
import { useLayout } from './store/layout';
import { usePrefs } from './store/prefs';
import { useWorkspace } from './store/workspace';
import { disposePaneTerminal, findAgentTerminal, findPaneTerminal } from './terminal/registry';
import { openComposer } from './composer/open';
import { useJump } from './palette/jump-state';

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
  const app = useApp.getState();
  if (app.controlRoomOpen) return null;
  const tab = activeTab(useLayout.getState().layout);
  const pane = tab === null ? null : findPane(tab.root, tab.focusedPaneId);
  return pane?.kind === 'agent' ? pane.agentId : null;
}

/** Returns keyboard focus to the active tab's focused pane (after using the sidebar). */
export function focusActivePane(): void {
  const tab = activeTab(useLayout.getState().layout);
  if (tab === null) return;
  (findPaneTerminal(tab.focusedPaneId) ?? findAgentTerminal(tab.focusedPaneId))?.focus();
}

/** Opens the sidebar if needed and focuses its active row (or its filter box). */
export function focusSidebar(): void {
  useWorkspace.getState().setSidebarOpen(true);
  requestAnimationFrame(() => {
    const el =
      document.querySelector<HTMLElement>('[data-sidebar-row][data-active="true"]') ??
      document.querySelector<HTMLElement>('[data-sidebar-focus]');
    el?.focus();
  });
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
    // The jump palette and diff tabs land in later tasks.
    case 'sidebar.focus':
      focusSidebar();
      return;
    case 'view.controlRoom':
      app.setControlRoomOpen(!app.controlRoomOpen);
      return;
    case 'inbox.toggle':
      app.setInboxOpen(!app.inboxOpen);
      return;
    case 'sidebar.toggle': {
      const open = !useWorkspace.getState().sidebarOpen;
      useWorkspace.getState().setSidebarOpen(open);
      if (!open && document.activeElement?.closest('[data-testid="sidebar"]') != null) {
        focusActivePane();
      }
      return;
    }
    case 'jump.open':
      useJump.getState().setOpen(!useJump.getState().open);
      return;
    case 'worktree.diff': {
      const key = useLayout.getState().workspaces.active;
      const path = worktreePathOf(key);
      if (path !== null) useLayout.getState().openTab(key, { kind: 'diff', worktreePath: path });
      return;
    }
    case 'worktree.compose':
      openComposer();
      return;
    case 'keys.terminalFirst':
      usePrefs.getState().setTerminalFirst(!usePrefs.getState().terminalFirst);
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
