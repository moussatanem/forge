import { describe, expect, it } from 'vitest';
import { detachText, errorText, exitText } from './status-text';

describe('pane overlay texts', () => {
  it('tells a failed re-attach from a failed start', () => {
    expect(errorText({ kind: 'error', op: 'start', message: 'boom' })).toBe(
      'Cannot start a session: boom',
    );
    expect(errorText({ kind: 'error', op: 'reattach', message: 'boom' })).toBe(
      'Cannot reattach to the session, retrying: boom',
    );
  });

  it('describes exits and detaches', () => {
    expect(exitText({ kind: 'exited', code: 2 })).toBe('Process exited with code 2');
    expect(exitText({ kind: 'exited', signal: 'SIGKILL' })).toBe('Process killed by SIGKILL');
    expect(exitText({ kind: 'exited' })).toBe('Process ended');
    expect(detachText({ kind: 'detached', reason: 'slowConsumer' })).toMatch(/fell behind/);
  });
});
