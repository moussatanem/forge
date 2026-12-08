// Display helpers for agent and inbox views. Pure, so they can be unit-tested.
import type {
  AgentInfo,
  AgentStatus,
  HarnessInfo,
  PlanEntry,
  ToolCallStatus,
  ToolKind,
} from '@forge/protocol';

/** `done/total` for a plan. */
export function planProgress(entries: readonly PlanEntry[]): string {
  const done = entries.filter((e) => e.status === 'completed').length;
  return `${String(done)}/${String(entries.length)}`;
}

/** Compact elapsed time: `now`, `12s`, `4m`, `3h`, `2d`. */
export function shortDuration(ms: number): string {
  const s = Math.max(0, Math.floor(ms / 1000));
  if (s < 5) return 'now';
  if (s < 60) return `${String(s)}s`;
  const m = Math.floor(s / 60);
  if (m < 60) return `${String(m)}m`;
  const h = Math.floor(m / 60);
  if (h < 48) return `${String(h)}h`;
  return `${String(Math.floor(h / 24))}d`;
}

/** Longer elapsed time for "blocked for": `45s`, `3m 05s`, `1h 02m`. */
export function blockedFor(ms: number): string {
  const s = Math.max(0, Math.floor(ms / 1000));
  if (s < 60) return `${String(s)}s`;
  const m = Math.floor(s / 60);
  if (m < 60) return `${String(m)}m ${String(s % 60).padStart(2, '0')}s`;
  const h = Math.floor(m / 60);
  return `${String(h)}h ${String(m % 60).padStart(2, '0')}m`;
}

/** `path` relative to `base` when strictly inside it, else unchanged. */
export function relPath(path: string, base: string | undefined): string {
  if (base === undefined || base === '') return path;
  const b = base.endsWith('/') ? base.slice(0, -1) : base;
  return path.startsWith(`${b}/`) ? path.slice(b.length + 1) : path;
}

/** Keeps the last `segments` segments of a long path: `…/a/b/c`. */
export function shortPath(path: string, segments = 3): string {
  const parts = path.split('/').filter((p) => p !== '');
  if (parts.length <= segments) return path;
  return `…/${parts.slice(-segments).join('/')}`;
}

export const STATUS_LABEL: Readonly<Record<AgentStatus, string>> = {
  starting: 'Starting',
  working: 'Working',
  waitingInput: 'Waiting for input',
  waitingApproval: 'Needs approval',
  idle: 'Idle',
  error: 'Error',
  done: 'Done',
};

/** Text color class per status (calm, distinct; see index.css). */
export const STATUS_TEXT: Readonly<Record<AgentStatus, string>> = {
  starting: 'text-st-starting',
  working: 'text-st-working',
  waitingInput: 'text-st-input',
  waitingApproval: 'text-st-approval',
  idle: 'text-st-idle',
  error: 'text-st-error',
  done: 'text-st-done',
};

export const STATUS_DOT: Readonly<Record<AgentStatus, string>> = {
  starting: 'bg-st-starting',
  working: 'bg-st-working',
  waitingInput: 'bg-st-input',
  waitingApproval: 'bg-st-approval',
  idle: 'bg-st-idle',
  error: 'bg-st-error',
  done: 'bg-st-done',
};

/** Can the user send a prompt now? */
export function canPrompt(status: AgentStatus): boolean {
  return status === 'idle' || status === 'waitingInput';
}

/** Is a turn running that Interrupt (agent.cancel) would stop? */
export function isBusy(status: AgentStatus): boolean {
  return status === 'working' || status === 'waitingApproval' || status === 'starting';
}

/** Has the agent ended (no more prompts)? */
export function isEnded(status: AgentStatus): boolean {
  return status === 'done' || status === 'error';
}

export const TOOL_KIND_LABEL: Readonly<Record<ToolKind, string>> = {
  read: 'Read',
  edit: 'Edit',
  delete: 'Delete',
  move: 'Move',
  search: 'Search',
  execute: 'Run',
  think: 'Think',
  fetch: 'Fetch',
  switchMode: 'Mode',
  other: 'Tool',
};

export const TOOL_STATUS_LABEL: Readonly<Record<ToolCallStatus, string>> = {
  pending: 'Pending',
  inProgress: 'Running',
  completed: 'Done',
  failed: 'Failed',
};

export const TOOL_STATUS_TEXT: Readonly<Record<ToolCallStatus, string>> = {
  pending: 'text-faint',
  inProgress: 'text-st-working',
  completed: 'text-st-done',
  failed: 'text-st-error',
};

/** A terminal (PTY) agent: its live terminal is the main view (D-040). */
export function isTerminalAgent(info: AgentInfo): boolean {
  return info.capabilities.liveTerminal && info.sessionId !== undefined;
}

/** Status comes from output heuristics, not from the harness. */
export function isStatusEstimated(info: AgentInfo): boolean {
  return info.capabilities.liveTerminal && !info.capabilities.structuredUpdates;
}

/**
 * Can the prompt box send now? Terminal agents with a heuristic status accept a prompt whenever
 * they still run (the estimate may lag); others only when idle or waiting for input.
 */
export function canPromptAgent(info: AgentInfo): boolean {
  return isStatusEstimated(info) ? !isEnded(info.status) : canPrompt(info.status);
}

/** Views of an agent pane: terminal agents get Terminal | Activity, others the conversation. */
export type AgentView = 'terminal' | 'activity';

/** The view an agent pane shows: the requested one when it exists for this agent. */
export function agentPaneView(info: AgentInfo, requested: AgentView | undefined): AgentView {
  if (!isTerminalAgent(info)) return 'activity';
  return requested ?? 'terminal';
}

/** The last `n` lines of `text`, without trailing blank lines. */
export function lastLines(text: string, n: number): string {
  const lines = text.replace(/\s+$/, '').split('\n');
  return lines.slice(Math.max(0, lines.length - n)).join('\n');
}

/**
 * The harness to suggest in place of another: `id` is that harness's `alternative` (or the
 * `alternative` of a HarnessUnavailable error). Null unless it is listed and available now.
 * Never hard-coded: the daemon says which harness stands in for which.
 */
export function availableAlternative(
  list: readonly HarnessInfo[] | null,
  id: string | undefined,
): HarnessInfo | null {
  if (id === undefined || list === null) return null;
  return list.find((h) => h.id === id && h.available) ?? null;
}
