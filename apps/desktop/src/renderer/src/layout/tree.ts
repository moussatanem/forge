// Tabs and binary split trees. Pure functions over immutable data; the zustand store wraps them.
// The serialized form is UI-private JSON stored by the daemon under `ui.state` key "layout"
// (D-027); the daemon never interprets it.

/** `row`: children side by side (split right). `column`: stacked (split down). */
export type SplitDirection = 'row' | 'column';

/** A terminal pane. Stored layouts from before agent panes have no `kind`. */
export interface TerminalPaneNode {
  readonly type: 'pane';
  readonly kind?: 'terminal';
  readonly id: string;
  /** Daemon session shown in this pane, once created. */
  readonly sessionId?: string;
}

/** An agent detail pane. The agent may no longer exist; the pane then says so. */
export interface AgentPaneNode {
  readonly type: 'pane';
  readonly kind: 'agent';
  readonly id: string;
  readonly agentId: string;
}

/** A read-only diff of a worktree against a base ref (the daemon picks the default base). */
export interface DiffPaneNode {
  readonly type: 'pane';
  readonly kind: 'diff';
  readonly id: string;
  /** Absolute path of the worktree whose changes are shown. */
  readonly worktreePath: string;
  readonly base?: string;
}

export type PaneNode = TerminalPaneNode | AgentPaneNode | DiffPaneNode;

export function isAgentPane(p: PaneNode): p is AgentPaneNode {
  return p.kind === 'agent';
}

export function isDiffPane(p: PaneNode): p is DiffPaneNode {
  return p.kind === 'diff';
}

export function isTerminalPane(p: PaneNode): p is TerminalPaneNode {
  return p.kind === undefined || p.kind === 'terminal';
}

/** Session of a terminal pane; undefined for other panes and panes without a session yet. */
export function paneSessionId(p: PaneNode): string | undefined {
  return isTerminalPane(p) ? p.sessionId : undefined;
}

export interface SplitNode {
  readonly type: 'split';
  readonly id: string;
  readonly direction: SplitDirection;
  /** Share of the first child, in (0, 1). */
  readonly ratio: number;
  readonly first: LayoutNode;
  readonly second: LayoutNode;
}

export type LayoutNode = PaneNode | SplitNode;

export interface TabState {
  readonly id: string;
  readonly root: LayoutNode;
  readonly focusedPaneId: string;
}

export interface LayoutState {
  readonly tabs: readonly TabState[];
  readonly activeTabId: string | null;
}

/** Version of the single-tab-list layout documents written before per-workspace layouts. */
export const LAYOUT_VERSION = 1;
export const MIN_RATIO = 0.05;

export type IdGen = () => string;

export const defaultIdGen: IdGen = () => crypto.randomUUID();

export const EMPTY_LAYOUT: LayoutState = { tabs: [], activeTabId: null };

// ---------------------------------------------------------------------------------------------
// Tree operations

/** Panes in reading order (left-to-right, top-to-bottom). */
export function panesOf(node: LayoutNode): PaneNode[] {
  return node.type === 'pane' ? [node] : [...panesOf(node.first), ...panesOf(node.second)];
}

/** First pane in reading order (a tree always has at least one). */
export function firstPaneId(node: LayoutNode): string {
  return node.type === 'pane' ? node.id : firstPaneId(node.first);
}

export function findPane(node: LayoutNode, paneId: string): PaneNode | null {
  return panesOf(node).find((p) => p.id === paneId) ?? null;
}

function mapPane(node: LayoutNode, paneId: string, fn: (p: PaneNode) => LayoutNode): LayoutNode {
  if (node.type === 'pane') return node.id === paneId ? fn(node) : node;
  const first = mapPane(node.first, paneId, fn);
  const second = mapPane(node.second, paneId, fn);
  return first === node.first && second === node.second ? node : { ...node, first, second };
}

/** Replaces pane `paneId` by a split holding it and `newPane` (second). */
export function splitPane(
  node: LayoutNode,
  paneId: string,
  direction: SplitDirection,
  newPane: PaneNode,
  splitId: string,
): LayoutNode {
  return mapPane(node, paneId, (p) => ({
    type: 'split',
    id: splitId,
    direction,
    ratio: 0.5,
    first: p,
    second: newPane,
  }));
}

/** Removes a pane; its sibling takes the parent's place. Null when the last pane goes. */
export function removePane(node: LayoutNode, paneId: string): LayoutNode | null {
  if (node.type === 'pane') return node.id === paneId ? null : node;
  const first = removePane(node.first, paneId);
  const second = removePane(node.second, paneId);
  if (first === null) return second;
  if (second === null) return first;
  return first === node.first && second === node.second ? node : { ...node, first, second };
}

export function setPaneSession(
  node: LayoutNode,
  paneId: string,
  sessionId: string | undefined,
): LayoutNode {
  return mapPane(node, paneId, (p) => {
    if (!isTerminalPane(p)) return p;
    return sessionId === undefined ? { type: 'pane', id: p.id } : { ...p, sessionId };
  });
}

export function setRatio(node: LayoutNode, splitId: string, ratio: number): LayoutNode {
  if (node.type === 'pane') return node;
  const r = Math.min(1 - MIN_RATIO, Math.max(MIN_RATIO, ratio));
  if (node.id === splitId) return node.ratio === r ? node : { ...node, ratio: r };
  const first = setRatio(node.first, splitId, ratio);
  const second = setRatio(node.second, splitId, ratio);
  return first === node.first && second === node.second ? node : { ...node, first, second };
}

/** The pane `delta` steps away from `paneId` in reading order, wrapping around. */
export function adjacentPane(node: LayoutNode, paneId: string, delta: number): string {
  const panes = panesOf(node);
  const i = panes.findIndex((p) => p.id === paneId);
  if (i < 0) return panes[0]?.id ?? paneId;
  const n = panes.length;
  return panes[(((i + delta) % n) + n) % n]?.id ?? paneId;
}

// ---------------------------------------------------------------------------------------------
// Layout (tabs) operations

export function activeTab(state: LayoutState): TabState | null {
  return state.tabs.find((t) => t.id === state.activeTabId) ?? null;
}

function replaceTab(state: LayoutState, tab: TabState): LayoutState {
  return { ...state, tabs: state.tabs.map((t) => (t.id === tab.id ? tab : t)) };
}

export function addTab(state: LayoutState, ids: IdGen = defaultIdGen): LayoutState {
  return addTabWith(state, { type: 'pane', id: ids() }, ids);
}

/** Opens a new tab holding `pane` after the active one and activates it. */
export function addTabWith(state: LayoutState, pane: PaneNode, ids: IdGen): LayoutState {
  const tab: TabState = { id: ids(), root: pane, focusedPaneId: pane.id };
  const i = state.tabs.findIndex((t) => t.id === state.activeTabId);
  const tabs = [...state.tabs];
  tabs.splice(i < 0 ? tabs.length : i + 1, 0, tab);
  return { tabs, activeTabId: tab.id };
}

/** Closes a tab. Returns the new state and the panes that were in it. */
export function closeTab(
  state: LayoutState,
  tabId: string,
): { state: LayoutState; closed: PaneNode[] } {
  const i = state.tabs.findIndex((t) => t.id === tabId);
  const tab = state.tabs[i];
  if (tab === undefined) return { state, closed: [] };
  const tabs = state.tabs.filter((t) => t.id !== tabId);
  let activeTabId = state.activeTabId;
  if (activeTabId === tabId) activeTabId = (tabs[Math.min(i, tabs.length - 1)] ?? null)?.id ?? null;
  return { state: { tabs, activeTabId }, closed: panesOf(tab.root) };
}

/** Splits the active tab's focused pane; the new pane gets focus. */
export function splitFocused(
  state: LayoutState,
  direction: SplitDirection,
  ids: IdGen = defaultIdGen,
): LayoutState {
  const tab = activeTab(state);
  if (tab === null) return state;
  const pane: PaneNode = { type: 'pane', id: ids() };
  const root = splitPane(tab.root, tab.focusedPaneId, direction, pane, ids());
  return replaceTab(state, { ...tab, root, focusedPaneId: pane.id });
}

/**
 * Closes a pane in whichever tab holds it. Closing a tab's last pane closes the tab. Returns the
 * removed pane, if any.
 */
export function closePane(
  state: LayoutState,
  paneId: string,
): { state: LayoutState; closed: PaneNode[] } {
  const tab = state.tabs.find((t) => findPane(t.root, paneId) !== null);
  if (tab === undefined) return { state, closed: [] };
  const pane = findPane(tab.root, paneId);
  const root = removePane(tab.root, paneId);
  if (root === null) return closeTab(state, tab.id);
  const focusedPaneId =
    tab.focusedPaneId === paneId ? adjacentPane(tab.root, paneId, -1) : tab.focusedPaneId;
  const next = replaceTab(state, {
    ...tab,
    root,
    focusedPaneId: findPane(root, focusedPaneId) !== null ? focusedPaneId : firstPaneId(root),
  });
  return { state: next, closed: pane === null ? [] : [pane] };
}

export function focusPane(state: LayoutState, paneId: string): LayoutState {
  const tab = state.tabs.find((t) => findPane(t.root, paneId) !== null);
  if (tab === undefined) return state;
  if (tab.focusedPaneId === paneId && state.activeTabId === tab.id) return state;
  return { ...replaceTab(state, { ...tab, focusedPaneId: paneId }), activeTabId: tab.id };
}

export function focusAdjacentPane(state: LayoutState, delta: number): LayoutState {
  const tab = activeTab(state);
  if (tab === null) return state;
  return focusPane(state, adjacentPane(tab.root, tab.focusedPaneId, delta));
}

export function cycleTab(state: LayoutState, delta: number): LayoutState {
  const n = state.tabs.length;
  if (n === 0) return state;
  const i = Math.max(
    0,
    state.tabs.findIndex((t) => t.id === state.activeTabId),
  );
  const next = state.tabs[(((i + delta) % n) + n) % n];
  return next === undefined ? state : { ...state, activeTabId: next.id };
}

export function updateTabRoot(
  state: LayoutState,
  tabId: string,
  fn: (root: LayoutNode) => LayoutNode,
): LayoutState {
  const tab = state.tabs.find((t) => t.id === tabId);
  if (tab === undefined) return state;
  const root = fn(tab.root);
  return root === tab.root ? state : replaceTab(state, { ...tab, root });
}

/** The first pane (in tab order) showing `agentId`, if any. */
export function findAgentPane(state: LayoutState, agentId: string): AgentPaneNode | null {
  for (const tab of state.tabs) {
    for (const p of panesOf(tab.root)) {
      if (isAgentPane(p) && p.agentId === agentId) return p;
    }
  }
  return null;
}

/**
 * Shows an agent's detail pane: focuses the pane already showing it, else opens it in a new tab
 * (`where: 'tab'`) or next to the focused pane (`'right'` / `'down'`).
 */
export function openAgentPane(
  state: LayoutState,
  agentId: string,
  where: 'tab' | SplitDirection = 'tab',
  ids: IdGen = defaultIdGen,
): LayoutState {
  const existing = findAgentPane(state, agentId);
  if (existing !== null) return focusPane(state, existing.id);
  const pane: AgentPaneNode = { type: 'pane', kind: 'agent', id: ids(), agentId };
  const tab = activeTab(state);
  if (where === 'tab' || tab === null) return addTabWith(state, pane, ids);
  const root = splitPane(tab.root, tab.focusedPaneId, where, pane, ids());
  return replaceTab(state, { ...tab, root, focusedPaneId: pane.id });
}

export type DropEdge = 'left' | 'right' | 'top' | 'bottom';

/**
 * Drags tab `tabId` onto an edge of pane `paneId` (in another tab): the tab's whole split tree
 * becomes a new split beside that pane and the tab disappears. The moved tab's focused pane gets
 * focus and the target tab becomes active. Dropping a tab on itself, or onto unknown ids, is a
 * no-op (same state object).
 */
export function moveTabToPane(
  state: LayoutState,
  tabId: string,
  paneId: string,
  edge: DropEdge,
  ids: IdGen = defaultIdGen,
): LayoutState {
  const source = state.tabs.find((t) => t.id === tabId);
  const target = state.tabs.find((t) => findPane(t.root, paneId) !== null);
  if (source === undefined || target === undefined || source.id === target.id) return state;
  const direction: SplitDirection = edge === 'left' || edge === 'right' ? 'row' : 'column';
  const moved = edge === 'left' || edge === 'top' ? 'first' : 'second';
  const splitId = ids();
  const root = mapPane(target.root, paneId, (p) => ({
    type: 'split',
    id: splitId,
    direction,
    ratio: 0.5,
    first: moved === 'first' ? source.root : p,
    second: moved === 'first' ? p : source.root,
  }));
  const tabs = state.tabs
    .filter((t) => t.id !== source.id)
    .map((t) => (t.id === target.id ? { ...t, root, focusedPaneId: source.focusedPaneId } : t));
  return { tabs, activeTabId: target.id };
}

/** Sets the session of a pane wherever it is. */
export function assignSession(
  state: LayoutState,
  paneId: string,
  sessionId: string | undefined,
): LayoutState {
  const tab = state.tabs.find((t) => findPane(t.root, paneId) !== null);
  if (tab === undefined) return state;
  return updateTabRoot(state, tab.id, (root) => setPaneSession(root, paneId, sessionId));
}

/** Drops session ids the daemon no longer knows; those panes start fresh shells. */
export function reconcileSessions(state: LayoutState, live: ReadonlySet<string>): LayoutState {
  let next = state;
  for (const tab of state.tabs) {
    for (const p of panesOf(tab.root)) {
      const sessionId = paneSessionId(p);
      if (sessionId !== undefined && !live.has(sessionId)) {
        next = assignSession(next, p.id, undefined);
      }
    }
  }
  return next;
}

// ---------------------------------------------------------------------------------------------
// Serialization

export interface SerializedLayout {
  version: typeof LAYOUT_VERSION;
  tabs: TabState[];
  activeTabId: string | null;
}

export function serializeLayout(state: LayoutState): SerializedLayout {
  return {
    version: LAYOUT_VERSION,
    tabs: state.tabs.map((t) => ({ ...t })),
    activeTabId: state.activeTabId,
  };
}

export function isRecord(v: unknown): v is Record<string, unknown> {
  return typeof v === 'object' && v !== null && !Array.isArray(v);
}

function parseNode(v: unknown, seen: Set<string>, depth: number): LayoutNode | null {
  if (!isRecord(v) || depth > 32) return null;
  const id = v['id'];
  if (typeof id !== 'string' || id === '' || seen.has(id)) return null;
  seen.add(id);
  if (v['type'] === 'pane') {
    if (v['kind'] === 'agent') {
      const agentId = v['agentId'];
      return typeof agentId === 'string' && agentId !== ''
        ? { type: 'pane', kind: 'agent', id, agentId }
        : null;
    }
    if (v['kind'] === 'diff') {
      const worktreePath = v['worktreePath'];
      const base = v['base'];
      if (typeof worktreePath !== 'string' || worktreePath === '') return null;
      if (base === undefined) return { type: 'pane', kind: 'diff', id, worktreePath };
      return typeof base === 'string' && base !== ''
        ? { type: 'pane', kind: 'diff', id, worktreePath, base }
        : null;
    }
    if (v['kind'] !== undefined && v['kind'] !== 'terminal') return null;
    const sessionId = v['sessionId'];
    if (sessionId === undefined) return { type: 'pane', id };
    return typeof sessionId === 'string' ? { type: 'pane', id, sessionId } : null;
  }
  if (v['type'] !== 'split') return null;
  const direction = v['direction'];
  const ratio = v['ratio'];
  if (direction !== 'row' && direction !== 'column') return null;
  if (typeof ratio !== 'number' || !(ratio > 0 && ratio < 1)) return null;
  const first = parseNode(v['first'], seen, depth + 1);
  const second = parseNode(v['second'], seen, depth + 1);
  if (first === null || second === null) return null;
  return { type: 'split', id, direction, ratio, first, second };
}

/**
 * Parses a stored tab list. `seen` collects tab, pane and split ids so they stay unique across a
 * whole document (pane ids key the terminal registry). Malformed input yields null.
 */
export function parseTabs(
  tabsValue: unknown,
  active: unknown,
  seen: Set<string>,
): LayoutState | null {
  if (!Array.isArray(tabsValue)) return null;
  const tabs: TabState[] = [];
  for (const t of tabsValue as unknown[]) {
    if (!isRecord(t) || typeof t['id'] !== 'string' || t['id'] === '' || seen.has(t['id']))
      return null;
    seen.add(t['id']);
    const root = parseNode(t['root'], seen, 0);
    if (root === null) return null;
    const focused = t['focusedPaneId'];
    const focusedPaneId =
      typeof focused === 'string' && findPane(root, focused) !== null ? focused : firstPaneId(root);
    tabs.push({ id: t['id'], root, focusedPaneId });
  }
  const activeTabId =
    typeof active === 'string' && tabs.some((t) => t.id === active)
      ? active
      : (tabs[0]?.id ?? null);
  return { tabs, activeTabId };
}

/** Parses a version 1 layout document. Anything malformed or from another version yields null. */
export function parseLayout(v: unknown): LayoutState | null {
  if (!isRecord(v) || v['version'] !== LAYOUT_VERSION) return null;
  return parseTabs(v['tabs'], v['activeTabId'], new Set());
}
