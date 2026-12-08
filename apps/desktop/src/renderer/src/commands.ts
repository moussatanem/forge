import type { CommandId } from './keymap';
import {
  activeTab,
  addTab,
  closePane,
  closeTab,
  cycleTab,
  focusAdjacentPane,
  splitFocused,
  type LayoutState,
  type PaneNode,
} from './layout/tree';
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
    case 'window.reload':
      window.location.reload();
      return;
    case 'window.toggleDevTools':
      window.forge.toggleDevTools();
      return;
  }
}

/** Closes one specific tab (tab bar close button). */
export function closeTabById(tabId: string): void {
  removing((l) => closeTab(l, tabId));
}
