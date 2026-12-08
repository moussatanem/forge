import { describe, expect, it } from 'vitest';
import { formatVersions } from './format';

describe('formatVersions', () => {
  it('renders a single human-readable line', () => {
    expect(formatVersions({ electron: '45.0.0', chrome: '140.0.0.0', node: '24.0.0' })).toBe(
      'Electron 45.0.0 · Chromium 140.0.0.0 · Node 24.0.0',
    );
  });
});
