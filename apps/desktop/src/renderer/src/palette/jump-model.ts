// View model of the jump palette: every project, worktree, agent and tab across all workspaces as
// one searchable list, plus what selecting an entry does. Pure, so ranking and selection are
// unit-tested without rendering; the component only wires in the real stores and controllers.
import type { AgentInfo, Project, SessionInfo, WorktreeEntry } from '@forge/protocol';
import { worktreeLabel } from '../sidebar/sidebar-model';
import {
  workspaceKeys,
  worktreeKey,
  worktreePathOf,
  type WorkspaceKey,
  type WorkspacesState,
} from '../layout/workspaces';
import { findPane, isAgentPane, isDiffPane, paneSessionId, type TabState } from '../layout/tree';

export type JumpKind = 'project' | 'worktree' | 'agent' | 'tab';

export type JumpTarget =
  | { readonly kind: 'project'; readonly workspace: WorkspaceKey }
  | { readonly kind: 'worktree'; readonly workspace: WorkspaceKey }
  | { readonly kind: 'agent'; readonly agentId: string }
  | { readonly kind: 'tab'; readonly workspace: WorkspaceKey; readonly tabId: string };

export interface JumpItem {
  readonly id: string;
  readonly kind: JumpKind;
  readonly title: string;
  /** Secondary text (where the entry lives); also searched, with lower weight. */
  readonly subtitle: string;
  readonly target: JumpTarget;
}

export interface JumpInput {
  readonly projects: readonly Project[];
  readonly worktrees: Readonly<Record<string, WorktreeEntry>>;
  readonly agents: Readonly<Record<string, AgentInfo>>;
  readonly sessions: Readonly<Record<string, SessionInfo>>;
  readonly workspaces: WorkspacesState;
}

function basename(path: string): string {
  return (
    path
      .split('/')
      .filter((p) => p !== '')
      .at(-1) ?? path
  );
}

function workspaceLabel(
  key: WorkspaceKey,
  worktrees: Readonly<Record<string, WorktreeEntry>>,
): string {
  const path = worktreePathOf(key);
  if (path === null) return 'Shells';
  const w = worktrees[path];
  return w === undefined ? basename(path) : worktreeLabel(w);
}

function tabTitle(tab: TabState, input: JumpInput): string {
  const pane = findPane(tab.root, tab.focusedPaneId);
  if (pane === null) return 'Terminal';
  if (isAgentPane(pane)) return input.agents[pane.agentId]?.name ?? 'Agent';
  if (isDiffPane(pane)) return 'Diff';
  const sid = paneSessionId(pane);
  return (sid !== undefined ? input.sessions[sid]?.title : undefined) ?? 'Terminal';
}

/** All jump entries, in a stable order: projects, worktrees, agents, tabs. */
export function buildJumpItems(input: JumpInput): JumpItem[] {
  const items: JumpItem[] = [];
  const worktrees = Object.values(input.worktrees);

  for (const p of input.projects) {
    const main = worktrees.find((w) => w.project === p.path && w.isMain);
    const path = main?.path ?? (input.worktrees[p.path] !== undefined ? p.path : null);
    if (path === null) continue;
    items.push({
      id: `project:${p.path}`,
      kind: 'project',
      title: p.name,
      subtitle: p.path,
      target: { kind: 'project', workspace: worktreeKey(path) },
    });
  }

  const projectName = (path: string): string =>
    input.projects.find((p) => p.path === path)?.name ?? basename(path);
  for (const w of worktrees.sort((a, b) => a.path.localeCompare(b.path))) {
    items.push({
      id: `worktree:${w.path}`,
      kind: 'worktree',
      title: worktreeLabel(w),
      subtitle: projectName(w.project),
      target: { kind: 'worktree', workspace: worktreeKey(w.path) },
    });
  }

  const agents = Object.values(input.agents).sort(
    (a, b) => a.name.localeCompare(b.name) || a.id.localeCompare(b.id),
  );
  for (const a of agents) {
    const w = a.workspace !== undefined ? input.worktrees[a.workspace] : undefined;
    items.push({
      id: `agent:${a.id}`,
      kind: 'agent',
      title: a.name,
      subtitle: w === undefined ? 'Shells' : `${projectName(w.project)} / ${worktreeLabel(w)}`,
      target: { kind: 'agent', agentId: a.id },
    });
  }

  for (const key of workspaceKeys(input.workspaces)) {
    const layout = input.workspaces.workspaces[key];
    if (layout === undefined) continue;
    for (const tab of layout.tabs) {
      items.push({
        id: `tab:${tab.id}`,
        kind: 'tab',
        title: tabTitle(tab, input),
        subtitle: workspaceLabel(key, input.worktrees),
        target: { kind: 'tab', workspace: key, tabId: tab.id },
      });
    }
  }
  return items;
}

/**
 * Fuzzy score of `text` for `query` (both lowercased by the caller); null when the query's
 * characters do not appear in order. Higher is better: prefix and word-start matches and
 * consecutive runs win, a plain substring beats a scattered match.
 */
export function fuzzyScore(text: string, query: string): number | null {
  if (query === '') return 0;
  const at = text.indexOf(query);
  if (at >= 0) {
    const wordStart = at === 0 || /[\s/\-_.:]/.test(text.charAt(at - 1));
    return 1000 - at + (at === 0 ? 200 : 0) + (wordStart ? 100 : 0) - (text.length - query.length);
  }
  let score = 0;
  let from = 0;
  let run = 0;
  for (const ch of query) {
    const i = text.indexOf(ch, from);
    if (i < 0) return null;
    run = i === from && from > 0 ? run + 1 : 0;
    score += 10 + run * 5 - Math.min(i - from, 10);
    from = i + 1;
  }
  return score;
}

const KIND_ORDER: Record<JumpKind, number> = { project: 0, worktree: 1, agent: 2, tab: 3 };

/** Entries matching `query`, best first; the empty query keeps the natural order. */
export function rankJumpItems(items: readonly JumpItem[], query: string): JumpItem[] {
  const q = query.trim().toLowerCase();
  if (q === '') return [...items];
  const scored: { item: JumpItem; score: number; index: number }[] = [];
  items.forEach((item, index) => {
    const title = fuzzyScore(item.title.toLowerCase(), q);
    const sub = fuzzyScore(item.subtitle.toLowerCase(), q);
    const score = title !== null ? title + 500 : sub;
    if (score !== null) scored.push({ item, score, index });
  });
  scored.sort(
    (a, b) =>
      b.score - a.score || KIND_ORDER[a.item.kind] - KIND_ORDER[b.item.kind] || a.index - b.index,
  );
  return scored.map((s) => s.item);
}

/** Side effects of selecting an entry, injected so the model is testable with a fake. */
export interface JumpActions {
  openWorkspace(key: WorkspaceKey): void;
  openAgentTab(agentId: string): void;
  /** Switches to `workspace` and activates the tab. */
  activateTab(workspace: WorkspaceKey, tabId: string): void;
}

export function selectJump(item: JumpItem, actions: JumpActions): void {
  const t = item.target;
  switch (t.kind) {
    case 'project':
    case 'worktree':
      actions.openWorkspace(t.workspace);
      return;
    case 'agent':
      actions.openAgentTab(t.agentId);
      return;
    case 'tab':
      actions.activateTab(t.workspace, t.tabId);
      return;
  }
}
