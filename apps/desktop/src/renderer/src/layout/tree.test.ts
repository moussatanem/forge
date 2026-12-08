import { describe, expect, it } from 'vitest';
import {
  addTab,
  adjacentPane,
  closePane,
  closeTab,
  cycleTab,
  EMPTY_LAYOUT,
  focusAdjacentPane,
  panesOf,
  parseLayout,
  reconcileSessions,
  removePane,
  serializeLayout,
  setRatio,
  splitFocused,
  splitPane,
  assignSession,
  activeTab,
  findAgentPane,
  openAgentPane,
  paneSessionId,
  type IdGen,
  moveTabToPane,
  type LayoutNode,
  type LayoutState,
} from './tree';
import { must } from '../testing/must';

function ids(): IdGen {
  let n = 0;
  return () => `id${String(++n)}`;
}

const pane = (id: string, sessionId?: string): LayoutNode =>
  sessionId === undefined ? { type: 'pane', id } : { type: 'pane', id, sessionId };

describe('split tree', () => {
  it('splits a pane and removes it again', () => {
    let root: LayoutNode = pane('a');
    root = splitPane(root, 'a', 'row', { type: 'pane', id: 'b' }, 's1');
    root = splitPane(root, 'b', 'column', { type: 'pane', id: 'c' }, 's2');
    expect(panesOf(root).map((p) => p.id)).toEqual(['a', 'b', 'c']);
    expect(root).toMatchObject({
      type: 'split',
      direction: 'row',
      second: { direction: 'column' },
    });

    const without = removePane(root, 'b');
    expect(without).toMatchObject({
      type: 'split',
      id: 's1',
      first: { id: 'a' },
      second: { id: 'c' },
    });
    expect(removePane(pane('a'), 'a')).toBeNull();
    expect(removePane(root, 'zz')).toBe(root);
  });

  it('clamps ratios and walks panes with wrap-around', () => {
    const root = splitPane(pane('a'), 'a', 'row', { type: 'pane', id: 'b' }, 's');
    expect(setRatio(root, 's', 2)).toMatchObject({ ratio: 0.95 });
    expect(setRatio(root, 's', -1)).toMatchObject({ ratio: 0.05 });
    expect(adjacentPane(root, 'b', 1)).toBe('a');
    expect(adjacentPane(root, 'a', -1)).toBe('b');
  });
});

describe('tabs', () => {
  it('adds, splits, focuses and closes', () => {
    const g = ids();
    let l = addTab(EMPTY_LAYOUT, g); // tab id2, pane id1
    l = splitFocused(l, 'row', g); // pane id3 focused
    expect(activeTab(l)?.focusedPaneId).toBe('id3');
    l = focusAdjacentPane(l, 1);
    expect(activeTab(l)?.focusedPaneId).toBe('id1');

    const closed = closePane(l, 'id1');
    expect(closed.closed.map((p) => p.id)).toEqual(['id1']);
    expect(activeTab(closed.state)?.root).toEqual({ type: 'pane', id: 'id3' });
    expect(activeTab(closed.state)?.focusedPaneId).toBe('id3');

    const last = closePane(closed.state, 'id3');
    expect(last.state.tabs).toEqual([]);
    expect(last.state.activeTabId).toBeNull();
  });

  it('opens new tabs after the active one and cycles', () => {
    const g = ids();
    let l = addTab(EMPTY_LAYOUT, g);
    l = addTab(l, g);
    l = cycleTab(l, -1);
    l = addTab(l, g);
    expect(l.tabs.map((t) => t.id)).toEqual(['id2', 'id6', 'id4']);
    expect(cycleTab(l, 2).activeTabId).toBe('id2');
  });

  it('closing a tab activates its neighbour and returns its panes', () => {
    const g = ids();
    let l = addTab(EMPTY_LAYOUT, g);
    l = addTab(l, g);
    l = splitFocused(l, 'column', g);
    const r = closeTab(l, 'id4');
    expect(r.closed.map((p) => p.id).sort()).toEqual(['id3', 'id5']);
    expect(r.state.activeTabId).toBe('id2');
  });
});

describe('persistence', () => {
  it('round-trips through JSON', () => {
    const g = ids();
    let l = addTab(EMPTY_LAYOUT, g);
    l = splitFocused(l, 'row', g);
    l = assignSession(l, 'id1', 'sess-1');
    l = addTab(l, g);
    const json: unknown = JSON.parse(JSON.stringify(serializeLayout(l)));
    expect(parseLayout(json)).toEqual(l);
  });

  it('rejects malformed or foreign layouts', () => {
    expect(parseLayout(null)).toBeNull();
    expect(parseLayout({ version: 2, tabs: [] })).toBeNull();
    expect(
      parseLayout({ version: 1, tabs: [{ id: 't', root: { type: 'blob', id: 'x' } }] }),
    ).toBeNull();
    const dupIds = {
      version: 1,
      tabs: [
        {
          id: 't',
          focusedPaneId: 'p',
          root: {
            type: 'split',
            id: 's',
            direction: 'row',
            ratio: 0.5,
            first: pane('p'),
            second: pane('p'),
          },
        },
      ],
    };
    expect(parseLayout(dupIds)).toBeNull();
    const badRatio = {
      version: 1,
      tabs: [
        {
          id: 't',
          root: {
            type: 'split',
            id: 's',
            direction: 'row',
            ratio: 1,
            first: pane('p'),
            second: pane('q'),
          },
        },
      ],
    };
    expect(parseLayout(badRatio)).toBeNull();
  });

  it('repairs dangling focus and active tab', () => {
    const l = parseLayout({
      version: 1,
      activeTabId: 'gone',
      tabs: [{ id: 't', focusedPaneId: 'gone', root: pane('p') }],
    });
    expect(l).toEqual({
      activeTabId: 't',
      tabs: [{ id: 't', focusedPaneId: 'p', root: pane('p') }],
    });
  });

  it('drops sessions the daemon no longer has', () => {
    const g = ids();
    let l = addTab(EMPTY_LAYOUT, g);
    l = splitFocused(l, 'row', g);
    l = assignSession(l, 'id1', 'alive');
    l = assignSession(l, 'id3', 'dead');
    const r = reconcileSessions(l, new Set(['alive']));
    const tab = activeTab(r);
    expect(tab === null ? [] : panesOf(tab.root)).toEqual([pane('id1', 'alive'), pane('id3')]);
  });
});

describe('agent panes', () => {
  it('opens an agent in a new tab, and focuses it instead of opening twice', () => {
    const gen = ids();
    let l = addTab(EMPTY_LAYOUT, gen);
    l = openAgentPane(l, 'agent-1', 'tab', gen);
    expect(l.tabs).toHaveLength(2);
    const p = findAgentPane(l, 'agent-1');
    expect(p).toEqual({ type: 'pane', kind: 'agent', id: 'id3', agentId: 'agent-1' });
    expect(activeTab(l)?.focusedPaneId).toBe('id3');
    l = { ...l, activeTabId: l.tabs[0]?.id ?? null };
    l = openAgentPane(l, 'agent-1', 'tab', gen);
    expect(l.tabs).toHaveLength(2);
    expect(activeTab(l)?.focusedPaneId).toBe('id3');
  });

  it('opens an agent next to the focused pane', () => {
    const gen = ids();
    let l = addTab(EMPTY_LAYOUT, gen);
    l = openAgentPane(l, 'a', 'row', gen);
    const tab = activeTab(l);
    expect(tab?.root.type).toBe('split');
    expect(panesOf(must(tab).root).map((p) => p.kind ?? 'terminal')).toEqual(['terminal', 'agent']);
  });

  it('never gives an agent pane a session and keeps it through reconciliation', () => {
    const gen = ids();
    let l = openAgentPane(EMPTY_LAYOUT, 'a', 'tab', gen);
    const id = must(findAgentPane(l, 'a')).id;
    expect(assignSession(l, id, 's1')).toEqual(l);
    expect(paneSessionId(must(findAgentPane(l, 'a')))).toBeUndefined();
    l = reconcileSessions(l, new Set());
    expect(findAgentPane(l, 'a')).not.toBeNull();
  });

  it('persists agent panes next to terminal panes', () => {
    const gen = ids();
    let l = addTab(EMPTY_LAYOUT, gen);
    l = assignSession(l, must(activeTab(l)).focusedPaneId, 'sess');
    l = openAgentPane(l, 'agent-9', 'column', gen);
    const back = parseLayout(JSON.parse(JSON.stringify(serializeLayout(l))));
    expect(back).toEqual(l);
    expect(panesOf(must(must(back).tabs[0]).root).map(paneSessionId)).toEqual(['sess', undefined]);
  });

  it('rejects malformed agent panes', () => {
    const wrap = (root: unknown): unknown => ({
      version: 1,
      tabs: [{ id: 't', root, focusedPaneId: 'p' }],
      activeTabId: 't',
    });
    expect(parseLayout(wrap({ type: 'pane', kind: 'agent', id: 'p' }))).toBeNull();
    expect(parseLayout(wrap({ type: 'pane', kind: 'agent', id: 'p', agentId: 3 }))).toBeNull();
    expect(parseLayout(wrap({ type: 'pane', kind: 'browser', id: 'p' }))).toBeNull();
    expect(parseLayout(wrap({ type: 'pane', kind: 'terminal', id: 'p' }))).not.toBeNull();
  });
});

describe('moveTabToPane', () => {
  function twoTabs(): LayoutState {
    const g = ids();
    let l = addTab(EMPTY_LAYOUT, g); // tab id2 pane id1
    l = addTab(l, g); // tab id4 pane id3
    return l;
  }
  const first = (l: LayoutState): string => must(l.tabs[0]).id;
  const second = (l: LayoutState): string => must(l.tabs[1]).id;

  it.each([
    ['left', 'row', 'first'],
    ['right', 'row', 'second'],
    ['top', 'column', 'first'],
    ['bottom', 'column', 'second'],
  ] as const)('drops on the %s edge', (edge, direction, side) => {
    const l = twoTabs();
    const target = must(l.tabs[0]);
    const moved = must(l.tabs[1]);
    const next = moveTabToPane(l, moved.id, target.focusedPaneId, edge, ids());
    expect(next.tabs).toHaveLength(1);
    const tab = must(next.tabs[0]);
    expect(tab.id).toBe(target.id);
    expect(next.activeTabId).toBe(target.id);
    expect(tab.focusedPaneId).toBe(moved.focusedPaneId);
    expect(tab.root).toMatchObject({ type: 'split', direction, ratio: 0.5 });
    const split = tab.root as Extract<LayoutNode, { type: 'split' }>;
    const [m, t] = side === 'first' ? [split.first, split.second] : [split.second, split.first];
    expect(m).toBe(moved.root);
    expect(t).toBe(target.root);
  });

  it('moves a whole split tree', () => {
    let l = twoTabs();
    l = { ...l, activeTabId: second(l) };
    l = splitFocused(l, 'row', ids());
    const moved = must(l.tabs[1]);
    const next = moveTabToPane(l, moved.id, must(l.tabs[0]).focusedPaneId, 'right', ids());
    expect(panesOf(must(next.tabs[0]).root)).toHaveLength(3);
  });

  it('ignores self-drops and unknown ids', () => {
    const l = twoTabs();
    const t = must(l.tabs[0]);
    expect(moveTabToPane(l, t.id, t.focusedPaneId, 'left')).toBe(l);
    expect(moveTabToPane(l, 'nope', t.focusedPaneId, 'left')).toBe(l);
    expect(moveTabToPane(l, first(l), 'nope', 'left')).toBe(l);
  });
});
