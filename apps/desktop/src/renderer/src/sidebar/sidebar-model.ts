// View model of the sidebar: projects -> worktrees -> agents, the Shells section and the agents
// whose workspace the sidebar does not know ("Other"). Pure, so grouping, filtering and unread
// state are unit-tested without rendering.
import type {
  AgentInfo,
  AgentStatus,
  Project,
  WorktreeEntry,
  WorktreeState,
} from '@forge/protocol';
import { worktreeKey, worktreePathOf, type WorkspaceKey } from '../layout/workspaces';
import type { Unread } from '../store/workspace';

export interface AgentNode {
  readonly id: string;
  readonly name: string;
  readonly status: AgentStatus;
  readonly activity: string | undefined;
}

export interface WorktreeNode {
  readonly path: string;
  readonly key: WorkspaceKey;
  /** Branch, else short sha, else directory name. */
  readonly label: string;
  readonly isMain: boolean;
  readonly managed: boolean;
  readonly state: WorktreeState;
  readonly error: string | undefined;
  /** Modified + untracked files; null when unknown. */
  readonly changed: number | null;
  readonly agents: readonly AgentNode[];
  readonly unread: boolean;
  readonly active: boolean;
}

export interface ProjectNode {
  readonly path: string;
  readonly name: string;
  readonly expanded: boolean;
  readonly worktrees: readonly WorktreeNode[];
  readonly agentCount: number;
  readonly unread: boolean;
  readonly active: boolean;
}

export interface SidebarModel {
  readonly projects: readonly ProjectNode[];
  /** Agents whose workspace is no worktree of any project. */
  readonly other: readonly AgentNode[];
  readonly shellsActive: boolean;
  readonly filtering: boolean;
  /** Nothing to show (no projects at all, or the filter matches nothing). */
  readonly empty: boolean;
}

export interface SidebarInput {
  readonly projects: readonly Project[];
  readonly worktrees: Readonly<Record<string, WorktreeEntry>>;
  readonly agents: Readonly<Record<string, AgentInfo>>;
  readonly unread: Unread;
  readonly collapsed: Readonly<Record<string, true>>;
  readonly filter: string;
  readonly active: WorkspaceKey;
}

function basename(path: string): string {
  const parts = path.split('/').filter((p) => p !== '');
  return parts.at(-1) ?? path;
}

/** Display name of a worktree. */
export function worktreeLabel(w: Pick<WorktreeEntry, 'branch' | 'head' | 'path'>): string {
  return w.branch ?? w.head ?? basename(w.path);
}

function agentNode(a: AgentInfo): AgentNode {
  return { id: a.id, name: a.name, status: a.status, activity: a.activity };
}

function byName(a: AgentNode, b: AgentNode): number {
  return a.name.localeCompare(b.name) || a.id.localeCompare(b.id);
}

function matches(text: string, needle: string): boolean {
  return text.toLowerCase().includes(needle);
}

export function buildSidebarModel(input: SidebarInput): SidebarModel {
  const needle = input.filter.trim().toLowerCase();
  const filtering = needle !== '';
  const activePath = worktreePathOf(input.active);

  const agentsByPath = new Map<string, AgentNode[]>();
  const other: AgentNode[] = [];
  for (const a of Object.values(input.agents)) {
    const path = a.workspace;
    if (path !== undefined && input.worktrees[path] !== undefined) {
      const list = agentsByPath.get(path) ?? [];
      list.push(agentNode(a));
      agentsByPath.set(path, list);
    } else {
      other.push(agentNode(a));
    }
  }

  const projects: ProjectNode[] = [];
  for (const p of input.projects) {
    const projectHit = filtering && matches(p.name, needle);
    const entries = Object.values(input.worktrees)
      .filter((w) => w.project === p.path)
      .sort((a, b) => Number(b.isMain) - Number(a.isMain) || a.path.localeCompare(b.path));
    const nodes: WorktreeNode[] = [];
    for (const w of entries) {
      const label = worktreeLabel(w);
      const agents = (agentsByPath.get(w.path) ?? []).sort(byName);
      const hit =
        !filtering ||
        projectHit ||
        matches(label, needle) ||
        matches(basename(w.path), needle) ||
        agents.some((a) => matches(a.name, needle));
      if (!hit) continue;
      nodes.push({
        path: w.path,
        key: worktreeKey(w.path),
        label,
        isMain: w.isMain,
        managed: w.managed,
        state: w.state,
        error: w.error,
        changed: w.changedFiles ?? null,
        agents,
        unread: input.unread[w.path] === true,
        active: w.path === activePath,
      });
    }
    if (filtering && !projectHit && nodes.length === 0) continue;
    projects.push({
      path: p.path,
      name: p.name,
      // A filter opens every project it matches in.
      expanded: filtering || input.collapsed[p.path] !== true,
      worktrees: nodes,
      agentCount: nodes.reduce((n, w) => n + w.agents.length, 0),
      unread: nodes.some((w) => w.unread),
      active: nodes.some((w) => w.active),
    });
  }

  const otherShown = (filtering ? other.filter((a) => matches(a.name, needle)) : other).sort(
    byName,
  );
  return {
    projects,
    other: otherShown,
    shellsActive: input.active === 'shells',
    filtering,
    empty: projects.length === 0 && otherShown.length === 0,
  };
}

/** Rows in display order (what arrow keys walk through). */
export type RowId =
  | { readonly kind: 'project'; readonly path: string }
  | { readonly kind: 'worktree'; readonly path: string }
  | { readonly kind: 'agent'; readonly id: string }
  | { readonly kind: 'shells' };

export function visibleRows(m: SidebarModel): RowId[] {
  const rows: RowId[] = [];
  for (const p of m.projects) {
    rows.push({ kind: 'project', path: p.path });
    if (!p.expanded) continue;
    for (const w of p.worktrees) {
      rows.push({ kind: 'worktree', path: w.path });
      for (const a of w.agents) rows.push({ kind: 'agent', id: a.id });
    }
  }
  rows.push({ kind: 'shells' });
  for (const a of m.other) rows.push({ kind: 'agent', id: a.id });
  return rows;
}
