// Side effects of the workspace sidebar: loading and resyncing projects and worktrees, status
// refresh, unread marks, opening a worktree as the active workspace, adding and removing
// projects and worktrees. State transitions stay in the pure reducers of store/workspace.ts.
import {
  ErrorCode,
  type Event as DaemonEvent,
  type Topic,
  type WorktreeCreateParams,
  type WorktreeEntry,
} from '@forge/protocol';
import type { ForgeBridge } from '../../../shared/bridge';
import { errorText, gitErrorOf } from '../agents/errors';
import { placeAgent, placeDiff } from '../agents/placement';
import { call, DaemonError } from '../daemon';
import { addTab } from '../layout/tree';
import {
  layoutOf,
  SHELLS,
  worktreeKey,
  worktreePathOf,
  type WorkspaceKey,
} from '../layout/workspaces';
import { useAgents } from '../store/agents';
import { useLayout } from '../store/layout';
import {
  agentWorkspaceKey,
  applyWorktreeList,
  clearUnread,
  isWorkspaceEvent,
  loadProjects,
  markUnread,
  mergeStatus,
  pruneUnread,
  reduceWorkspaceEvent,
  unreadPathOf,
  upsertWorktree,
  useWorkspace,
} from '../store/workspace';
import { disposePaneTerminal } from '../terminal/registry';

let bridge: ForgeBridge | null = null;

/** Sets the bridge used by this controller (the app at startup, tests directly). */
export function configureWorkspace(b: ForgeBridge): void {
  bridge = b;
}

function need(): ForgeBridge {
  if (bridge === null) throw new Error('workspace controller not configured');
  return bridge;
}

// ---------------------------------------------------------------------------------------------
// Loading

/** Events that arrived while a full reload was in flight; replayed on top of its result. */
let buffered: DaemonEvent[] | null = null;
let reloading: Promise<void> | null = null;

/** Loads projects and worktrees (with change counts). Called on every handshake and resync. */
export function refreshWorkspace(): Promise<void> {
  if (reloading !== null) return reloading;
  buffered = [];
  const run = async (): Promise<void> => {
    try {
      const b = need();
      const [projects, worktrees] = await Promise.all([
        call('workspace.projects.list', {}, b),
        call('workspace.worktrees.list', { status: true }, b),
      ]);
      const later = buffered ?? [];
      useWorkspace.getState().apply((d) => {
        let next = applyWorktreeList(loadProjects(d, projects), worktrees, null, true);
        for (const e of later) next = reduceWorkspaceEvent(next, e);
        return next;
      });
      prune();
    } finally {
      buffered = null;
      reloading = null;
    }
  };
  reloading = run();
  return reloading;
}

/** The daemon dropped `workspace` events for this connection: reload. */
export async function resyncWorkspaceTopics(topics: readonly Topic[]): Promise<void> {
  if (topics.includes('workspace')) await refreshWorkspace();
}

function prune(): void {
  const { worktrees } = useWorkspace.getState();
  useWorkspace.getState().setUnread((u) => pruneUnread(u, worktrees));
}

// ---------------------------------------------------------------------------------------------
// Status refresh (changed-file counts)

let statusInFlight: Promise<void> | null = null;
let statusAgain = false;
let statusTimer: ReturnType<typeof setTimeout> | null = null;

/**
 * Refreshes change counts of the expanded projects (`worktrees.list {status: true}`). One refresh
 * runs at a time; asking during one schedules a single follow-up.
 */
export function refreshStatus(): Promise<void> {
  if (statusInFlight !== null) {
    statusAgain = true;
    return statusInFlight;
  }
  const run = async (): Promise<void> => {
    try {
      const { projects, collapsed } = useWorkspace.getState();
      const open = projects.filter((p) => collapsed[p.path] !== true);
      const lists = await Promise.all(
        open.map((p) =>
          call('workspace.worktrees.list', { project: p.path, status: true }, need()),
        ),
      );
      useWorkspace.getState().apply((d) => lists.reduce((acc, l) => mergeStatus(acc, l), d));
    } finally {
      statusInFlight = null;
      if (statusAgain) {
        statusAgain = false;
        void refreshStatus().catch(ignore);
      }
    }
  };
  statusInFlight = run();
  return statusInFlight;
}

function ignore(): void {
  // Status counts are best effort; the next trigger tries again.
}

export const STATUS_DEBOUNCE_MS = 400;

/** Refreshes counts soon; coalesces bursts of workspace and agent events. */
export function scheduleStatusRefresh(): void {
  if (statusTimer !== null) clearTimeout(statusTimer);
  statusTimer = setTimeout(() => {
    statusTimer = null;
    refreshStatus().catch(ignore);
  }, STATUS_DEBOUNCE_MS);
}

// ---------------------------------------------------------------------------------------------
// Events

function activePath(): string | null {
  return worktreePathOf(useLayout.getState().workspaces.active);
}

/** Forgets the workspaces of worktrees that no longer exist: closes their tabs and sessions. */
export function closeWorktreeWorkspaces(paths: readonly string[]): void {
  for (const path of paths) {
    const key = worktreeKey(path);
    if (useLayout.getState().workspaces.workspaces[key] === undefined) continue;
    for (const pane of useLayout.getState().closeWorkspace(key)) {
      disposePaneTerminal(pane.id, true);
    }
  }
  // The workspace on screen may have just gone; `shells` always keeps a tab.
  useLayout.getState().update((l) => (l.tabs.length === 0 ? addTab(l) : l));
}

/** Folds a daemon event into the workspace store, unread marks and layout. */
export function handleWorkspaceEvent(e: DaemonEvent): void {
  if (isWorkspaceEvent(e)) {
    buffered?.push(e);
    const before = useWorkspace.getState().worktrees;
    useWorkspace.getState().apply((d) => reduceWorkspaceEvent(d, e));
    if (e.kind === 'worktreeRemoved') closeWorktreeWorkspaces([e.path]);
    if (e.kind === 'projectRemoved') {
      closeWorktreeWorkspaces(
        Object.values(before)
          .filter((w) => w.project === e.path)
          .map((w) => w.path),
      );
    }
    prune();
    scheduleStatusRefresh();
    return;
  }
  const path = unreadPathOf(e, useAgents.getState().agents);
  if (path !== null) {
    const active = activePath();
    useWorkspace.getState().setUnread((u) => markUnread(u, path, active));
  }
  if (e.kind === 'agentStatusChanged' && (e.status === 'idle' || e.status === 'done')) {
    scheduleStatusRefresh();
  }
}

// ---------------------------------------------------------------------------------------------
// Opening workspaces

/** Makes `key` the active workspace; an empty one gets a terminal tab (cwd = its worktree). */
export function openWorkspace(key: WorkspaceKey): void {
  const layout = useLayout.getState();
  const path = worktreePathOf(key);
  if (path !== null) {
    // Only a worktree that exists can host a terminal.
    if (useWorkspace.getState().worktrees[path]?.state !== 'ready') return;
  }
  layout.switchWorkspace(key);
  if (layoutOf(useLayout.getState().workspaces, key).tabs.length === 0) {
    layout.updateWorkspace(key, (l) => addTab(l));
  }
  useWorkspace.getState().setUnread((u) => clearUnread(u, path));
}

export function openWorktree(path: string): void {
  openWorkspace(worktreeKey(path));
}

export function openShells(): void {
  openWorkspace(SHELLS);
}

/** Opens (or focuses) the diff tab of a worktree. */
export function openDiffTab(path: string): void {
  useLayout.getState().updateWorkspaces((ws) => placeDiff(ws, path));
}

/**
 * Opens an agent's tab in its workspace (focusing the tab when it already exists) and makes that
 * workspace the active one.
 */
export function openAgentTab(
  agentId: string,
  opts: {
    readonly where?: 'tab' | 'row' | 'column';
    readonly first?: boolean;
    /** Workspace to open in; default: the agent's own. */
    readonly workspace?: WorkspaceKey;
  } = {},
): void {
  const info = useAgents.getState().agents[agentId];
  const key =
    opts.workspace ??
    (info === undefined
      ? useLayout.getState().workspaces.active
      : agentWorkspaceKey(info, useWorkspace.getState().worktrees));
  useLayout.getState().updateWorkspaces((ws) =>
    placeAgent(ws, agentId, key, {
      ...(opts.where !== undefined ? { where: opts.where } : {}),
      ...(opts.first !== undefined ? { first: opts.first } : {}),
    }),
  );
  useWorkspace
    .getState()
    .setUnread((u) => clearUnread(u, worktreePathOf(useLayout.getState().workspaces.active)));
}

// Clears the unread mark of whichever workspace becomes active.
export function startWorkspaceSync(b: ForgeBridge): void {
  configureWorkspace(b);
  useLayout.subscribe((s, prev) => {
    if (s.workspaces.active === prev.workspaces.active) return;
    const path = worktreePathOf(s.workspaces.active);
    useWorkspace.getState().setUnread((u) => clearUnread(u, path));
  });
  window.addEventListener('focus', () => {
    refreshStatus().catch(ignore);
  });
  setInterval(() => {
    if (!document.hidden) refreshStatus().catch(ignore);
  }, STATUS_INTERVAL_MS);
}

export const STATUS_INTERVAL_MS = 10_000;

// ---------------------------------------------------------------------------------------------
// Projects

/** What adding a project ended in. */
export type AddProjectResult =
  | { readonly kind: 'added'; readonly path: string }
  | { readonly kind: 'cancelled' }
  | { readonly kind: 'notRepo'; readonly path: string };

/** Adds the repository containing `dir` as a project (detect first, so non-repos get a clear message). */
export async function addProjectAt(dir: string): Promise<AddProjectResult> {
  const b = need();
  const found = await call('workspace.detect', { path: dir }, b);
  if (!found.isRepo) return { kind: 'notRepo', path: found.path };
  const project = await call('workspace.projects.add', { path: found.root ?? found.path }, b);
  useWorkspace.getState().apply((d) => reduceWorkspaceEvent(d, { kind: 'projectAdded', project }));
  // Its worktrees come with a list (events for a fresh project are not guaranteed).
  const worktrees = await call(
    'workspace.worktrees.list',
    { project: project.path, status: true },
    b,
  );
  useWorkspace.getState().apply((d) => applyWorktreeList(d, worktrees, project.path, true));
  if (useWorkspace.getState().collapsed[project.path] === true) {
    useWorkspace.getState().toggleCollapsed(project.path);
  }
  return { kind: 'added', path: project.path };
}

/** Add project: folder picker, then `addProjectAt`. Errors land in the sidebar's notice. */
export async function addProjectFlow(): Promise<void> {
  const store = useWorkspace.getState();
  store.setSidebarError(null);
  try {
    const dir = await need().pickDirectory();
    if (dir === null) return;
    const r = await addProjectAt(dir);
    if (r.kind === 'notRepo') store.setSidebarError(`${r.path} is not inside a git repository.`);
  } catch (err) {
    store.setSidebarError(errorText(err));
  }
}

/** Asks before forgetting a project (its files stay on disk; its open tabs close). */
export function requestRemoveProject(path: string): void {
  const project = useWorkspace.getState().projects.find((p) => p.path === path);
  if (project === undefined) return;
  useWorkspace.getState().setConfirmation({
    title: `Forget ${project.name}?`,
    body: 'Forge stops listing this project and its worktrees. Nothing is deleted from disk. Terminals open in its worktrees are closed.',
    confirmLabel: 'Forget project',
    run: async () => {
      const worktrees = Object.values(useWorkspace.getState().worktrees)
        .filter((w) => w.project === path)
        .map((w) => w.path);
      await call('workspace.projects.remove', { path }, need());
      useWorkspace
        .getState()
        .apply((d) => reduceWorkspaceEvent(d, { kind: 'projectRemoved', path }));
      closeWorktreeWorkspaces(worktrees);
    },
  });
}

// ---------------------------------------------------------------------------------------------
// Worktrees

/** `workspace.worktrees.create`; the new entry shows in the sidebar at once (state creating). */
export async function createWorktree(params: WorktreeCreateParams): Promise<WorktreeEntry> {
  const entry = await call('workspace.worktrees.create', params, need());
  useWorkspace.getState().apply((d) => upsertWorktree(d, entry));
  return entry;
}

export const WORKTREE_READY_TIMEOUT_MS = 120_000;

/**
 * Resolves with the worktree once it is `ready`; rejects when creation failed, the entry went
 * away or `timeoutMs` passed. Reads the store, so it works whichever of the create reply and the
 * events arrives first.
 */
export function awaitWorktreeReady(
  path: string,
  timeoutMs = WORKTREE_READY_TIMEOUT_MS,
): Promise<WorktreeEntry> {
  return new Promise((resolve, reject) => {
    let timer: ReturnType<typeof setTimeout> | null = null;
    let unsubscribe: () => void = () => undefined;
    const settle = (): boolean => {
      const w = useWorkspace.getState().worktrees[path];
      if (w === undefined) {
        finish(() => {
          reject(new Error('The worktree was removed before it was ready'));
        });
      } else if (w.state === 'ready') {
        finish(() => {
          resolve(w);
        });
      } else if (w.state === 'failed') {
        finish(() => {
          reject(new Error(w.error ?? 'Creating the worktree failed'));
        });
      } else {
        return false;
      }
      return true;
    };
    function finish(fn: () => void): void {
      unsubscribe();
      if (timer !== null) clearTimeout(timer);
      fn();
    }
    unsubscribe = useWorkspace.subscribe(() => {
      settle();
    });
    timer = setTimeout(() => {
      finish(() => {
        reject(new Error('Timed out waiting for the worktree'));
      });
    }, timeoutMs);
    settle();
  });
}

export type RemoveWorktreeResult =
  | { readonly kind: 'removed' }
  | { readonly kind: 'dirty'; readonly files: readonly string[] }
  | { readonly kind: 'busy'; readonly message: string };

/** `workspace.worktrees.remove`; dirty and busy refusals come back as results, not errors. */
export async function removeWorktree(path: string, force = false): Promise<RemoveWorktreeResult> {
  const project = useWorkspace.getState().worktrees[path]?.project;
  try {
    await call('workspace.worktrees.remove', force ? { path, force: true } : { path }, need());
  } catch (err) {
    if (!force) {
      const dirty = gitErrorOf(err)?.dirty;
      if (dirty !== undefined) return { kind: 'dirty', files: dirty };
      if (err instanceof DaemonError && err.code === ErrorCode.WorktreeBusy) {
        return { kind: 'busy', message: err.message };
      }
    }
    throw err;
  }
  if (project !== undefined) {
    useWorkspace
      .getState()
      .apply((d) => reduceWorkspaceEvent(d, { kind: 'worktreeRemoved', project, path }));
  }
  closeWorktreeWorkspaces([path]);
  return { kind: 'removed' };
}

/**
 * User action "remove worktree": tries a plain removal, and when the worktree is dirty or busy
 * asks before forcing it. A failed (never created) entry is just dismissed.
 */
export async function requestRemoveWorktree(path: string): Promise<void> {
  const store = useWorkspace.getState();
  store.setSidebarError(null);
  try {
    const r = await removeWorktree(path);
    if (r.kind === 'removed') return;
    const files = r.kind === 'dirty' ? r.files : [];
    store.setConfirmation({
      title: 'Remove this worktree anyway?',
      body:
        r.kind === 'dirty'
          ? 'It has uncommitted changes that are lost for good. The branch keeps only what was committed.'
          : `${r.message} Agents and terminals in it are stopped.`,
      details: files,
      confirmLabel: 'Remove anyway',
      run: async () => {
        await removeWorktree(path, true);
      },
    });
  } catch (err) {
    store.setSidebarError(errorText(err));
  }
}
