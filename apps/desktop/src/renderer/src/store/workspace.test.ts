import type { AgentInfo, Event as DaemonEvent, WorktreeEntry } from '@forge/protocol';
import { describe, expect, it } from 'vitest';
import { SHELLS, worktreeKey } from '../layout/workspaces';
import {
  agentWorkspaceKey,
  applyWorktreeList,
  clearUnread,
  EMPTY_WORKSPACE,
  loadProjects,
  markUnread,
  mergeStatus,
  pruneUnread,
  reduceWorkspaceEvent,
  unreadPathOf,
  upsertWorktree,
  type WorkspaceData,
} from './workspace';
import {
  DEMO_AGENT,
  FEATURE_WORKTREE,
  MAIN_WORKTREE,
  PROJECT,
  PROJECT_PATH,
} from '../testing/fixtures';

const loaded: WorkspaceData = applyWorktreeList(
  loadProjects(EMPTY_WORKSPACE, [PROJECT]),
  [MAIN_WORKTREE, FEATURE_WORKTREE],
  null,
  true,
);

function agent(workspace?: string): AgentInfo {
  return { ...DEMO_AGENT, ...(workspace === undefined ? {} : { workspace }) };
}

describe('reduceWorkspaceEvent', () => {
  it('adds, updates and removes projects and their worktrees', () => {
    let d = reduceWorkspaceEvent(EMPTY_WORKSPACE, { kind: 'projectAdded', project: PROJECT });
    expect(d.projects).toEqual([PROJECT]);
    // Adding twice keeps one entry.
    d = reduceWorkspaceEvent(d, { kind: 'projectAdded', project: { ...PROJECT, name: 'renamed' } });
    expect(d.projects).toHaveLength(1);
    expect(d.projects[0]?.name).toBe('renamed');

    d = reduceWorkspaceEvent(d, { kind: 'worktreeAdded', worktree: FEATURE_WORKTREE });
    expect(Object.keys(d.worktrees)).toEqual([FEATURE_WORKTREE.path]);
    d = reduceWorkspaceEvent(d, { kind: 'projectRemoved', path: PROJECT_PATH });
    expect(d.projects).toEqual([]);
    expect(d.worktrees).toEqual({});
  });

  it('follows a worktree from creating to ready and keeps its known change count', () => {
    const creating: WorktreeEntry = { ...FEATURE_WORKTREE, state: 'creating', opId: 'op1' };
    let d = reduceWorkspaceEvent(loaded, { kind: 'worktreeUpdated', worktree: creating });
    expect(d.worktrees[creating.path]?.state).toBe('creating');
    // The count was known before; an event without one does not erase it.
    expect(d.worktrees[creating.path]?.changedFiles).toBe(3);
    d = reduceWorkspaceEvent(d, {
      kind: 'worktreeUpdated',
      worktree: { ...FEATURE_WORKTREE, state: 'failed', error: 'git said no' },
    });
    expect(d.worktrees[creating.path]).toMatchObject({ state: 'failed', error: 'git said no' });
  });

  it('removes a worktree and ignores unknown or unrelated events', () => {
    const e: DaemonEvent = {
      kind: 'worktreeRemoved',
      project: PROJECT_PATH,
      path: FEATURE_WORKTREE.path,
    };
    const d = reduceWorkspaceEvent(loaded, e);
    expect(d.worktrees[FEATURE_WORKTREE.path]).toBeUndefined();
    expect(reduceWorkspaceEvent(d, e)).toBe(d);
    expect(reduceWorkspaceEvent(d, { kind: 'resync', topics: ['workspace'] })).toBe(d);
  });
});

describe('applyWorktreeList and mergeStatus', () => {
  it('replaces only the scoped project and keeps counts when the list has no status', () => {
    const other: WorktreeEntry = { ...MAIN_WORKTREE, project: '/other', path: '/other' };
    const d = applyWorktreeList(loaded, [other], '/other', false);
    // The other project's list leaves this project's worktrees alone.
    expect(Object.keys(d.worktrees).sort()).toEqual(
      ['/other', MAIN_WORKTREE.path, FEATURE_WORKTREE.path].sort(),
    );
    const noCount: WorktreeEntry = { ...FEATURE_WORKTREE };
    delete noCount.changedFiles;
    const again = applyWorktreeList(d, [MAIN_WORKTREE, noCount], PROJECT_PATH, false);
    expect(again.worktrees[FEATURE_WORKTREE.path]?.changedFiles).toBe(3);
    // A list that no longer names a worktree drops it.
    const gone = applyWorktreeList(again, [MAIN_WORKTREE], PROJECT_PATH, true);
    expect(gone.worktrees[FEATURE_WORKTREE.path]).toBeUndefined();
  });

  it('merges counts without touching other fields, and is a no-op when nothing changed', () => {
    const creatingNow: WorkspaceData = upsertWorktree(loaded, {
      ...FEATURE_WORKTREE,
      state: 'removing',
    });
    const merged = mergeStatus(creatingNow, [{ ...FEATURE_WORKTREE, changedFiles: 0 }]);
    expect(merged.worktrees[FEATURE_WORKTREE.path]).toMatchObject({
      state: 'removing',
      changedFiles: 0,
    });
    expect(mergeStatus(merged, [{ ...FEATURE_WORKTREE, changedFiles: 0 }])).toBe(merged);
  });
});

describe('unread marks', () => {
  it('marks a workspace that is not on screen, never the active one', () => {
    expect(markUnread({}, '/wt/a', '/wt/b')).toEqual({ '/wt/a': true });
    const none = {};
    expect(markUnread(none, '/wt/a', '/wt/a')).toBe(none);
    expect(markUnread(none, null, '/wt/a')).toBe(none);
  });

  it('is stable when already marked and clears on switch', () => {
    const u = markUnread({}, '/wt/a', null);
    expect(markUnread(u, '/wt/a', null)).toBe(u);
    expect(clearUnread(u, '/wt/a')).toEqual({});
    expect(clearUnread(u, '/wt/zzz')).toBe(u);
    expect(clearUnread(u, null)).toBe(u);
  });

  it('prunes marks of worktrees that are gone', () => {
    const u = { '/wt/a': true, '/wt/b': true } as const;
    expect(pruneUnread(u, { '/wt/a': 1 })).toEqual({ '/wt/a': true });
    expect(pruneUnread(u, { '/wt/a': 1, '/wt/b': 1 })).toBe(u);
  });

  it('finds the workspace an agent event is about', () => {
    const agents = { [DEMO_AGENT.id]: agent('/wt/a') };
    expect(unreadPathOf({ kind: 'agentUpdate', id: DEMO_AGENT.id } as DaemonEvent, agents)).toBe(
      '/wt/a',
    );
    expect(
      unreadPathOf({ kind: 'agentStatusChanged', id: DEMO_AGENT.id, status: 'idle' }, agents),
    ).toBe('/wt/a');
    expect(unreadPathOf({ kind: 'agentCreated', info: agent('/wt/c') }, {})).toBe('/wt/c');
    expect(unreadPathOf({ kind: 'agentUpdate', id: 'nobody' } as DaemonEvent, agents)).toBeNull();
    expect(unreadPathOf({ kind: 'sessionClosed', id: 's' }, agents)).toBeNull();
  });
});

describe('agentWorkspaceKey', () => {
  it('uses the worktree when the sidebar knows it, else shells', () => {
    expect(agentWorkspaceKey(agent(FEATURE_WORKTREE.path), loaded.worktrees)).toBe(
      worktreeKey(FEATURE_WORKTREE.path),
    );
    expect(agentWorkspaceKey(agent('/unknown/repo'), loaded.worktrees)).toBe(SHELLS);
    expect(agentWorkspaceKey(agent(), loaded.worktrees)).toBe(SHELLS);
  });
});
