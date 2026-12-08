import type { ForgeVersions } from '../../shared/bridge';

export function formatVersions(v: ForgeVersions): string {
  return `Electron ${v.electron} · Chromium ${v.chrome} · Node ${v.node}`;
}
