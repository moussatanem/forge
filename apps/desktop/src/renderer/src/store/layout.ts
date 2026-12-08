import { create } from 'zustand';
import type { LayoutState, PaneNode } from '../layout/tree';
import {
  activeLayout,
  closeWorkspace,
  EMPTY_WORKSPACES,
  openTabIn,
  switchWorkspace,
  updateActive,
  updateAll,
  updateWorkspace,
  type OpenTabOptions,
  type TabContent,
  type WorkspaceKey,
  type WorkspacesState,
} from '../layout/workspaces';

interface LayoutStore {
  /** Every workspace's tabs and split trees, and which workspace is active (layout v2). */
  readonly workspaces: WorkspacesState;
  /** The active workspace's layout (derived from `workspaces`; never set it alone). */
  readonly layout: LayoutState;
  /** True once the persisted layout was loaded (or defaulted); saving starts only then. */
  readonly restored: boolean;
  /** Changes the active workspace's layout. */
  update(fn: (layout: LayoutState) => LayoutState): void;
  /** Changes one workspace's layout (created empty if missing). */
  updateWorkspace(key: WorkspaceKey, fn: (layout: LayoutState) => LayoutState): void;
  /** Applies `fn` to every workspace's layout (for changes keyed by pane id). */
  updateAll(fn: (layout: LayoutState) => LayoutState): void;
  /** Changes the whole workspaces state (cross-workspace operations such as placing a tab). */
  updateWorkspaces(fn: (ws: WorkspacesState) => WorkspacesState): void;
  /** Shows workspace `key`; its tabs are kept as they were. */
  switchWorkspace(key: WorkspaceKey): void;
  /** Opens a tab showing `content` in workspace `key` (and switches to it unless `activate: false`). */
  openTab(key: WorkspaceKey, content: TabContent, opts?: OpenTabOptions): void;
  /** Forgets workspace `key` and returns the panes it held (the caller disposes their terminals). */
  closeWorkspace(key: WorkspaceKey): PaneNode[];
  restore(workspaces: WorkspacesState): void;
}

type Data = Pick<LayoutStore, 'workspaces' | 'layout'>;

function apply(s: Data, workspaces: WorkspacesState): Data | Partial<Data> {
  if (workspaces === s.workspaces) return s;
  const layout = activeLayout(workspaces);
  return layout === s.layout ? { workspaces } : { workspaces, layout };
}

/** UI state only: per-workspace tabs, split trees and which session each pane shows. */
export const useLayout = create<LayoutStore>()((set, get) => ({
  workspaces: EMPTY_WORKSPACES,
  layout: activeLayout(EMPTY_WORKSPACES),
  restored: false,
  update: (fn) => {
    set((s) => apply(s, updateActive(s.workspaces, fn)));
  },
  updateWorkspace: (key, fn) => {
    set((s) => apply(s, updateWorkspace(s.workspaces, key, fn)));
  },
  updateAll: (fn) => {
    set((s) => apply(s, updateAll(s.workspaces, fn)));
  },
  updateWorkspaces: (fn) => {
    set((s) => apply(s, fn(s.workspaces)));
  },
  switchWorkspace: (key) => {
    set((s) => apply(s, switchWorkspace(s.workspaces, key)));
  },
  openTab: (key, content, opts) => {
    set((s) => apply(s, openTabIn(s.workspaces, key, content, opts)));
  },
  closeWorkspace: (key) => {
    const r = closeWorkspace(get().workspaces, key);
    set((s) => apply(s, r.state));
    return r.closed;
  },
  restore: (workspaces) => {
    set({ workspaces, layout: activeLayout(workspaces), restored: true });
  },
}));
