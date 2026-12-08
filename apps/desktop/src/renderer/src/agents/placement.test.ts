import { describe, expect, it } from 'vitest';
import { activeTab, panesOf, type IdGen } from '../layout/tree';
import {
  EMPTY_WORKSPACES,
  layoutOf,
  openTabIn,
  SHELLS,
  worktreeKey,
  type WorkspacesState,
} from '../layout/workspaces';
import { findAgentTab, findDiffTab, placeAgent, placeDiff } from './placement';

function ids(prefix = 'i'): IdGen {
  let n = 0;
  return () => `${prefix}${String(++n)}`;
}

const WT = worktreeKey('/repo/wt-a');
const OTHER = worktreeKey('/repo/wt-b');

function base(): WorkspacesState {
  let ws = openTabIn(
    EMPTY_WORKSPACES,
    WT,
    { kind: 'terminal' },
    { ids: ids('t'), activate: false },
  );
  ws = openTabIn(ws, WT, { kind: 'terminal' }, { ids: ids('u'), activate: false });
  return ws;
}

const kinds = (ws: WorkspacesState, key: typeof WT): string[] =>
  layoutOf(ws, key).tabs.map((t) => {
    const p = panesOf(t.root)[0];
    return p !== undefined && 'kind' in p ? p.kind : 'terminal';
  });

describe('placeAgent', () => {
  it('opens the agent as a tab of its workspace and switches to it', () => {
    const ws = placeAgent(base(), 'agent-1', WT, { ids: ids('a') });
    expect(ws.active).toBe(WT);
    expect(kinds(ws, WT)).toEqual(['terminal', 'terminal', 'agent']);
    expect(activeTab(layoutOf(ws, WT))?.root).toMatchObject({ kind: 'agent', agentId: 'agent-1' });
  });

  it('puts the composer agent first in the tab bar', () => {
    const ws = placeAgent(base(), 'agent-1', WT, { first: true, ids: ids('a') });
    expect(kinds(ws, WT)).toEqual(['agent', 'terminal', 'terminal']);
    const l = layoutOf(ws, WT);
    expect(l.activeTabId).toBe(l.tabs[0]?.id);
  });

  it('opens in an empty workspace', () => {
    const ws = placeAgent(EMPTY_WORKSPACES, 'agent-1', OTHER, { first: true, ids: ids('a') });
    expect(ws.active).toBe(OTHER);
    expect(kinds(ws, OTHER)).toEqual(['agent']);
  });

  it('focuses the existing tab, in whichever workspace holds it, instead of opening a second', () => {
    const once = placeAgent(base(), 'agent-1', WT, { ids: ids('a') });
    const away = { ...once, active: SHELLS };
    const again = placeAgent(away, 'agent-1', OTHER, { ids: ids('b') });
    expect(again.active).toBe(WT);
    expect(kinds(again, WT)).toEqual(kinds(once, WT));
    expect(layoutOf(again, OTHER).tabs).toEqual([]);
    expect(findAgentTab(again, 'agent-1')?.key).toBe(WT);
  });

  it('splits next to the focused pane when asked', () => {
    const ws = placeAgent(base(), 'agent-1', WT, { where: 'row', ids: ids('a') });
    const tab = activeTab(layoutOf(ws, WT));
    expect(tab && panesOf(tab.root)).toHaveLength(2);
  });
});

describe('placeDiff', () => {
  it('opens one diff tab per worktree and refocuses it', () => {
    const once = placeDiff(base(), '/repo/wt-a', ids('d'));
    expect(kinds(once, WT)).toEqual(['terminal', 'terminal', 'diff']);
    expect(findDiffTab(once, '/repo/wt-a')?.key).toBe(WT);
    const other = layoutOf(once, WT).tabs[0]?.id ?? null;
    const moved = {
      ...once,
      workspaces: { ...once.workspaces, [WT]: { ...layoutOf(once, WT), activeTabId: other } },
    };
    const again = placeDiff({ ...moved, active: SHELLS }, '/repo/wt-a', ids('e'));
    expect(again.active).toBe(WT);
    expect(kinds(again, WT)).toEqual(['terminal', 'terminal', 'diff']);
    expect(activeTab(layoutOf(again, WT))?.root).toMatchObject({ kind: 'diff' });
  });
});
