import { describe, expect, it } from 'vitest';
import { ErrorCode } from '@forge/protocol';
import { DaemonError } from './daemon';
import { formatVersions, saveErrorNotice } from './format';

describe('formatVersions', () => {
  it('renders a single human-readable line', () => {
    expect(formatVersions({ electron: '45.0.0', chrome: '140.0.0.0', node: '24.0.0' })).toBe(
      'Electron 45.0.0 · Chromium 140.0.0.0 · Node 24.0.0',
    );
  });
});

describe('saveErrorNotice', () => {
  it('explains a daemon size limit', () => {
    expect(saveErrorNotice(new DaemonError(ErrorCode.LimitExceeded, 'value exceeds 1 MiB'))).toBe(
      'Layout not saved: too large for the daemon (value exceeds 1 MiB)',
    );
    expect(saveErrorNotice(new Error('boom'))).toBe('Layout not saved: boom');
  });
});
