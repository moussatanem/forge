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
  type IdGen,
  type LayoutNode,
} from './tree';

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
