import type { Event as DaemonEvent, SessionInfo } from '@forge/protocol';
import type { ConnectionState } from '../../../shared/bridge';
import { commandForEvent } from '../keymap';
import { activeTab, assignSession, focusPane } from '../layout/tree';
import { IS_DEV, PLATFORM } from '../platform';
import { useApp } from '../store/app';
import { worktreePathOf, workspaceOfPane } from '../layout/workspaces';
import { useLayout } from '../store/layout';
import { PaneTerminal, type PaneHooks } from './PaneTerminal';

// Pane terminals by pane id. They outlive React renders and are disposed only when their pane
// is closed.
const panes = new Map<string, PaneTerminal>();
let connection: ConnectionState | null = null;

const hooks: PaneHooks = {
  onSession: (paneId, sessionId) => {
    useLayout.getState().updateAll((l) => assignSession(l, paneId, sessionId));
  },
  onStatus: (paneId, status) => {
    useApp.getState().setPaneStatus(paneId, status);
  },
  onNotice: (paneId, text) => {
    useApp.getState().setPaneNotice(paneId, text);
  },
  onFocus: (paneId) => {
    useLayout.getState().updateAll((l) => focusPane(l, paneId));
  },
  wantsFocus: (paneId) =>
    !useApp.getState().paletteOpen &&
    activeTab(useLayout.getState().layout)?.focusedPaneId === paneId,
  isAppShortcut: (e) => e.type === 'keydown' && commandForEvent(PLATFORM, IS_DEV, e) !== null,
  sessionInfo: (id) => useApp.getState().sessions[id],
  workspaceOf: (paneId) => {
    const key = workspaceOfPane(useLayout.getState().workspaces, paneId);
    return key === null ? undefined : (worktreePathOf(key) ?? undefined);
  },
};

/** Registry key of the live terminal shown inside agent pane `paneId`. */
export function agentTerminalKey(paneId: string): string {
  return `agent:${paneId}`;
}

/**
 * Hooks of an agent's live terminal: keyed apart from layout panes (its session never goes into
 * the layout), and focus follows the agent pane that hosts it.
 */
function agentHooks(paneId: string): PaneHooks {
  return {
    ...hooks,
    onSession: () => undefined,
    onFocus: () => {
      useLayout.getState().updateAll((l) => focusPane(l, paneId));
    },
    wantsFocus: () => hooks.wantsFocus(paneId),
  };
}

/**
 * The live terminal of the agent pane `paneId`, bound to the agent's session (D-040). It never
 * creates, restarts or closes a session. A different `sessionId` replaces the old terminal.
 */
export function getAgentTerminal(paneId: string, sessionId: string): PaneTerminal {
  const key = agentTerminalKey(paneId);
  let pane = panes.get(key);
  if (pane !== undefined && pane.currentSessionId !== sessionId && pane.owned) {
    disposePaneTerminal(key, false);
    pane = undefined;
  }
  if (pane === undefined) {
    pane = new PaneTerminal(key, sessionId, agentHooks(paneId), window.forge, true);
    panes.set(key, pane);
    if (connection !== null) pane.sync(connection);
  }
  return pane;
}

/** The agent terminal of agent pane `paneId`, if it has one. */
export function findAgentTerminal(paneId: string): PaneTerminal | undefined {
  return panes.get(agentTerminalKey(paneId));
}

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
  // An agent pane's live terminal goes with it; the agent's session keeps running.
  const agentKey = agentTerminalKey(paneId);
  if (panes.has(agentKey)) disposePaneTerminal(agentKey, false);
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

/**
 * After a `resync` of sessions: panes whose session is gone or has exited (events lost) are
 * marked ended, as `sessionClosed` / `sessionExited` would have done. Only sessions in `known`
 * (known before `session.list` was sent) are judged, so a session created meanwhile is never
 * taken for a closed one.
 */
export function reconcilePaneSessions(
  list: readonly SessionInfo[],
  known: ReadonlySet<string>,
): void {
  const byId = new Map(list.map((s) => [s.id, s]));
  for (const p of panes.values()) {
    const id = p.currentSessionId;
    if (id === undefined || !known.has(id)) continue;
    const s = byId.get(id);
    if (s === undefined || s.state.kind === 'ended') p.sessionEnded(id);
    else if (s.state.kind === 'exited') p.sessionEnded(id, s.state.code, s.state.signal);
  }
}

/** Screen text of every live pane, keyed by pane id (e2e checks only). */
export function screens(): Record<string, string> {
  return Object.fromEntries([...panes].map(([id, p]) => [id, p.screenText()]));
}
