import { ErrorCode, type GitErrorData, type HarnessUnavailableData } from '@forge/protocol';
import { DaemonError } from '../daemon';

function dataOf(err: unknown, code: number): Record<string, unknown> | null {
  if (!(err instanceof DaemonError) || err.code !== code) return null;
  const d: unknown = err.data;
  if (typeof d !== 'object' || d === null || Array.isArray(d)) return null;
  return d as Record<string, unknown>;
}

function str(v: unknown): string | undefined {
  return typeof v === 'string' && v !== '' ? v : undefined;
}

/**
 * The `HarnessUnavailableData` of a HarnessUnavailable (-32011) response; null for any other
 * error. Data arrives untyped over IPC, so every field is checked: a missing `harnessId` is
 * empty and a missing `reason` falls back to the error message.
 */
export function harnessUnavailableOf(err: unknown): HarnessUnavailableData | null {
  if (!(err instanceof DaemonError) || err.code !== ErrorCode.HarnessUnavailable) return null;
  const d = dataOf(err, ErrorCode.HarnessUnavailable);
  const out: HarnessUnavailableData = {
    harnessId: str(d?.['harnessId']) ?? '',
    reason: str(d?.['reason']) ?? err.message,
  };
  const installHint = str(d?.['installHint']);
  const alternative = str(d?.['alternative']);
  if (installHint !== undefined) out.installHint = installHint;
  if (alternative !== undefined) out.alternative = alternative;
  return out;
}

/** `installHint` carried by a HarnessUnavailable error's data, if any. */
export function installHintOf(err: unknown): string | null {
  return harnessUnavailableOf(err)?.installHint ?? null;
}

/** The `GitErrorData` of a GitError response (empty when absent or malformed). */
export function gitErrorOf(err: unknown): GitErrorData | null {
  if (!(err instanceof DaemonError) || err.code !== ErrorCode.GitError) return null;
  const d = dataOf(err, ErrorCode.GitError);
  const out: GitErrorData = {};
  const stderr = d?.['stderr'];
  const dirty = d?.['dirty'];
  if (typeof stderr === 'string' && stderr !== '') out.stderr = stderr;
  if (Array.isArray(dirty)) out.dirty = dirty.filter((p): p is string => typeof p === 'string');
  return out;
}

/**
 * User-facing text of a failed daemon call. A LimitExceeded (-32008) reply (too many agents, a
 * prompt or a response over the daemon's limits) says so explicitly.
 */
export function errorText(err: unknown): string {
  const msg = err instanceof Error ? err.message : String(err);
  if (err instanceof DaemonError && err.code === ErrorCode.LimitExceeded) {
    return `Limit reached: ${msg}`;
  }
  return msg;
}
