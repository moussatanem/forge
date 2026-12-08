// Render test: the sidebar to static HTML from store state (no DOM needed).
import { renderToStaticMarkup } from 'react-dom/server';
import type * as Zustand from 'zustand';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { EMPTY_AGENTS, useAgents } from '../store/agents';
import { EMPTY_WORKSPACE, useWorkspace } from '../store/workspace';
import { useLayout } from '../store/layout';
import { EMPTY_WORKSPACES, worktreeKey } from '../layout/workspaces';
import { DEMO_AGENT, FEATURE_WORKTREE, MAIN_WORKTREE, PROJECT } from '../testing/fixtures';

// Server rendering makes zustand read each store's initial state; read the live state instead.
vi.mock('zustand', async (importOriginal) => {
  const z: typeof Zustand = await importOriginal();
  const { useSyncExternalStore } = await import('react');
  type Init = Zustand.StateCreator<unknown>;
  const createLive = (init: Init): unknown => {
    const api = z.createStore(init);
    const useLive = (sel: (s: unknown) => unknown = (s) => s): unknown =>
      useSyncExternalStore(
        api.subscribe,
        () => sel(api.getState()),
        () => sel(api.getState()),
      );
    return Object.assign(useLive, api);
  };
  return {
    ...z,
    create: (init?: Init) => (init !== undefined ? createLive(init) : createLive),
  };
});

vi.mock('../terminal/registry', () => ({
  disposePaneTerminal: () => undefined,
  findPaneTerminal: () => undefined,
  findAgentTerminal: () => undefined,
  getAgentTerminal: () => undefined,
  agentTerminalKey: (paneId: string) => `agent:${paneId}`,
}));

const { Sidebar } = await import('./Sidebar');

function count(html: string, needle: string): number {
  return html.split(needle).length - 1;
}

beforeEach(() => {
  useWorkspace.setState({
    ...EMPTY_WORKSPACE,
    unread: {},
    collapsed: {},
    filter: '',
    sidebarError: null,
  });
  useAgents.setState({ ...EMPTY_AGENTS, agents: {} });
  useLayout.getState().restore(EMPTY_WORKSPACES);
});

function load(): void {
  useWorkspace.setState({
    projects: [PROJECT],
    worktrees: {
      [MAIN_WORKTREE.path]: MAIN_WORKTREE,
      [FEATURE_WORKTREE.path]: FEATURE_WORKTREE,
    },
    loaded: true,
  });
}

describe('Sidebar', () => {
  it('shows the add-project hint when there are no projects', () => {
    useWorkspace.setState({ loaded: true });
    const html = renderToStaticMarkup(<Sidebar />);
    expect(html).toContain('data-testid="sidebar-empty"');
    expect(html).toContain('data-testid="sidebar-shells"');
  });

  it('lists projects, worktrees with change dots, nested agents and Other', () => {
    load();
    useAgents.setState({
      agents: {
        [DEMO_AGENT.id]: { ...DEMO_AGENT, workspace: FEATURE_WORKTREE.path },
        stray: { ...DEMO_AGENT, id: 'stray', name: 'Stray' },
      },
    });
    const html = renderToStaticMarkup(<Sidebar />);
    expect(count(html, 'data-testid="sidebar-project"')).toBe(1);
    expect(count(html, 'data-testid="sidebar-worktree"')).toBe(2);
    expect(html).toContain('data-testid="worktree-changed"');
    expect(count(html, 'data-testid="sidebar-agent"')).toBe(2);
    expect(html).toContain('data-testid="sidebar-other"');
    expect(html).toContain('forge/parser-9d8c7b6a');
  });

  it('marks the active worktree and the unread one', () => {
    load();
    useLayout.getState().switchWorkspace(worktreeKey(MAIN_WORKTREE.path));
    useWorkspace.setState({ unread: { [FEATURE_WORKTREE.path]: true } });
    const html = renderToStaticMarkup(<Sidebar />);
    expect(html).toContain('aria-current="true"');
    expect(html).toContain('data-unread="true"');
    expect(html).toContain('data-testid="unread"');
  });

  it('shows creating and failed worktrees with a dismissable error row', () => {
    load();
    useWorkspace.setState({
      worktrees: {
        ...useWorkspace.getState().worktrees,
        [FEATURE_WORKTREE.path]: { ...FEATURE_WORKTREE, state: 'failed', error: 'git said no' },
        '/wt/new': { ...FEATURE_WORKTREE, path: '/wt/new', branch: 'forge/new', state: 'creating' },
      },
    });
    const html = renderToStaticMarkup(<Sidebar />);
    expect(html).toContain('data-state="failed"');
    expect(html).toContain('data-state="creating"');
    expect(html).toContain('git said no');
    expect(html).toContain('Dismiss');
  });

  it('hides non-matching rows while filtering and collapses a project', () => {
    load();
    useWorkspace.setState({ filter: 'parser' });
    let html = renderToStaticMarkup(<Sidebar />);
    expect(count(html, 'data-testid="sidebar-worktree"')).toBe(1);
    useWorkspace.setState({ filter: '', collapsed: { [PROJECT.path]: true } });
    html = renderToStaticMarkup(<Sidebar />);
    expect(count(html, 'data-testid="sidebar-worktree"')).toBe(0);
  });
});
