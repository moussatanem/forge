// Pure and RPC-level logic of the recorder views: rewind confirm flow, fork submit, export
// warning, blame range mapping. No React; the components only render these states.
import {
  ErrorCode,
  type BlameOrigin,
  type BlameResult,
  type RecorderForkParams,
  type RecorderForkResult,
  type RecorderExportResult,
  type RewindPreview,
  type RewindResult,
  type RunId,
} from '@forge/protocol';
import type { ForgeBridge } from '../../../shared/bridge';
import { call, DaemonError } from '../daemon';
import { useAgents } from '../store/agents';
import { openAgentTab } from '../sidebar/controller';

function msg(err: unknown): string {
  return err instanceof Error ? err.message : String(err);
}

// ---------------------------------------------------------------------------------------------
// Rewind

export type RewindState =
  | { readonly kind: 'loading' }
  | {
      readonly kind: 'preview';
      readonly preview: RewindPreview;
      /** Why the preview was reloaded (the tree changed since the last one). */
      readonly notice?: string;
    }
  | { readonly kind: 'rewinding'; readonly preview: RewindPreview }
  | { readonly kind: 'done'; readonly result: RewindResult }
  | { readonly kind: 'error'; readonly message: string };

export const CONFLICT_NOTICE =
  'The files changed since this preview was made. Review the new list before confirming.';

/** Fetches the preview; the token it carries names the work tree state it describes. */
export async function loadRewindPreview(
  runId: RunId,
  seq: number,
  bridge?: ForgeBridge,
  notice?: string,
): Promise<RewindState> {
  try {
    const preview = await call('recorder.rewindPreview', { runId, seq }, bridge);
    return { kind: 'preview', preview, ...(notice !== undefined && { notice }) };
  } catch (err) {
    return { kind: 'error', message: msg(err) };
  }
}

/** True when the preview forbids confirming (a live agent is working in the directory). */
export function rewindBlocked(p: RewindPreview): boolean {
  return p.blockedBy !== undefined;
}

/**
 * Confirms with the preview's token. A stale token (RewindConflict) reloads the preview instead
 * of retrying with it; an agent that is busy (InvalidAgentState) is reported as is.
 */
export async function confirmRewind(
  runId: RunId,
  seq: number,
  preview: RewindPreview,
  bridge?: ForgeBridge,
): Promise<RewindState> {
  try {
    const result = await call(
      'recorder.rewind',
      { runId, seq, confirmToken: preview.confirmToken },
      bridge,
    );
    return { kind: 'done', result };
  } catch (err) {
    if (err instanceof DaemonError && err.code === ErrorCode.RewindConflict) {
      return loadRewindPreview(runId, seq, bridge, CONFLICT_NOTICE);
    }
    if (err instanceof DaemonError && err.code === ErrorCode.InvalidAgentState) {
      return {
        kind: 'error',
        message: `The agent is working in this directory. Stop it or wait until it is idle, then try again. (${err.message})`,
      };
    }
    return { kind: 'error', message: msg(err) };
  }
}

// ---------------------------------------------------------------------------------------------
// Fork

export interface ForkInput {
  readonly runId: RunId;
  readonly seq: number;
  readonly harnessId: string | null;
  readonly name: string;
  readonly instruction: string;
  readonly allowNpx: boolean;
}

export function forkParams(i: ForkInput): RecorderForkParams {
  return {
    runId: i.runId,
    seq: i.seq,
    ...(i.harnessId !== null && { harnessId: i.harnessId }),
    ...(i.name.trim() !== '' && { name: i.name.trim() }),
    ...(i.instruction.trim() !== '' && { prompt: i.instruction.trim() }),
    ...(i.allowNpx && { allowNpx: true }),
  };
}

/**
 * Forks, registers the new agent and opens its tab (in the fork's worktree workspace). The
 * result is returned so the dialog can show `primerPath` when the harness took no first prompt.
 */
export async function submitFork(
  input: ForkInput,
  bridge?: ForgeBridge,
): Promise<RecorderForkResult> {
  const result = await call('recorder.fork', forkParams(input), bridge);
  const info = result.agent;
  // The agentCreated event may arrive after the reply; the reply is authoritative.
  useAgents.getState().apply((d) =>
    d.agents[info.id] !== undefined
      ? d
      : {
          ...d,
          agents: { ...d.agents, [info.id]: info },
          lastSeen: { ...d.lastSeen, [info.id]: Date.now() },
        },
  );
  openAgentTab(info.id, { first: true });
  return result;
}

// ---------------------------------------------------------------------------------------------
// Export

const SENSITIVE_BASENAME = [
  /^\.env(\..*)?$/i,
  /^\.npmrc$/i,
  /^\.netrc$/i,
  /^id_(rsa|dsa|ecdsa|ed25519)(\.pub)?$/i,
  /\.(pem|key|p12|pfx|jks|keystore)$/i,
  /^credentials(\..*)?$/i,
  /secret/i,
];

/** Paths whose names suggest secrets (`.env*`, private keys, credentials). */
export function sensitivePaths(paths: Iterable<string>): string[] {
  const out = new Set<string>();
  for (const p of paths) {
    const base = p.split('/').at(-1) ?? p;
    if (SENSITIVE_BASENAME.some((re) => re.test(base))) out.add(p);
  }
  return [...out].sort();
}

export async function exportRun(runId: RunId, bridge?: ForgeBridge): Promise<RecorderExportResult> {
  return call('recorder.export', { runId }, bridge);
}

// ---------------------------------------------------------------------------------------------
// Blame

/** Origin of a 1-based line, or null when no range covers it. */
export function lineOrigin(
  blame: BlameResult,
  line: number,
): { readonly index: number; readonly origin: BlameOrigin; readonly first: boolean } | null {
  // Ranges are consecutive and ordered: binary search.
  let lo = 0;
  let hi = blame.ranges.length - 1;
  while (lo <= hi) {
    const mid = (lo + hi) >> 1;
    const r = blame.ranges[mid];
    if (r === undefined) return null;
    if (line < r.start) hi = mid - 1;
    else if (line > r.end) lo = mid + 1;
    else {
      const origin = blame.origins[r.origin];
      return origin === undefined ? null : { index: r.origin, origin, first: line === r.start };
    }
  }
  return null;
}

/** Short label of an origin for a gutter chip. */
export function originLabel(o: BlameOrigin): string {
  switch (o.type) {
    case 'step':
      return `${o.agentName} #${String(o.seq)}`;
    case 'base':
      return 'base';
    case 'unrecorded':
      return 'unrecorded';
  }
}

/** Tooltip: the step title and the prompt that led to it. */
export function originTitle(o: BlameOrigin): string {
  if (o.type !== 'step') return o.type === 'base' ? 'From the base commit' : 'Not recorded';
  const parts = [`${o.agentName} (${o.harnessId}), step ${String(o.seq)}: ${o.title}`];
  if (o.prompt !== undefined) parts.push(`Prompt: ${o.prompt}`);
  if (o.reasoning !== undefined) parts.push(`Reasoning: ${o.reasoning}`);
  return parts.join('\n');
}
