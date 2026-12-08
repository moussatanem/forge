// Per-workspace layouts (layout v2, D-047). Each workspace (a worktree, or the `shells` group for
// terminals that belong to no worktree) has its own tabs and split trees; one is active. Pure
// functions over immutable data; the zustand store wraps them. Stored as UI-private JSON under
// `ui.state` key "layout" (D-027); version 1 documents migrate into `shells`.

import {
  addTabWith,
  defaultIdGen,
  EMPTY_LAYOUT,
  isRecord,
  LAYOUT_VERSION as LAYOUT_V1,
  panesOf,
  parseLayout,
  parseTabs,
  reconcileSessions,
  type IdGen,
  type LayoutState,
  type PaneNode,
  type TabState,
} from './tree';

/** `shells`, or `wt:` followed by a worktree's absolute path. */
export type WorkspaceKey = 'shells' | `wt:${string}`;

export const SHELLS: WorkspaceKey = 'shells';

export const LAYOUT_V2 = 2;

export interface WorkspacesState {
  readonly workspaces: Readonly<Partial<Record<WorkspaceKey, LayoutState>>>;
  readonly active: WorkspaceKey;
}

export const EMPTY_WORKSPACES: WorkspacesState = {
  workspaces: { [SHELLS]: EMPTY_LAYOUT },
  active: SHELLS,
};

function isAbsolutePath(p: string): boolean {
  // POSIX paths on Linux/macOS; drive paths keep the Windows door open.
  return p.startsWith('/') || /^[A-Za-z]:[\\/]/.test(p);
}

/** The workspace key of a worktree. `path` must be absolute. */
export function worktreeKey(path: string): WorkspaceKey {
  return `wt:${path}`;
}

/** The worktree path of a `wt:` key; null for `shells`. */
export function worktreePathOf(key: WorkspaceKey): string | null {
  return key === SHELLS ? null : key.slice(3);
}

export function isWorkspaceKey(v: unknown): v is WorkspaceKey {
  if (v === SHELLS) return true;
  return (
    typeof v === 'string' && v.startsWith('wt:') && isAbsolutePath(v.slice(3)) && !v.includes('\0')
  );
}

/** Workspace keys present, `shells` first, then in insertion order. */
export function workspaceKeys(ws: WorkspacesState): WorkspaceKey[] {
  const keys = Object.keys(ws.workspaces).filter(isWorkspaceKey);
  return [SHELLS, ...keys.filter((k) => k !== SHELLS)];
}

/** The layout of `key`; empty when that workspace has none yet. */
export function layoutOf(ws: WorkspacesState, key: WorkspaceKey): LayoutState {
  return ws.workspaces[key] ?? EMPTY_LAYOUT;
}

export function activeLayout(ws: WorkspacesState): LayoutState {
  return layoutOf(ws, ws.active);
}

/** Applies `fn` to one workspace's layout. Returns `ws` itself when nothing changed. */
export function updateWorkspace(
  ws: WorkspacesState,
  key: WorkspaceKey,
  fn: (layout: LayoutState) => LayoutState,
): WorkspacesState {
  const before = layoutOf(ws, key);
  const after = fn(before);
  if (after === before) return ws;
  return { ...ws, workspaces: { ...ws.workspaces, [key]: after } };
}

export function updateActive(
  ws: WorkspacesState,
  fn: (layout: LayoutState) => LayoutState,
): WorkspacesState {
  return updateWorkspace(ws, ws.active, fn);
}

/** Applies `fn` to every workspace (e.g. a pane-id keyed change whose workspace is unknown). */
export function updateAll(
  ws: WorkspacesState,
  fn: (layout: LayoutState) => LayoutState,
): WorkspacesState {
  let next = ws;
  for (const key of workspaceKeys(ws)) next = updateWorkspace(next, key, fn);
  return next;
}

/** Makes `key` the active workspace. Its tabs are untouched (it may have none yet). */
export function switchWorkspace(ws: WorkspacesState, key: WorkspaceKey): WorkspacesState {
  return ws.active === key ? ws : { ...ws, active: key };
}

/** What a new tab shows. */
export type TabContent =
  | { readonly kind: 'terminal' }
  | { readonly kind: 'agent'; readonly agentId: string }
  | { readonly kind: 'diff'; readonly worktreePath: string; readonly base?: string };

function paneFor(content: TabContent, id: string): PaneNode {
  switch (content.kind) {
    case 'terminal':
      return { type: 'pane', id };
    case 'agent':
      return { type: 'pane', kind: 'agent', id, agentId: content.agentId };
    case 'diff':
      return content.base === undefined
        ? { type: 'pane', kind: 'diff', id, worktreePath: content.worktreePath }
        : {
            type: 'pane',
            kind: 'diff',
            id,
            worktreePath: content.worktreePath,
            base: content.base,
          };
  }
}

export interface OpenTabOptions {
  /** Also make the workspace the active one (default true). */
  readonly activate?: boolean;
  readonly ids?: IdGen;
}

/**
 * Opens a tab showing `content` in workspace `key`, after that workspace's active tab, and makes
 * it the workspace's active tab. With `activate` the workspace also becomes the active one.
 */
export function openTabIn(
  ws: WorkspacesState,
  key: WorkspaceKey,
  content: TabContent,
  { activate = true, ids = defaultIdGen }: OpenTabOptions = {},
): WorkspacesState {
  const next = updateWorkspace(ws, key, (l) => addTabWith(l, paneFor(content, ids()), ids));
  return activate ? switchWorkspace(next, key) : next;
}

/**
 * Forgets a workspace and returns the panes it held (their sessions are the caller's to close).
 * `shells` is emptied rather than removed; removing the active workspace activates `shells`.
 */
export function closeWorkspace(
  ws: WorkspacesState,
  key: WorkspaceKey,
): { state: WorkspacesState; closed: PaneNode[] } {
  const layout = ws.workspaces[key];
  if (layout === undefined) return { state: ws, closed: [] };
  const closed = layout.tabs.flatMap((t) => panesOf(t.root));
  const workspaces =
    key === SHELLS
      ? { ...ws.workspaces, [SHELLS]: EMPTY_LAYOUT }
      : Object.fromEntries(Object.entries(ws.workspaces).filter(([k]) => k !== key));
  return { state: { workspaces, active: ws.active === key ? SHELLS : ws.active }, closed };
}

/** Every pane of every workspace. */
export function allPanes(ws: WorkspacesState): PaneNode[] {
  return workspaceKeys(ws).flatMap((k) => layoutOf(ws, k).tabs.flatMap((t) => panesOf(t.root)));
}

/** Drops session ids the daemon no longer knows, in every workspace. */
export function reconcileAllSessions(
  ws: WorkspacesState,
  live: ReadonlySet<string>,
): WorkspacesState {
  return updateAll(ws, (l) => reconcileSessions(l, live));
}

// ---------------------------------------------------------------------------------------------
// Serialization

export interface SerializedWorkspaces {
  version: typeof LAYOUT_V2;
  workspaces: Record<string, { tabs: TabState[]; activeTabId: string | null }>;
  active: WorkspaceKey;
}

export function serializeWorkspaces(ws: WorkspacesState): SerializedWorkspaces {
  const workspaces: SerializedWorkspaces['workspaces'] = {};
  for (const key of workspaceKeys(ws)) {
    const l = layoutOf(ws, key);
    workspaces[key] = { tabs: l.tabs.map((t) => ({ ...t })), activeTabId: l.activeTabId };
  }
  return { version: LAYOUT_V2, workspaces, active: ws.active };
}

/** Moves a version 1 layout (one tab list) into the `shells` workspace. Pure. */
export function migrateV1(layout: LayoutState): WorkspacesState {
  return { workspaces: { [SHELLS]: layout }, active: SHELLS };
}

function parseV2(v: Record<string, unknown>): WorkspacesState | null {
  const raw = v['workspaces'];
  if (!isRecord(raw)) return null;
  const seen = new Set<string>();
  const workspaces: Partial<Record<WorkspaceKey, LayoutState>> = { [SHELLS]: EMPTY_LAYOUT };
  for (const [key, value] of Object.entries(raw)) {
    if (!isWorkspaceKey(key) || !isRecord(value)) return null;
    const layout = parseTabs(value['tabs'], value['activeTabId'], seen);
    if (layout === null) return null;
    workspaces[key] = layout;
  }
  const active = v['active'];
  return {
    workspaces,
    active: isWorkspaceKey(active) && workspaces[active] !== undefined ? active : SHELLS,
  };
}

/**
 * Parses the stored "layout" value: version 2 as is, version 1 migrated into `shells`. Anything
 * malformed or from an unknown version yields null (the caller starts fresh).
 */
export function parseStoredLayout(v: unknown): WorkspacesState | null {
  if (!isRecord(v)) return null;
  if (v['version'] === LAYOUT_V2) return parseV2(v);
  if (v['version'] === LAYOUT_V1) {
    const layout = parseLayout(v);
    return layout === null ? null : migrateV1(layout);
  }
  return null;
}

/** The workspace whose tabs hold pane `paneId`, if any. */
export function workspaceOfPane(ws: WorkspacesState, paneId: string): WorkspaceKey | null {
  for (const key of workspaceKeys(ws)) {
    for (const tab of layoutOf(ws, key).tabs) {
      if (panesOf(tab.root).some((p) => p.id === paneId)) return key;
    }
  }
  return null;
}
