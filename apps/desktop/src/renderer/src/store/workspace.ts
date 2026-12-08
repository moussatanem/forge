// Mirror of the daemon's projects and worktrees (D-045), plus the sidebar's UI-only state
// (filter, collapsed projects, unread marks). All transitions are pure functions over
// `WorkspaceData`; the zustand store only holds the result. Side effects live in
// sidebar/controller.ts.
import type { AgentInfo, Event as DaemonEvent, Project, WorktreeEntry } from '@forge/protocol';
import { create } from 'zustand';
import { SHELLS, worktreeKey, type WorkspaceKey } from '../layout/workspaces';

export interface WorkspaceData {
  /** Projects in the order the daemon lists them. */
  readonly projects: readonly Project[];
  /** Worktrees by canonical path. */
  readonly worktrees: Readonly<Record<string, WorktreeEntry>>;
  /** True once the first project and worktree lists arrived. */
  readonly loaded: boolean;
}

export const EMPTY_WORKSPACE: WorkspaceData = { projects: [], worktrees: {}, loaded: false };

function omit<T>(rec: Readonly<Record<string, T>>, key: string): Record<string, T> {
  return Object.fromEntries(Object.entries(rec).filter(([k]) => k !== key));
}

function upsertProject(list: readonly Project[], p: Project): readonly Project[] {
  const i = list.findIndex((x) => x.path === p.path);
  if (i < 0) return [...list, p];
  return list.map((x, j) => (j === i ? p : x));
}

/** Replaces the project list (the worktree map is untouched). */
export function loadProjects(d: WorkspaceData, list: readonly Project[]): WorkspaceData {
  return { ...d, projects: [...list] };
}

/**
 * Applies a `worktrees.list` result. `scope` is the project the list was asked for (null: all
 * projects): entries of that scope the daemon no longer lists are dropped. Without `withStatus`
 * the reply has no `changedFiles`, so the counts already known are kept.
 */
export function applyWorktreeList(
  d: WorkspaceData,
  list: readonly WorktreeEntry[],
  scope: string | null,
  withStatus: boolean,
): WorkspaceData {
  const worktrees: Record<string, WorktreeEntry> = Object.fromEntries(
    Object.entries(d.worktrees).filter(([, w]) => scope !== null && w.project !== scope),
  );
  for (const w of list) {
    const before = d.worktrees[w.path];
    worktrees[w.path] =
      !withStatus && w.changedFiles === undefined && before?.changedFiles !== undefined
        ? { ...w, changedFiles: before.changedFiles }
        : w;
  }
  return { ...d, worktrees, loaded: true };
}

/** Merges status counts from a status-only refresh: other fields of known entries are kept. */
export function mergeStatus(d: WorkspaceData, list: readonly WorktreeEntry[]): WorkspaceData {
  let worktrees = d.worktrees;
  for (const w of list) {
    const cur = worktrees[w.path];
    if (cur === undefined || cur.changedFiles === w.changedFiles) continue;
    const next: WorktreeEntry = { ...cur };
    if (w.changedFiles === undefined) delete next.changedFiles;
    else next.changedFiles = w.changedFiles;
    worktrees = { ...worktrees, [w.path]: next };
  }
  return worktrees === d.worktrees ? d : { ...d, worktrees };
}

/** Puts one worktree entry in place (a create reply, an event). */
export function upsertWorktree(d: WorkspaceData, w: WorktreeEntry): WorkspaceData {
  const before = d.worktrees[w.path];
  const next =
    w.changedFiles === undefined && before?.changedFiles !== undefined
      ? { ...w, changedFiles: before.changedFiles }
      : w;
  return { ...d, worktrees: { ...d.worktrees, [w.path]: next } };
}

/** Folds one daemon event; events about anything else leave `d` as is. */
export function reduceWorkspaceEvent(d: WorkspaceData, e: DaemonEvent): WorkspaceData {
  switch (e.kind) {
    case 'projectAdded':
      return { ...d, projects: upsertProject(d.projects, e.project) };
    case 'projectRemoved':
      return {
        ...d,
        projects: d.projects.filter((p) => p.path !== e.path),
        worktrees: Object.fromEntries(
          Object.entries(d.worktrees).filter(([, w]) => w.project !== e.path),
        ),
      };
    case 'worktreeAdded':
    case 'worktreeUpdated':
      return upsertWorktree(d, e.worktree);
    case 'worktreeRemoved':
      return d.worktrees[e.path] === undefined ? d : { ...d, worktrees: omit(d.worktrees, e.path) };
    default:
      return d;
  }
}

/** True for the events `reduceWorkspaceEvent` folds. */
export function isWorkspaceEvent(e: DaemonEvent): boolean {
  return (
    e.kind === 'projectAdded' ||
    e.kind === 'projectRemoved' ||
    e.kind === 'worktreeAdded' ||
    e.kind === 'worktreeUpdated' ||
    e.kind === 'worktreeRemoved'
  );
}

// ---------------------------------------------------------------------------------------------
// Placement: which workspace an agent belongs to

/**
 * Workspace an agent's tab lives in: its worktree when the sidebar knows that worktree, else
 * `shells` (agents in a plain folder, or in a repository that is not a project).
 */
export function agentWorkspaceKey(
  info: Pick<AgentInfo, 'workspace'>,
  worktrees: Readonly<Record<string, WorktreeEntry>>,
): WorkspaceKey {
  const path = info.workspace;
  return path !== undefined && worktrees[path] !== undefined ? worktreeKey(path) : SHELLS;
}

// ---------------------------------------------------------------------------------------------
// Unread marks (UI only, never sent to the daemon)

export type Unread = Readonly<Record<string, true>>;

/** Marks `path` unread unless it is the workspace on screen. Returns `unread` itself if no change. */
export function markUnread(unread: Unread, path: string | null, activePath: string | null): Unread {
  if (path === null || path === activePath || unread[path] === true) return unread;
  return { ...unread, [path]: true };
}

/** Clears the mark of `path`. Returns `unread` itself if it was not set. */
export function clearUnread(unread: Unread, path: string | null): Unread {
  if (path === null || unread[path] !== true) return unread;
  return omit(unread, path);
}

/** Drops marks of worktrees that no longer exist. */
export function pruneUnread(unread: Unread, worktrees: Readonly<Record<string, unknown>>): Unread {
  const keep = Object.keys(unread).filter((p) => worktrees[p] !== undefined);
  return keep.length === Object.keys(unread).length
    ? unread
    : Object.fromEntries(keep.map((p) => [p, true as const]));
}

/**
 * Workspace path an agent event is about, when it is activity worth a mark (new output, status
 * change, a new approval or question, a new agent); null for anything else.
 */
export function unreadPathOf(
  e: DaemonEvent,
  agents: Readonly<Record<string, AgentInfo>>,
): string | null {
  switch (e.kind) {
    case 'agentCreated':
      return e.info.workspace ?? null;
    case 'agentUpdate':
    case 'agentStatusChanged':
      return agents[e.id]?.workspace ?? null;
    case 'inboxItemAdded':
      return agents[e.item.agentId]?.workspace ?? null;
    default:
      return null;
  }
}

// ---------------------------------------------------------------------------------------------
// Store

/** What the composer opens with. */
export interface ComposerTarget {
  /** Project preselected, when known. */
  readonly project?: string;
}

/** A confirmation the user must answer (forced worktree removal, forgetting a project). */
export interface Confirmation {
  readonly title: string;
  readonly body: string;
  readonly details?: readonly string[];
  readonly confirmLabel: string;
  readonly run: () => Promise<void>;
}

interface WorkspaceStore extends WorkspaceData {
  readonly unread: Unread;
  /** Projects the user collapsed in the sidebar (expanded by default). */
  readonly collapsed: Readonly<Record<string, true>>;
  readonly filter: string;
  readonly sidebarOpen: boolean;
  /** Last sidebar action error (add project, remove, ...), shown at the top of the sidebar. */
  readonly sidebarError: string | null;
  readonly composerTarget: ComposerTarget;
  readonly confirmation: Confirmation | null;
  /** Right panel of agent tabs: null follows the view (open in Activity, closed in Terminal). */
  readonly rightPanelOpen: boolean | null;
  apply(fn: (d: WorkspaceData) => WorkspaceData): void;
  setUnread(fn: (u: Unread) => Unread): void;
  toggleCollapsed(project: string): void;
  setFilter(text: string): void;
  setSidebarOpen(open: boolean): void;
  setSidebarError(text: string | null): void;
  setComposerTarget(t: ComposerTarget): void;
  setConfirmation(c: Confirmation | null): void;
  setRightPanelOpen(open: boolean | null): void;
}

function dataOf(s: WorkspaceStore): WorkspaceData {
  return { projects: s.projects, worktrees: s.worktrees, loaded: s.loaded };
}

export const useWorkspace = create<WorkspaceStore>()((set, get) => ({
  ...EMPTY_WORKSPACE,
  unread: {},
  collapsed: {},
  filter: '',
  sidebarOpen: true,
  sidebarError: null,
  composerTarget: {},
  confirmation: null,
  rightPanelOpen: null,
  apply: (fn) => {
    const before = dataOf(get());
    const after = fn(before);
    if (after !== before) set(after);
  },
  setUnread: (fn) => {
    set((s) => {
      const unread = fn(s.unread);
      return unread === s.unread ? s : { unread };
    });
  },
  toggleCollapsed: (project) => {
    set((s) => ({
      collapsed:
        s.collapsed[project] === true
          ? omit(s.collapsed, project)
          : { ...s.collapsed, [project]: true },
    }));
  },
  setFilter: (filter) => {
    set({ filter });
  },
  setSidebarOpen: (sidebarOpen) => {
    set({ sidebarOpen });
  },
  setSidebarError: (sidebarError) => {
    set({ sidebarError });
  },
  setComposerTarget: (composerTarget) => {
    set({ composerTarget });
  },
  setConfirmation: (confirmation) => {
    set({ confirmation });
  },
  setRightPanelOpen: (rightPanelOpen) => {
    set({ rightPanelOpen });
  },
}));
