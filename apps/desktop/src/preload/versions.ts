import type { ForgeVersions } from '../shared/bridge';

type ProcessVersions = Readonly<Record<string, string | undefined>>;

/** Picks the versions we expose to the renderer; never leaks the whole `process.versions`. */
export function pickVersions(versions: ProcessVersions): ForgeVersions {
  return Object.freeze({
    electron: versions['electron'] ?? 'unknown',
    chrome: versions['chrome'] ?? 'unknown',
    node: versions['node'] ?? 'unknown',
  });
}
