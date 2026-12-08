import type { AgentInfo, WorktreeEntry } from '@forge/protocol';
import { describe, expect, it } from 'vitest';
import { SHELLS, worktreeKey } from '../layout/workspaces';
import {
  DEMO_AGENT,
  FEATURE_WORKTREE,
  IDLE_AGENT,
  MAIN_WORKTREE,
  PROJECT,
  PROJECT_PATH,
} from '../testing/fixtures';
import { buildSidebarModel, visibleRows, worktreeLabel, type SidebarInput } from './sidebar-model';

const worktrees = {
  [MAIN_WORKTREE.path]: MAIN_WORKTREE,
  [FEATURE_WORKTREE.path]: FEATURE_WORKTREE,
};

const inFeature: AgentInfo = { ...DEMO_AGENT, name: 'Zed', workspace: FEATURE_WORKTREE.path };
const inMain: AgentInfo = { ...IDLE_AGENT, name: 'Alpha', workspace: MAIN_WORKTREE.path };
const lost: AgentInfo = { ...IDLE_AGENT, id: 'lost', name: 'Lost', workspace: '/not/a/project' };
const loose: AgentInfo = { ...IDLE_AGENT, id: 'loose', name: 'Loose' };

function input(over: Partial<SidebarInput> = {}): SidebarInput {
  return {
    projects: [PROJECT],
    worktrees,
    agents: {},
    unread: {},
    collapsed: {},
    filter: '',
    active: SHELLS,
    ...over,
  };
}

const agentsOf = (...list: AgentInfo[]): Record<string, AgentInfo> =>
  Object.fromEntries(list.map((a) => [a.id, a]));

describe('buildSidebarModel grouping', () => {
  it('lists the main worktree first, then the others, with their agents sorted by name', () => {
    const m = buildSidebarModel(input({ agents: agentsOf(inFeature, inMain) }));
    const p = m.projects[0];
    expect(p?.worktrees.map((w) => w.path)).toEqual([MAIN_WORKTREE.path, FEATURE_WORKTREE.path]);
    expect(p?.worktrees[0]?.agents.map((a) => a.name)).toEqual(['Alpha']);
    expect(p?.worktrees[1]?.agents.map((a) => a.name)).toEqual(['Zed']);
    expect(p?.agentCount).toBe(2);
    expect(m.empty).toBe(false);
  });

  it('puts agents with an unknown or missing workspace under Other', () => {
    const m = buildSidebarModel(input({ agents: agentsOf(lost, loose, inMain) }));
    expect(m.other.map((a) => a.id)).toEqual(['loose', 'lost']);
    expect(m.projects[0]?.agentCount).toBe(1);
  });

  it('labels worktrees by branch, then short sha, then directory name', () => {
    expect(worktreeLabel({ path: '/a/b', branch: 'feat', head: 'abc' })).toBe('feat');
    expect(worktreeLabel({ path: '/a/b', head: 'abc' })).toBe('abc');
    expect(worktreeLabel({ path: '/a/b' })).toBe('b');
  });

  it('carries the change count, state, error and managed flag of the entry', () => {
    const failed: WorktreeEntry = { ...FEATURE_WORKTREE, state: 'failed', error: 'nope' };
    delete failed.changedFiles;
    const m = buildSidebarModel(input({ worktrees: { ...worktrees, [failed.path]: failed } }));
    const w = m.projects[0]?.worktrees[1];
    expect(w).toMatchObject({ state: 'failed', error: 'nope', changed: null, managed: true });
    expect(m.projects[0]?.worktrees[0]?.changed).toBeNull();
  });
});

describe('unread, active and collapsed', () => {
  it('flags unread worktrees and their project, and the active workspace', () => {
    const m = buildSidebarModel(
      input({ unread: { [FEATURE_WORKTREE.path]: true }, active: worktreeKey(MAIN_WORKTREE.path) }),
    );
    const p = m.projects[0];
    expect(p?.unread).toBe(true);
    expect(p?.active).toBe(true);
    expect(p?.worktrees.map((w) => [w.unread, w.active])).toEqual([
      [false, true],
      [true, false],
    ]);
    expect(m.shellsActive).toBe(false);
    expect(buildSidebarModel(input()).shellsActive).toBe(true);
  });

  it('hides the rows of a collapsed project but keeps its summary', () => {
    const m = buildSidebarModel(
      input({ collapsed: { [PROJECT_PATH]: true }, agents: agentsOf(inFeature) }),
    );
    expect(m.projects[0]?.expanded).toBe(false);
    expect(m.projects[0]?.agentCount).toBe(1);
    expect(visibleRows(m)).toEqual([{ kind: 'project', path: PROJECT_PATH }, { kind: 'shells' }]);
  });

  it('walks projects, worktrees, nested agents, Shells, then Other in order', () => {
    const m = buildSidebarModel(input({ agents: agentsOf(inFeature, inMain, lost) }));
    expect(
      visibleRows(m).map((r) => r.kind + ':' + ('path' in r ? r.path : 'id' in r ? r.id : '')),
    ).toEqual([
      `project:${PROJECT_PATH}`,
      `worktree:${MAIN_WORKTREE.path}`,
      `agent:${inMain.id}`,
      `worktree:${FEATURE_WORKTREE.path}`,
      `agent:${inFeature.id}`,
      'shells:',
      'agent:lost',
    ]);
  });
});

describe('filter', () => {
  it('keeps matching worktrees, opens collapsed projects, and hides the rest', () => {
    const m = buildSidebarModel(
      input({ filter: ' PARSER ', collapsed: { [PROJECT_PATH]: true }, agents: agentsOf(inMain) }),
    );
    expect(m.filtering).toBe(true);
    expect(m.projects[0]?.expanded).toBe(true);
    expect(m.projects[0]?.worktrees.map((w) => w.path)).toEqual([FEATURE_WORKTREE.path]);
  });

  it('matches agent names and keeps their worktree', () => {
    const m = buildSidebarModel(input({ filter: 'zed', agents: agentsOf(inFeature, inMain) }));
    expect(m.projects[0]?.worktrees.map((w) => w.path)).toEqual([FEATURE_WORKTREE.path]);
  });

  it('shows every worktree of a project whose name matches, and filters Other', () => {
    const m = buildSidebarModel(input({ filter: 'forge-demo', agents: agentsOf(lost) }));
    expect(m.projects[0]?.worktrees).toHaveLength(2);
    expect(m.other).toEqual([]);
  });

  it('reports an empty result when nothing matches', () => {
    const m = buildSidebarModel(input({ filter: 'zzz-nothing' }));
    expect(m.projects).toEqual([]);
    expect(m.empty).toBe(true);
  });
});
