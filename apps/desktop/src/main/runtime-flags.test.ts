import { describe, expect, it } from 'vitest';
import { navigationAllowed, runtimeFlags } from './runtime-flags';

describe('runtimeFlags', () => {
  const env = { ELECTRON_RENDERER_URL: 'http://localhost:5173', FORGE_E2E: '1' };

  it('honors dev and test switches in unpackaged builds', () => {
    expect(runtimeFlags(env, false)).toEqual({
      isDev: true,
      devUrl: 'http://localhost:5173',
      e2e: true,
      headless: true,
    });
    expect(runtimeFlags({ FORGE_HEADLESS: '1' }, false)).toEqual({
      isDev: false,
      devUrl: undefined,
      e2e: false,
      headless: true,
    });
    expect(runtimeFlags({}, false).headless).toBe(false);
  });

  it('ignores every switch in packaged builds', () => {
    expect(runtimeFlags({ ...env, FORGE_HEADLESS: '1' }, true)).toEqual({
      isDev: false,
      devUrl: undefined,
      e2e: false,
      headless: false,
    });
  });
});

describe('navigationAllowed', () => {
  const dev = 'http://localhost:5173';

  it('allows the dev server origin only', () => {
    expect(navigationAllowed(dev, 'http://localhost:5173/')).toBe(true);
    expect(navigationAllowed(dev, 'http://localhost:5173/index.html#x')).toBe(true);
  });

  it('rejects look-alike prefixes and other origins', () => {
    expect(navigationAllowed(dev, 'http://localhost:51730/')).toBe(false);
    expect(navigationAllowed(dev, 'http://localhost:5173.evil.test/')).toBe(false);
    expect(navigationAllowed(dev, 'http://localhost:5173@evil.test/')).toBe(false);
    expect(navigationAllowed(dev, 'https://localhost:5173/')).toBe(false);
    expect(navigationAllowed(dev, 'not a url')).toBe(false);
  });

  it('rejects everything outside dev', () => {
    expect(navigationAllowed(undefined, 'http://localhost:5173/')).toBe(false);
    expect(navigationAllowed('file:///app/index.html', 'file:///app/index.html')).toBe(false);
  });
});
