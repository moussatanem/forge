import { ErrorCode, type MethodName } from '@forge/protocol';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { EMPTY_AGENTS, useAgents } from '../store/agents';
import { useLayout } from '../store/layout';
import { EMPTY_WORKSPACE, useWorkspace } from '../store/workspace';
import { EMPTY_WORKSPACES, layoutOf, SHELLS, worktreeKey } from '../layout/workspaces';
import { activeTab, panesOf } from '../layout/tree';
import { FakeBridge, FakeWorkspace, flushPromises } from '../testing/fake-bridge';
import {
  DEMO_AGENT,
  FEATURE_WORKTREE,
  MAIN_WORKTREE,
  PROJECT,
  PROJECT_PATH,
} from '../testing/fixtures';
import {
  addProjectAt,
  awaitWorktreeReady,
  closeWorktreeWorkspaces,
  configureWorkspace,
  createWorktree,
  handleWorkspaceEvent,
  openAgentTab,
  openDiffTab,
  openWorkspace,
  refreshStatus,
  refreshWorkspace,
  removeWorktree,
  requestRemoveWorktree,
  resyncWorkspaceTopics,
} from './controller';

const WT = FEATURE_WORKTREE.path;
const KEY = worktreeKey(WT);

let bridge: FakeBridge;
let ws: FakeWorkspace;
let extra: (method: MethodName, params: unknown) => unknown;

function seed(): void {
  ws.repos.set(PROJECT_PATH, 'main');
  ws.projects = [PROJECT];
  ws.worktrees = [MAIN_WORKTREE, { ...FEATURE_WORKTREE }];
  ws.changed.set(WT, 3);
}

beforeEach(() => {
  extra = () => undefined;
  bridge = new FakeBridge((m, p) => {
    const r = ws.handle(m, p);
    return r === undefined ? extra(m, p) : r;
  });
  ws = new FakeWorkspace(bridge);
  configureWorkspace(bridge);
  useWorkspace.setState({
    ...EMPTY_WORKSPACE,
    unread: {},
    collapsed: {},
    filter: '',
    sidebarError: null,
    confirmation: null,
  });
  useAgents.setState({ ...EMPTY_AGENTS, agents: {} });
  useLayout.getState().restore(EMPTY_WORKSPACES);
  vi.useRealTimers();
});

describe('refreshWorkspace', () => {
  it('loads projects and worktrees with change counts', async () => {
    seed();
    await refreshWorkspace();
    const s = useWorkspace.getState();
    expect(s.loaded).toBe(true);
    expect(s.projects).toEqual([PROJECT]);
    expect(s.worktrees[WT]?.changedFiles).toBe(3);
    expect(bridge.callsOf('workspace.worktrees.list')).toEqual([{ status: true }]);
  });

  it('replays events that arrived while the list was in flight', async () => {
    seed();
    const pending = refreshWorkspace();
    // The list was taken before this worktree existed; its event must survive the reload.
    handleWorkspaceEvent({
      kind: 'worktreeAdded',
      worktree: { ...FEATURE_WORKTREE, path: '/late', state: 'creating' },
    });
    await pending;
    expect(useWorkspace.getState().worktrees['/late']?.state).toBe('creating');
  });

  it('reloads on a workspace resync only', async () => {
    seed();
    await resyncWorkspaceTopics(['sessions']);
    expect(bridge.calls).toHaveLength(0);
    await resyncWorkspaceTopics(['workspace']);
    expect(useWorkspace.getState().projects).toEqual([PROJECT]);
  });
});

describe('refreshStatus', () => {
  it('updates counts of expanded projects only', async () => {
    seed();
    await refreshWorkspace();
    ws.changed.set(WT, 7);
    useWorkspace.getState().toggleCollapsed(PROJECT_PATH);
    await refreshStatus();
    expect(useWorkspace.getState().worktrees[WT]?.changedFiles).toBe(3);
    useWorkspace.getState().toggleCollapsed(PROJECT_PATH);
    await refreshStatus();
    expect(useWorkspace.getState().worktrees[WT]?.changedFiles).toBe(7);
    expect(bridge.callsOf('workspace.worktrees.list').at(-1)).toEqual({
      project: PROJECT_PATH,
      status: true,
    });
  });
});

describe('events and unread', () => {
  beforeEach(async () => {
    seed();
    await refreshWorkspace();
    useAgents.setState({ agents: { [DEMO_AGENT.id]: { ...DEMO_AGENT, workspace: WT } } });
  });

  it('marks a background workspace unread on agent activity, never the one on screen', () => {
    useLayout.getState().switchWorkspace(SHELLS);
    handleWorkspaceEvent({ kind: 'agentUpdate', id: DEMO_AGENT.id } as never);
    expect(useWorkspace.getState().unread).toEqual({ [WT]: true });

    useWorkspace.setState({ unread: {} });
    useLayout.getState().switchWorkspace(KEY);
    handleWorkspaceEvent({ kind: 'agentStatusChanged', id: DEMO_AGENT.id, status: 'working' });
    expect(useWorkspace.getState().unread).toEqual({});
  });

  it('clears the mark when the workspace is opened', () => {
    useWorkspace.setState({ unread: { [WT]: true } });
    openWorkspace(KEY);
    expect(useWorkspace.getState().unread).toEqual({});
  });

  it('closes the tabs of a worktree that was removed and falls back to shells with a tab', () => {
    openWorkspace(KEY);
    expect(useLayout.getState().workspaces.active).toBe(KEY);
    handleWorkspaceEvent({ kind: 'worktreeRemoved', project: PROJECT_PATH, path: WT });
    const l = useLayout.getState();
    expect(l.workspaces.workspaces[KEY]).toBeUndefined();
    expect(l.workspaces.active).toBe(SHELLS);
    expect(l.layout.tabs.length).toBeGreaterThan(0);
    expect(useWorkspace.getState().worktrees[WT]).toBeUndefined();
  });

  it('closes every worktree workspace of a removed project', () => {
    openWorkspace(KEY);
    handleWorkspaceEvent({ kind: 'projectRemoved', path: PROJECT_PATH });
    expect(useLayout.getState().workspaces.workspaces[KEY]).toBeUndefined();
    expect(useWorkspace.getState().projects).toEqual([]);
  });
});

describe('openWorkspace', () => {
  beforeEach(async () => {
    seed();
    await refreshWorkspace();
  });

  it('switches to the worktree and gives an empty workspace one terminal tab', () => {
    openWorkspace(KEY);
    const l = useLayout.getState();
    expect(l.workspaces.active).toBe(KEY);
    expect(layoutOf(l.workspaces, KEY).tabs).toHaveLength(1);
    // Opening again keeps what is there.
    openWorkspace(KEY);
    expect(layoutOf(useLayout.getState().workspaces, KEY).tabs).toHaveLength(1);
  });

  it('does not open a worktree that is not ready', () => {
    useWorkspace.setState({
      worktrees: {
        ...useWorkspace.getState().worktrees,
        [WT]: { ...FEATURE_WORKTREE, state: 'creating' },
      },
    });
    openWorkspace(KEY);
    expect(useLayout.getState().workspaces.active).toBe(SHELLS);
    expect(useLayout.getState().workspaces.workspaces[KEY]).toBeUndefined();
  });

  it('opens a diff tab of the worktree, once', () => {
    openDiffTab(WT);
    openDiffTab(WT);
    const tabs = layoutOf(useLayout.getState().workspaces, KEY).tabs;
    expect(tabs).toHaveLength(1);
    expect(panesOf(tabs[0]?.root ?? { type: 'pane', id: 'x' })[0]).toMatchObject({
      kind: 'diff',
      worktreePath: WT,
    });
  });

  it("opens an agent's tab in its worktree workspace; agents of unknown workspaces go to shells", () => {
    useAgents.setState({
      agents: {
        a: { ...DEMO_AGENT, id: 'a', workspace: WT },
        b: { ...DEMO_AGENT, id: 'b', workspace: '/not/a/project' },
      },
    });
    openAgentTab('a');
    expect(useLayout.getState().workspaces.active).toBe(KEY);
    expect(activeTab(useLayout.getState().layout)?.root).toMatchObject({
      kind: 'agent',
      agentId: 'a',
    });
    openAgentTab('b');
    expect(useLayout.getState().workspaces.active).toBe(SHELLS);
  });
});

describe('awaitWorktreeReady', () => {
  beforeEach(async () => {
    seed();
    await refreshWorkspace();
  });

  it('resolves when the ready event arrives, whether before or after the create reply', async () => {
    const entry = await createWorktree({ project: PROJECT_PATH, name: 'x' });
    expect(entry.state).toBe('creating');
    const waiting = awaitWorktreeReady(entry.path);
    ws.settle(entry.path);
    handleWorkspaceEvent({
      kind: 'worktreeUpdated',
      worktree: ws.worktrees.find((w) => w.path === entry.path) as never,
    });
    await expect(waiting).resolves.toMatchObject({ state: 'ready' });
    // Already ready: resolves at once.
    await expect(awaitWorktreeReady(entry.path)).resolves.toMatchObject({ state: 'ready' });
  });

  it('rejects with the daemon error when creation failed', async () => {
    const entry = await createWorktree({ project: PROJECT_PATH, name: 'y' });
    const waiting = awaitWorktreeReady(entry.path);
    const failed = ws.settle(entry.path, 'fatal: invalid reference');
    handleWorkspaceEvent({ kind: 'worktreeUpdated', worktree: failed });
    await expect(waiting).rejects.toThrow('fatal: invalid reference');
  });

  it('rejects when the entry disappears and when it times out', async () => {
    const entry = await createWorktree({ project: PROJECT_PATH, name: 'z' });
    const gone = awaitWorktreeReady(entry.path);
    handleWorkspaceEvent({ kind: 'worktreeRemoved', project: PROJECT_PATH, path: entry.path });
    await expect(gone).rejects.toThrow('removed');

    const again = await createWorktree({ project: PROJECT_PATH, name: 'w' });
    await expect(awaitWorktreeReady(again.path, 5)).rejects.toThrow('Timed out');
  });
});

describe('removing worktrees', () => {
  beforeEach(async () => {
    seed();
    await refreshWorkspace();
  });

  it('reports dirty and busy refusals as results, and forces on request', async () => {
    ws.dirty.set(WT, ['src/a.rs', 'b.txt']);
    expect(await removeWorktree(WT)).toEqual({ kind: 'dirty', files: ['src/a.rs', 'b.txt'] });
    expect(useWorkspace.getState().worktrees[WT]).toBeDefined();

    ws.dirty.clear();
    ws.busy.add(WT);
    expect(await removeWorktree(WT)).toMatchObject({ kind: 'busy' });

    expect(await removeWorktree(WT, true)).toEqual({ kind: 'removed' });
    expect(bridge.callsOf('workspace.worktrees.remove').at(-1)).toEqual({ path: WT, force: true });
    expect(useWorkspace.getState().worktrees[WT]).toBeUndefined();
  });

  it('asks before forcing, and only removes after the user confirms', async () => {
    ws.dirty.set(WT, ['a.txt']);
    await requestRemoveWorktree(WT);
    const c = useWorkspace.getState().confirmation;
    expect(c?.details).toEqual(['a.txt']);
    expect(useWorkspace.getState().worktrees[WT]).toBeDefined();
    await c?.run();
    expect(useWorkspace.getState().worktrees[WT]).toBeUndefined();
  });

  it('removes a clean worktree without asking, and shows other errors in the sidebar', async () => {
    await requestRemoveWorktree(WT);
    expect(useWorkspace.getState().confirmation).toBeNull();
    expect(useWorkspace.getState().worktrees[WT]).toBeUndefined();

    await requestRemoveWorktree(MAIN_WORKTREE.path);
    expect(useWorkspace.getState().sidebarError).toContain('main worktree');
  });
});

describe('addProjectAt', () => {
  beforeEach(() => {
    ws.repos.set('/home/user/other', 'main');
  });

  it('adds the repository containing the folder and loads its worktrees', async () => {
    const r = await addProjectAt('/home/user/other/src');
    expect(r).toEqual({ kind: 'added', path: '/home/user/other' });
    expect(bridge.callsOf('workspace.projects.add')).toEqual([{ path: '/home/user/other' }]);
    expect(useWorkspace.getState().projects.map((p) => p.path)).toEqual(['/home/user/other']);
    expect(Object.keys(useWorkspace.getState().worktrees)).toEqual(['/home/user/other']);
  });

  it('refuses a folder outside any repository without calling projects.add', async () => {
    expect(await addProjectAt('/tmp/nowhere')).toEqual({ kind: 'notRepo', path: '/tmp/nowhere' });
    expect(bridge.callsOf('workspace.projects.add')).toEqual([]);
  });

  it('is idempotent for a project that already exists', async () => {
    await addProjectAt('/home/user/other');
    await addProjectAt('/home/user/other');
    expect(useWorkspace.getState().projects).toHaveLength(1);
  });
});

describe('createWorktree', () => {
  it('shows the creating entry at once and surfaces a refused create', async () => {
    seed();
    await refreshWorkspace();
    const entry = await createWorktree({ project: PROJECT_PATH, name: 'n' });
    expect(useWorkspace.getState().worktrees[entry.path]?.state).toBe('creating');
    ws.rejectCreate = 'bad base ref';
    await expect(createWorktree({ project: PROJECT_PATH, base: 'nope' })).rejects.toMatchObject({
      code: ErrorCode.InvalidParams,
    });
  });
});

describe('closeWorktreeWorkspaces', () => {
  it('ignores worktrees that have no workspace', async () => {
    await flushPromises();
    closeWorktreeWorkspaces(['/never/opened']);
    expect(useLayout.getState().layout.tabs.length).toBeGreaterThan(0);
  });
});
