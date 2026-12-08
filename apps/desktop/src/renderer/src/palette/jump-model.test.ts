import { describe, expect, it } from 'vitest';
import { addTab, EMPTY_LAYOUT } from '../layout/tree';
import { SHELLS, worktreeKey, type WorkspacesState } from '../layout/workspaces';
import {
  AGENTS,
  FEATURE_WORKTREE,
  MAIN_WORKTREE,
  PROJECT,
  WORKTREE_AGENT,
} from '../testing/fixtures';
import {
  buildJumpItems,
  fuzzyScore,
  rankJumpItems,
  selectJump,
  type JumpActions,
  type JumpInput,
} from './jump-model';

const featureAgent = { ...WORKTREE_AGENT, workspace: FEATURE_WORKTREE.path };

function workspaces(): WorkspacesState {
  const shells = addTab(EMPTY_LAYOUT);
  const feature = addTab(EMPTY_LAYOUT);
  return {
    active: SHELLS,
    workspaces: { [SHELLS]: shells, [worktreeKey(FEATURE_WORKTREE.path)]: feature },
  };
}

function input(): JumpInput {
  return {
    projects: [PROJECT],
    worktrees: {
      [MAIN_WORKTREE.path]: MAIN_WORKTREE,
      [FEATURE_WORKTREE.path]: FEATURE_WORKTREE,
    },
    agents: Object.fromEntries(
      [...AGENTS.filter((a) => a.id !== WORKTREE_AGENT.id), featureAgent].map((a) => [a.id, a]),
    ),
    sessions: {},
    workspaces: workspaces(),
  };
}

describe('buildJumpItems', () => {
  const items = buildJumpItems(input());

  it('lists every kind across all workspaces', () => {
    const kinds = new Set(items.map((i) => i.kind));
    expect(kinds).toEqual(new Set(['project', 'worktree', 'agent', 'tab']));
    expect(items.filter((i) => i.kind === 'tab')).toHaveLength(2);
    expect(items.filter((i) => i.kind === 'worktree')).toHaveLength(2);
  });

  it('points a project at its main worktree', () => {
    const p = items.find((i) => i.kind === 'project');
    expect(p?.target).toEqual({ kind: 'project', workspace: worktreeKey(MAIN_WORKTREE.path) });
  });

  it('names tabs and places agents', () => {
    const tabs = items.filter((i) => i.kind === 'tab');
    expect(tabs.map((t) => t.subtitle).sort()).toEqual([FEATURE_WORKTREE.branch, 'Shells'].sort());
    const a = items.find((i) => i.id === `agent:${featureAgent.id}`);
    expect(a?.subtitle).toContain(FEATURE_WORKTREE.branch);
  });
});

describe('rankJumpItems', () => {
  const items = buildJumpItems(input());

  it('keeps order for the empty query', () => {
    expect(rankJumpItems(items, '  ')).toEqual(items);
  });

  it('ranks prefix and substring above scattered matches', () => {
    expect(fuzzyScore('refactor-parser', 'ref')).toBeGreaterThan(
      fuzzyScore('a-refactor', 'ref') ?? 0,
    );
    expect(fuzzyScore('refactor-parser', 'ref')).toBeGreaterThan(
      fuzzyScore('refactor-parser', 'rpr') ?? 0,
    );
    expect(fuzzyScore('abc', 'abd')).toBeNull();
  });

  it('finds by fuzzy title and drops non-matches', () => {
    const r = rankJumpItems(items, 'rfpars');
    expect(r.map((i) => i.id)).toContain(`agent:${featureAgent.id}`);
    expect(rankJumpItems(items, 'zzzzqq')).toEqual([]);
  });

  it('prefers title hits over subtitle hits', () => {
    const r = rankJumpItems(items, 'forge-demo');
    expect(r[0]?.kind).toBe('project');
  });
});

describe('selectJump', () => {
  function fake(): { actions: JumpActions; calls: string[] } {
    const calls: string[] = [];
    return {
      calls,
      actions: {
        openWorkspace: (k) => calls.push(`ws:${k}`),
        openAgentTab: (id) => calls.push(`agent:${id}`),
        activateTab: (k, t) => calls.push(`tab:${k}:${t}`),
      },
    };
  }
  const items = buildJumpItems(input());

  it('opens workspaces for projects and worktrees', () => {
    const f = fake();
    for (const i of items.filter((x) => x.kind === 'project' || x.kind === 'worktree')) {
      selectJump(i, f.actions);
    }
    expect(f.calls).toEqual([
      `ws:${worktreeKey(MAIN_WORKTREE.path)}`,
      `ws:${worktreeKey(FEATURE_WORKTREE.path)}`,
      `ws:${worktreeKey(MAIN_WORKTREE.path)}`,
    ]);
  });

  it('opens agent tabs', () => {
    const f = fake();
    const a = items.find((i) => i.kind === 'agent');
    if (a === undefined) throw new Error('no agent');
    selectJump(a, f.actions);
    expect(f.calls).toHaveLength(1);
    expect(f.calls[0]).toMatch(/^agent:/);
  });

  it('activates tabs in their workspace', () => {
    const f = fake();
    const t = items.find((i) => i.kind === 'tab' && i.subtitle === 'Shells');
    if (t?.target.kind !== 'tab') throw new Error('no tab');
    selectJump(t, f.actions);
    expect(f.calls).toEqual([`tab:${SHELLS}:${t.target.tabId}`]);
  });
});
