import { ErrorCode } from '@forge/protocol';
import type { ForgeVersions } from '../../shared/bridge';
import { DaemonError } from './daemon';

export function formatVersions(v: ForgeVersions): string {
  return `Electron ${v.electron} · Chromium ${v.chrome} · Node ${v.node}`;
}

/** Status-bar text for a failed layout save (`ui.state.set`). */
export function saveErrorNotice(err: unknown): string {
  if (err instanceof DaemonError && err.code === ErrorCode.LimitExceeded) {
    return `Layout not saved: too large for the daemon (${err.message})`;
  }
  return `Layout not saved: ${err instanceof Error ? err.message : String(err)}`;
}
