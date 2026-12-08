import type { SessionInfo } from '@forge/protocol';
import { describe, expect, it } from 'vitest';
import { applySessionEvent, useApp } from './app';

const info: SessionInfo = {
  id: 's1',
  title: 'zsh',
  size: { cols: 80, rows: 24 },
  state: { kind: 'running' },
  pid: 123,
  createdAtMs: 1,
};

describe('applySessionEvent', () => {
  it('tracks the session lifecycle', () => {
    let s = applySessionEvent({}, { kind: 'sessionCreated', info });
    expect(s['s1']).toEqual(info);
    s = applySessionEvent(s, { kind: 'sessionTitleChanged', id: 's1', title: 'vim' });
    expect(s['s1']?.title).toBe('vim');
    s = applySessionEvent(s, { kind: 'sessionExited', id: 's1', code: 2 });
    expect(s['s1']?.state).toEqual({ kind: 'exited', code: 2 });
    expect(s['s1']?.pid).toBeUndefined();
    s = applySessionEvent(s, { kind: 'sessionClosed', id: 's1' });
    expect(s).toEqual({});
  });

  it('leaves sessions alone when a channel is detached', () => {
    const s = applySessionEvent({}, { kind: 'sessionCreated', info });
    expect(
      applySessionEvent(s, {
        kind: 'sessionDetached',
        id: 's1',
        channel: 3,
        reason: 'slowConsumer',
      }),
    ).toBe(s);
  });

  it('ignores events for unknown sessions', () => {
    const s = {};
    expect(applySessionEvent(s, { kind: 'sessionExited', id: 'x' })).toBe(s);
  });
});

describe('agent-owned sessions', () => {
  it('are not user sessions, so they never restore into plain panes', async () => {
    const { userSessionIds, isUserSession } = await import('./app');
    const { reconcileSessions } = await import('../layout/tree');
    const owned: SessionInfo = { ...info, id: 's-agent', owner: 'agent-1' };
    expect(isUserSession(info)).toBe(true);
    expect(isUserSession(owned)).toBe(false);
    const live = userSessionIds([info, owned]);
    expect([...live]).toEqual(['s1']);
    // A stale layout that shows the agent's session in a plain pane gets a fresh shell instead.
    const layout = {
      tabs: [
        {
          id: 't1',
          focusedPaneId: 'p1',
          root: {
            type: 'split' as const,
            id: 'x',
            direction: 'row' as const,
            ratio: 0.5,
            first: { type: 'pane' as const, id: 'p1', sessionId: 's1' },
            second: { type: 'pane' as const, id: 'p2', sessionId: 's-agent' },
          },
        },
      ],
      activeTabId: 't1',
    };
    const next = reconcileSessions(layout, live);
    const root = next.tabs[0]?.root;
    expect(root?.type === 'split' && root.first).toEqual({
      type: 'pane',
      id: 'p1',
      sessionId: 's1',
    });
    expect(root?.type === 'split' && root.second).toEqual({ type: 'pane', id: 'p2' });
  });
});

describe('overlays', () => {
  it('track the inbox slide-over and the control room independently', () => {
    expect(useApp.getState().inboxOpen).toBe(false);
    useApp.getState().setInboxOpen(true);
    useApp.getState().setControlRoomOpen(true);
    expect(useApp.getState().inboxOpen).toBe(true);
    expect(useApp.getState().controlRoomOpen).toBe(true);
    useApp.getState().setInboxOpen(false);
    useApp.getState().setControlRoomOpen(false);
  });
});
