import { describe, expect, it } from 'vitest';
import { pickVersions } from './versions';

describe('pickVersions', () => {
  it('exposes only electron, chrome and node versions', () => {
    const picked = pickVersions({
      electron: '45.0.0',
      chrome: '140.0.0.0',
      node: '24.0.0',
      openssl: '3.0.0',
    });
    expect(picked).toEqual({ electron: '45.0.0', chrome: '140.0.0.0', node: '24.0.0' });
    expect(Object.isFrozen(picked)).toBe(true);
  });

  it('falls back to "unknown" for missing entries', () => {
    expect(pickVersions({})).toEqual({ electron: 'unknown', chrome: 'unknown', node: 'unknown' });
  });
});
