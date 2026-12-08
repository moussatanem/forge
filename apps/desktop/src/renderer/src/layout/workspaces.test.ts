import { describe, expect, it } from 'vitest';
import { must } from '../testing/must';
import { addTab, EMPTY_LAYOUT, panesOf, serializeLayout, type IdGen } from './tree';
import {
  activeLayout,
  closeWorkspace,
  EMPTY_WORKSPACES,
  migrateV1,
  openTabIn,
  parseStoredLayout,
  reconcileAllSessions,
  serializeWorkspaces,
  SHELLS,
  switchWorkspace,
  updateAll,
  workspaceKeys,
  worktreeKey,
  worktreePathOf,
  type WorkspacesState,
} from './workspaces';

function ids(prefix = 'i'): IdGen {
  let n = 0;
  return () => `${prefix}${String(++n)}`;
}

const WT = worktreeKey('/repo/wt-a');

function sample(): WorkspacesState {
  let ws = openTabIn(EMPTY_WORKSPACES, SHELLS, { kind: 'terminal' }, { ids: ids('s') });
  ws = openTabIn(ws, WT, { kind: 'agent', agentId: 'ag1' }, { ids: ids('w') });
  return ws;
}

describe('workspace keys', () => {
  it('round-trips worktree paths', () => {
    expect(worktreePathOf(WT)).toBe('/repo/wt-a');
    expect(worktreePathOf(SHELLS)).toBeNull();
  });
});

describe('openTabIn', () => {
  it('activates the workspace by default', () => {
    const ws = sample();
    expect(ws.active).toBe(WT);
    expect(activeLayout(ws).tabs).toHaveLength(1);
  });

  it('keeps the active workspace with activate: false', () => {
    const base = openTabIn(EMPTY_WORKSPACES, SHELLS, { kind: 'terminal' }, { ids: ids('s') });
    const ws = openTabIn(base, WT, { kind: 'terminal' }, { activate: false, ids: ids('w') });
    expect(ws.active).toBe(SHELLS);
    expect(ws.workspaces[WT]?.tabs).toHaveLength(1);
    expect(ws.workspaces[SHELLS]).toBe(base.workspaces[SHELLS]);
  });

  it('builds diff panes', () => {
    const ws = openTabIn(
      EMPTY_WORKSPACES,
      WT,
      { kind: 'diff', worktreePath: '/repo/wt-a', base: 'main' },
      { ids: ids() },
    );
    expect(panesOf(must(activeLayout(ws).tabs[0]).root)[0]).toMatchObject({
      kind: 'diff',
      base: 'main',
    });
  });
});

describe('closeWorkspace', () => {
  it('removes a worktree workspace, returns its panes and falls back to shells', () => {
    const { state, closed } = closeWorkspace(sample(), WT);
    expect(closed).toHaveLength(1);
    expect(state.workspaces[WT]).toBeUndefined();
    expect(state.active).toBe(SHELLS);
  });

  it('empties shells instead of removing it', () => {
    const { state, closed } = closeWorkspace(sample(), SHELLS);
    expect(closed).toHaveLength(1);
    expect(state.workspaces[SHELLS]).toBe(EMPTY_LAYOUT);
    expect(state.active).toBe(WT);
  });

  it('is a no-op for unknown workspaces', () => {
    const ws = sample();
    expect(closeWorkspace(ws, worktreeKey('/nope')).state).toBe(ws);
  });
});

describe('reconcileAllSessions', () => {
  it('drops dead sessions in every workspace', () => {
    let ws = sample();
    ws = updateAll(ws, (l) => ({
      ...l,
      tabs: l.tabs.map((t) =>
        t.root.type === 'pane' && t.root.kind === undefined
          ? { ...t, root: { ...t.root, sessionId: 'dead' } }
          : t,
      ),
    }));
    expect(panesOf(must(ws.workspaces[SHELLS]?.tabs[0]).root)[0]).toMatchObject({
      sessionId: 'dead',
    });
    const next = reconcileAllSessions(ws, new Set());
    expect(JSON.stringify(next)).not.toContain('dead');
    expect(reconcileAllSessions(next, new Set())).toBe(next);
  });
});

describe('persistence', () => {
  it('round-trips v2', () => {
    const ws = sample();
    const back = parseStoredLayout(JSON.parse(JSON.stringify(serializeWorkspaces(ws))));
    expect(back).toEqual(ws);
  });

  it('migrates v1 into shells without losing tabs', () => {
    let l = addTab(EMPTY_LAYOUT, ids('a'));
    l = addTab(l, ids('b'));
    const stored: unknown = JSON.parse(JSON.stringify(serializeLayout(l)));
    const ws = must(parseStoredLayout(stored));
    expect(ws).toEqual(migrateV1(l));
    expect(ws.active).toBe(SHELLS);
    expect(ws.workspaces[SHELLS]?.tabs).toHaveLength(2);
    expect(workspaceKeys(ws)).toEqual([SHELLS]);
  });

  it('rejects ids duplicated across workspaces', () => {
    let ws = openTabIn(EMPTY_WORKSPACES, SHELLS, { kind: 'terminal' }, { ids: ids('x') });
    ws = openTabIn(ws, WT, { kind: 'terminal' }, { ids: ids('x') });
    expect(parseStoredLayout(JSON.parse(JSON.stringify(serializeWorkspaces(ws))))).toBeNull();
  });

  it('rejects garbage, bad keys and unknown versions', () => {
    expect(parseStoredLayout(null)).toBeNull();
    expect(parseStoredLayout({ version: 3 })).toBeNull();
    expect(
      parseStoredLayout({ version: 2, workspaces: { 'wt:relative': { tabs: [] } } }),
    ).toBeNull();
    expect(parseStoredLayout({ version: 2, workspaces: { bogus: { tabs: [] } } })).toBeNull();
  });

  it('falls back to shells for an unknown active key', () => {
    const doc = { ...serializeWorkspaces(sample()), active: 'wt:/gone' };
    expect(must(parseStoredLayout(JSON.parse(JSON.stringify(doc)))).active).toBe(SHELLS);
  });

  it('switchWorkspace keeps trees', () => {
    const ws = sample();
    const back = switchWorkspace(ws, SHELLS);
    expect(back.workspaces).toBe(ws.workspaces);
  });
});
