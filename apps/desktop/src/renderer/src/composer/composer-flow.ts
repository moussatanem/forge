// The composer's flow (D-046): worktrees.create -> wait for the worktree to be ready ->
// agent.create in it -> open the agent's tab first in that workspace. The state machine is pure;
// `startFlow` / `startAgentStage` drive it through injected dependencies, so success, a failed
// worktree and a failed agent (worktree kept, never auto-deleted) are tested without a daemon.
import type { AgentCreateParams, WorktreeCreateParams, WorktreeEntry } from '@forge/protocol';

export type FlowState =
  | { readonly kind: 'editing' }
  | { readonly kind: 'creatingWorktree' }
  /** `worktree` is null when the agent runs in an existing folder (no worktree step). */
  | { readonly kind: 'startingAgent'; readonly worktree: string | null }
  | { readonly kind: 'done' }
  /** The worktree could not be created. `worktree`: the failed entry the daemon keeps listed. */
  | { readonly kind: 'failed'; readonly error: string; readonly worktree: string | null }
  /** The worktree exists and stays; only the agent did not start. */
  | { readonly kind: 'partial'; readonly worktree: string; readonly error: string };

export type FlowAction =
  | { readonly type: 'submit' }
  | { readonly type: 'worktreeReady'; readonly path: string | null }
  | { readonly type: 'worktreeFailed'; readonly error: string; readonly path: string | null }
  | { readonly type: 'agentFailed'; readonly error: string }
  | { readonly type: 'retryAgent' }
  | { readonly type: 'done' }
  | { readonly type: 'reset' };

export const INITIAL_FLOW: FlowState = { kind: 'editing' };

/** Busy states: the dialog cannot be closed or edited. */
export function isBusy(s: FlowState): boolean {
  return s.kind === 'creatingWorktree' || s.kind === 'startingAgent';
}

export function flowReduce(s: FlowState, a: FlowAction): FlowState {
  switch (a.type) {
    case 'submit':
      return s.kind === 'editing' ? { kind: 'creatingWorktree' } : s;
    case 'worktreeReady':
      return s.kind === 'creatingWorktree' ? { kind: 'startingAgent', worktree: a.path } : s;
    case 'worktreeFailed':
      return s.kind === 'creatingWorktree'
        ? { kind: 'failed', error: a.error, worktree: a.path }
        : s;
    case 'agentFailed':
      if (s.kind !== 'startingAgent') return s;
      // With a worktree the failure is partial: the worktree is kept. Without one nothing was made.
      return s.worktree === null
        ? { kind: 'editing' }
        : { kind: 'partial', worktree: s.worktree, error: a.error };
    case 'retryAgent':
      return s.kind === 'partial' ? { kind: 'startingAgent', worktree: s.worktree } : s;
    case 'done':
      return s.kind === 'startingAgent' ? { kind: 'done' } : s;
    case 'reset':
      return isBusy(s) ? s : INITIAL_FLOW;
  }
}

export interface FlowInput {
  /** `worktree`: make a new worktree of `project`; `folder`: run in an existing directory. */
  readonly mode: 'worktree' | 'folder';
  readonly project: string;
  readonly folder: string;
  /** Harness to start; null opens a plain terminal tab in the worktree. */
  readonly harnessId: string | null;
  readonly name: string;
  readonly branch: string;
  readonly base: string;
  readonly prompt: string;
  /** Argv of the `custom` harness. */
  readonly command?: readonly string[];
  readonly allowNpx: boolean;
}

export interface FlowDeps {
  createWorktree(params: WorktreeCreateParams): Promise<WorktreeEntry>;
  /** Resolves when the worktree is ready; rejects when it failed or never became ready. */
  awaitReady(path: string): Promise<WorktreeEntry>;
  createAgent(params: AgentCreateParams): Promise<string>;
  /** Opens the agent's tab; `worktree` is the workspace it was created for (null: its own). */
  openAgent(agentId: string, worktree: string | null): void;
  openTerminal(worktree: string): void;
}

function errMessage(err: unknown): string {
  return err instanceof Error ? err.message : String(err);
}

/** `workspace.worktrees.create` parameters: only the fields the user filled in. */
export function worktreeParams(input: FlowInput): WorktreeCreateParams {
  const name = input.name.trim();
  const branch = input.branch.trim();
  const base = input.base.trim();
  return {
    project: input.project,
    ...(name !== '' ? { name } : {}),
    ...(branch !== '' ? { branch } : {}),
    ...(base !== '' ? { base } : {}),
  };
}

/** `agent.create` parameters for the agent stage; `dir` is the worktree or folder it runs in. */
export function agentParams(input: FlowInput, harnessId: string, dir: string): AgentCreateParams {
  const name = input.name.trim();
  return {
    harnessId,
    location: { kind: 'dir', path: dir },
    ...(input.command !== undefined && input.command.length > 0
      ? { command: [...input.command] }
      : {}),
    ...(name !== '' ? { name } : {}),
    // Sent exactly as typed; only an all-blank prompt is left out.
    ...(input.prompt.trim() !== '' ? { prompt: input.prompt } : {}),
    ...(input.allowNpx ? { allowNpx: true } : {}),
  };
}

/** Second stage: start the agent (or open the terminal) in `dir`. */
export async function startAgentStage(
  deps: FlowDeps,
  input: FlowInput,
  worktree: string | null,
  dispatch: (a: FlowAction) => void,
): Promise<void> {
  const dir = worktree ?? input.folder;
  try {
    if (input.harnessId === null) {
      if (worktree === null) throw new Error('A terminal needs a worktree');
      deps.openTerminal(worktree);
    } else {
      const id = await deps.createAgent(agentParams(input, input.harnessId, dir));
      deps.openAgent(id, worktree);
    }
  } catch (err) {
    dispatch({ type: 'agentFailed', error: errMessage(err) });
    return;
  }
  dispatch({ type: 'done' });
}

/** Runs the whole flow from the form: worktree first (when asked), then the agent. */
export async function startFlow(
  deps: FlowDeps,
  input: FlowInput,
  dispatch: (a: FlowAction) => void,
): Promise<void> {
  dispatch({ type: 'submit' });
  if (input.mode === 'folder') {
    // No worktree step: jump straight to the agent.
    dispatch({ type: 'worktreeReady', path: null });
    await startAgentStage(deps, input, null, dispatch);
    return;
  }
  let path: string | null = null;
  try {
    const entry = await deps.createWorktree(worktreeParams(input));
    path = entry.path;
    const ready = entry.state === 'ready' ? entry : await deps.awaitReady(entry.path);
    path = ready.path;
  } catch (err) {
    dispatch({ type: 'worktreeFailed', error: errMessage(err), path });
    return;
  }
  dispatch({ type: 'worktreeReady', path });
  await startAgentStage(deps, input, path, dispatch);
}

/** Lower-case words joined by `-`, as the daemon builds directory and branch names (preview only). */
export function slugify(name: string): string {
  return name
    .toLowerCase()
    .replace(/[^a-z0-9]+/g, '-')
    .replace(/^-+|-+$/g, '')
    .slice(0, 40);
}

/** Placeholder for the branch field; the daemon's answer is authoritative. */
export function branchPreview(name: string): string {
  const slug = slugify(name);
  return `forge/${slug === '' ? '<name>' : slug}-<id>`;
}
