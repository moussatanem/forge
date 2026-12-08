import type { Event as DaemonEvent } from '@forge/protocol';
import type { ConnectionState } from '../../../shared/bridge';
import { commandForEvent } from '../keymap';
import { activeTab, assignSession, focusPane } from '../layout/tree';
import { IS_DEV, PLATFORM } from '../platform';
import { useApp } from '../store/app';
import { useLayout } from '../store/layout';
import { PaneTerminal, type PaneHooks } from './PaneTerminal';

// Pane terminals by pane id. They outlive React renders and are disposed only when their pane
// is closed.
const panes = new Map<string, PaneTerminal>();
let connection: ConnectionState | null = null;

const hooks: PaneHooks = {
  onSession: (paneId, sessionId) => {
    useLayout.getState().update((l) => assignSession(l, paneId, sessionId));
  },
  onStatus: (paneId, status) => {
    useApp.getState().setPaneStatus(paneId, status);
  },
  onNotice: (paneId, text) => {
    useApp.getState().setPaneNotice(paneId, text);
  },
  onFocus: (paneId) => {
    useLayout.getState().update((l) => focusPane(l, paneId));
  },
  wantsFocus: (paneId) =>
    !useApp.getState().paletteOpen &&
    activeTab(useLayout.getState().layout)?.focusedPaneId === paneId,
  isAppShortcut: (e) => e.type === 'keydown' && commandForEvent(PLATFORM, IS_DEV, e) !== null,
  sessionInfo: (id) => useApp.getState().sessions[id],
};

export function getPaneTerminal(paneId: string, sessionId: string | undefined): PaneTerminal {
  let pane = panes.get(paneId);
  if (pane === undefined) {
    pane = new PaneTerminal(paneId, sessionId, hooks);
    panes.set(paneId, pane);
    if (connection !== null) pane.sync(connection);
  }
  return pane;
}

export function findPaneTerminal(paneId: string): PaneTerminal | undefined {
  return panes.get(paneId);
}

/** Disposes a closed pane's terminal, closing its session when `closeSession`. */
export function disposePaneTerminal(paneId: string, closeSession: boolean): void {
  panes.get(paneId)?.dispose(closeSession);
  panes.delete(paneId);
  useApp.getState().setPaneStatus(paneId, null);
  useApp.getState().setPaneNotice(paneId, null);
}

/** Propagates a connection change to every pane. */
export function syncPanes(conn: ConnectionState): void {
  connection = conn;
  for (const p of panes.values()) p.sync(conn);
}

/** Routes session lifecycle events to the panes showing those sessions. */
export function routeEvent(e: DaemonEvent): void {
  if (e.kind === 'sessionDetached') {
    for (const p of panes.values()) p.channelDetached(e.id, e.channel, e.reason);
    return;
  }
  if (e.kind !== 'sessionExited' && e.kind !== 'sessionClosed') return;
  for (const p of panes.values()) {
    if (p.currentSessionId !== e.id) continue;
    if (e.kind === 'sessionExited') p.sessionEnded(e.id, e.code, e.signal);
    else p.sessionEnded(e.id);
  }
}

/** Screen text of every live pane, keyed by pane id (e2e checks only). */
export function screens(): Record<string, string> {
  return Object.fromEntries([...panes].map(([id, p]) => [id, p.screenText()]));
}
