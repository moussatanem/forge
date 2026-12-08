// Where an agent's tab goes (D-047): every agent is a tab of its own workspace. Pure functions
// over the workspaces state.
import {
  isAgentPane,
  isDiffPane,
  focusPane,
  openAgentPane,
  panesOf,
  type IdGen,
  type LayoutState,
  type SplitDirection,
} from '../layout/tree';
import {
  layoutOf,
  openTabIn,
  switchWorkspace,
  updateWorkspace,
  workspaceKeys,
  worktreeKey,
  type WorkspaceKey,
  type WorkspacesState,
} from '../layout/workspaces';

export interface PlaceOptions {
  /** `tab` (default) or split next to the focused pane of the workspace. */
  readonly where?: 'tab' | SplitDirection;
  /** A new tab goes first in the workspace's tab bar (the composer does this). */
  readonly first?: boolean;
  readonly ids?: IdGen;
}

/** The workspace (and pane) already showing `agentId`, if any. */
export function findAgentTab(
  ws: WorkspacesState,
  agentId: string,
): { key: WorkspaceKey; paneId: string } | null {
  for (const key of workspaceKeys(ws)) {
    for (const tab of layoutOf(ws, key).tabs) {
      for (const p of panesOf(tab.root)) {
        if (isAgentPane(p) && p.agentId === agentId) return { key, paneId: p.id };
      }
    }
  }
  return null;
}

function moveActiveTabFirst(l: LayoutState): LayoutState {
  const i = l.tabs.findIndex((t) => t.id === l.activeTabId);
  const tab = l.tabs[i];
  if (i <= 0 || tab === undefined) return l;
  return { ...l, tabs: [tab, ...l.tabs.filter((t) => t.id !== tab.id)] };
}

/**
 * Shows an agent: focuses its existing tab (switching to that workspace), else opens a tab in
 * workspace `key`. The workspace becomes the active one either way.
 */
export function placeAgent(
  ws: WorkspacesState,
  agentId: string,
  key: WorkspaceKey,
  { where = 'tab', first = false, ids }: PlaceOptions = {},
): WorkspacesState {
  const existing = findAgentTab(ws, agentId);
  if (existing !== null) {
    return switchWorkspace(
      updateWorkspace(ws, existing.key, (l) => focusPane(l, existing.paneId)),
      existing.key,
    );
  }
  if (where !== 'tab') {
    const split = updateWorkspace(ws, key, (l) => openAgentPane(l, agentId, where, ids));
    return switchWorkspace(split, key);
  }
  const opened = openTabIn(ws, key, { kind: 'agent', agentId }, ids === undefined ? {} : { ids });
  return first ? updateWorkspace(opened, key, moveActiveTabFirst) : opened;
}

/** The pane of the diff tab already open for `worktreePath`, if any. */
export function findDiffTab(
  ws: WorkspacesState,
  worktreePath: string,
): { key: WorkspaceKey; paneId: string } | null {
  const key = worktreeKey(worktreePath);
  for (const tab of layoutOf(ws, key).tabs) {
    for (const p of panesOf(tab.root)) {
      if (isDiffPane(p) && p.worktreePath === worktreePath) return { key, paneId: p.id };
    }
  }
  return null;
}

/** Opens (or focuses) the diff tab of a worktree, in that worktree's workspace. */
export function placeDiff(ws: WorkspacesState, worktreePath: string, ids?: IdGen): WorkspacesState {
  const existing = findDiffTab(ws, worktreePath);
  if (existing !== null) {
    return switchWorkspace(
      updateWorkspace(ws, existing.key, (l) => focusPane(l, existing.paneId)),
      existing.key,
    );
  }
  return openTabIn(
    ws,
    worktreeKey(worktreePath),
    { kind: 'diff', worktreePath },
    ids === undefined ? {} : { ids },
  );
}
