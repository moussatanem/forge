import type { PaneStatus } from '../store/app';

/** Overlay text for an ended session. */
export function exitText(s: Extract<PaneStatus, { kind: 'exited' }>): string {
  if (s.code !== undefined) return `Process exited with code ${String(s.code)}`;
  if (s.signal !== undefined) return `Process killed by ${s.signal}`;
  return 'Process ended';
}

/** Overlay text for a pane the daemon detached. */
export function detachText(s: Extract<PaneStatus, { kind: 'detached' }>): string {
  return s.reason === 'slowConsumer'
    ? 'This pane fell behind the output: reattaching'
    : 'Detached from the session';
}

/** Overlay text for a failed start or a failed re-attach (the latter is retried on its own). */
export function errorText(s: Extract<PaneStatus, { kind: 'error' }>): string {
  return s.op === 'reattach'
    ? `Cannot reattach to the session, retrying: ${s.message}`
    : `Cannot start a session: ${s.message}`;
}
