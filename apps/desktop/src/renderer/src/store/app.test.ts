import type { SessionInfo } from '@forge/protocol';
import { describe, expect, it } from 'vitest';
import { applySessionEvent } from './app';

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
