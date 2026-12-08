/** Process-level switches read once at startup. Pure, so it can be unit-tested. */
export interface RuntimeFlags {
  /** Dev server run: renderer loaded from `ELECTRON_RENDERER_URL`. */
  readonly isDev: boolean;
  /** The dev server URL, only set when `isDev`. */
  readonly devUrl: string | undefined;
  /** E2E run (`FORGE_E2E=1`): the renderer is loaded with `#e2e`. */
  readonly e2e: boolean;
  /** Never show the window; render offscreen (`FORGE_HEADLESS=1`, implied by e2e). */
  readonly headless: boolean;
}

/**
 * Test and dev switches only exist in unpackaged builds: a packaged app ignores
 * `ELECTRON_RENDERER_URL`, `FORGE_E2E` and `FORGE_HEADLESS`, whatever the environment says.
 */
export function runtimeFlags(env: NodeJS.ProcessEnv, isPackaged: boolean): RuntimeFlags {
  if (isPackaged) return { isDev: false, devUrl: undefined, e2e: false, headless: false };
  const rendererUrl = env['ELECTRON_RENDERER_URL'];
  const devUrl = rendererUrl !== undefined && rendererUrl !== '' ? rendererUrl : undefined;
  const e2e = env['FORGE_E2E'] === '1';
  return {
    isDev: devUrl !== undefined,
    devUrl,
    e2e,
    headless: e2e || env['FORGE_HEADLESS'] === '1',
  };
}

/** May the main frame navigate to `url`? Only within the dev server origin, and only in dev. */
export function navigationAllowed(devUrl: string | undefined, url: string): boolean {
  if (devUrl === undefined || !URL.canParse(devUrl) || !URL.canParse(url)) return false;
  const origin = new URL(devUrl).origin;
  // Opaque origins ("null", e.g. file: or data:) never match.
  return origin !== 'null' && new URL(url).origin === origin;
}
