import type { AgentCreateParams, WorktreeCreateParams, WorktreeEntry } from '@forge/protocol';
import { describe, expect, it } from 'vitest';
import { FEATURE_WORKTREE } from '../testing/fixtures';
import {
  agentParams,
  branchPreview,
  flowReduce,
  INITIAL_FLOW,
  isBusy,
  slugify,
  startAgentStage,
  startFlow,
  worktreeParams,
  type FlowAction,
  type FlowDeps,
  type FlowInput,
  type FlowState,
} from './composer-flow';

const INPUT: FlowInput = {
  mode: 'worktree',
  project: '/repo',
  folder: '',
  harnessId: 'demo',
  name: ' parser ',
  branch: '',
  base: 'origin/main',
  prompt: 'demo',
  allowNpx: false,
};

const PATH = FEATURE_WORKTREE.path;
const CREATING: WorktreeEntry = { ...FEATURE_WORKTREE, state: 'creating' };

interface Harness {
  readonly deps: FlowDeps;
  readonly log: string[];
  readonly created: WorktreeCreateParams[];
  readonly agents: AgentCreateParams[];
  readonly state: () => FlowState;
  readonly dispatch: (a: FlowAction) => void;
  trail: string[];
}

function harness(over: Partial<FlowDeps> = {}): Harness {
  const log: string[] = [];
  const created: WorktreeCreateParams[] = [];
  const agents: AgentCreateParams[] = [];
  let state: FlowState = INITIAL_FLOW;
  const trail: string[] = [];
  const deps: FlowDeps = {
    createWorktree: (p) => {
      created.push(p);
      log.push('createWorktree');
      return Promise.resolve(CREATING);
    },
    awaitReady: () => {
      log.push('awaitReady');
      return Promise.resolve({ ...CREATING, state: 'ready' });
    },
    createAgent: (p) => {
      agents.push(p);
      log.push('createAgent');
      return Promise.resolve('agent-1');
    },
    openAgent: (id, wt) => {
      log.push(`openAgent:${id}:${wt ?? 'own'}`);
    },
    openTerminal: (wt) => {
      log.push(`openTerminal:${wt}`);
    },
    ...over,
  };
  return {
    deps,
    log,
    created,
    agents,
    trail,
    state: () => state,
    dispatch: (a) => {
      state = flowReduce(state, a);
      trail.push(state.kind);
    },
  };
}

describe('flowReduce', () => {
  it('walks the happy path and ignores out-of-order actions', () => {
    let s = flowReduce(INITIAL_FLOW, { type: 'submit' });
    expect(s.kind).toBe('creatingWorktree');
    expect(isBusy(s)).toBe(true);
    // A second submit or a stray agent result does nothing.
    expect(flowReduce(s, { type: 'submit' })).toBe(s);
    expect(flowReduce(s, { type: 'done' })).toBe(s);
    s = flowReduce(s, { type: 'worktreeReady', path: PATH });
    expect(s).toEqual({ kind: 'startingAgent', worktree: PATH });
    expect(flowReduce(s, { type: 'done' })).toEqual({ kind: 'done' });
  });

  it('cannot be reset while busy', () => {
    const busy = flowReduce(INITIAL_FLOW, { type: 'submit' });
    expect(flowReduce(busy, { type: 'reset' })).toBe(busy);
    const failed = flowReduce(busy, { type: 'worktreeFailed', error: 'x', path: null });
    expect(flowReduce(failed, { type: 'reset' })).toEqual(INITIAL_FLOW);
  });

  it('keeps the worktree when only the agent fails, and retries from there', () => {
    let s = flowReduce(INITIAL_FLOW, { type: 'submit' });
    s = flowReduce(s, { type: 'worktreeReady', path: PATH });
    s = flowReduce(s, { type: 'agentFailed', error: 'boom' });
    expect(s).toEqual({ kind: 'partial', worktree: PATH, error: 'boom' });
    expect(flowReduce(s, { type: 'retryAgent' })).toEqual({
      kind: 'startingAgent',
      worktree: PATH,
    });
  });

  it('returns to editing when an agent in a plain folder fails (nothing was made)', () => {
    let s = flowReduce(INITIAL_FLOW, { type: 'submit' });
    s = flowReduce(s, { type: 'worktreeReady', path: null });
    expect(flowReduce(s, { type: 'agentFailed', error: 'boom' })).toEqual(INITIAL_FLOW);
  });
});

describe('startFlow', () => {
  it('creates the worktree, waits until ready, starts the agent, then opens its tab first', async () => {
    const h = harness();
    await startFlow(h.deps, INPUT, h.dispatch);
    expect(h.log).toEqual([
      'createWorktree',
      'awaitReady',
      'createAgent',
      `openAgent:agent-1:${PATH}`,
    ]);
    expect(h.trail).toEqual(['creatingWorktree', 'startingAgent', 'done']);
    expect(h.created).toEqual([{ project: '/repo', name: 'parser', base: 'origin/main' }]);
    expect(h.agents).toEqual([
      { harnessId: 'demo', location: { kind: 'dir', path: PATH }, name: 'parser', prompt: 'demo' },
    ]);
  });

  it('does not wait when the worktree comes back ready', async () => {
    const h = harness({
      createWorktree: () => Promise.resolve({ ...CREATING, state: 'ready' }),
    });
    await startFlow(h.deps, INPUT, h.dispatch);
    expect(h.log).toEqual(['createAgent', `openAgent:agent-1:${PATH}`]);
  });

  it('stops with an error row when the create call is refused', async () => {
    const h = harness({ createWorktree: () => Promise.reject(new Error('bad base')) });
    await startFlow(h.deps, INPUT, h.dispatch);
    expect(h.state()).toEqual({ kind: 'failed', error: 'bad base', worktree: null });
    expect(h.agents).toEqual([]);
  });

  it('stops with the failed entry when the worktree fails to become ready', async () => {
    const h = harness({ awaitReady: () => Promise.reject(new Error('git said no')) });
    await startFlow(h.deps, INPUT, h.dispatch);
    expect(h.state()).toEqual({ kind: 'failed', error: 'git said no', worktree: PATH });
    expect(h.agents).toEqual([]);
  });

  it('keeps the worktree and offers a retry when the agent fails; the retry opens the tab', async () => {
    let fail = true;
    const h = harness({
      createAgent: () =>
        fail ? Promise.reject(new Error('harness missing')) : Promise.resolve('agent-2'),
    });
    await startFlow(h.deps, INPUT, h.dispatch);
    expect(h.state()).toEqual({ kind: 'partial', worktree: PATH, error: 'harness missing' });
    // Nothing removes the worktree on its own.
    expect(h.log.some((l) => l.includes('remove'))).toBe(false);
    expect(h.log.some((l) => l.startsWith('openAgent'))).toBe(false);

    fail = false;
    h.dispatch({ type: 'retryAgent' });
    await startAgentStage(h.deps, INPUT, PATH, h.dispatch);
    expect(h.state()).toEqual({ kind: 'done' });
    expect(h.log.at(-1)).toBe(`openAgent:agent-2:${PATH}`);
  });

  it('opens a terminal tab for a blank terminal, with no agent', async () => {
    const h = harness();
    await startFlow(h.deps, { ...INPUT, harnessId: null, prompt: '' }, h.dispatch);
    expect(h.log).toEqual(['createWorktree', 'awaitReady', `openTerminal:${PATH}`]);
    expect(h.agents).toEqual([]);
    expect(h.state()).toEqual({ kind: 'done' });
  });

  it('runs an agent in an existing folder without creating a worktree', async () => {
    const h = harness();
    await startFlow(h.deps, { ...INPUT, mode: 'folder', folder: '/tmp/scratch' }, h.dispatch);
    expect(h.log).toEqual(['createAgent', 'openAgent:agent-1:own']);
    expect(h.agents[0]?.location).toEqual({ kind: 'dir', path: '/tmp/scratch' });
    expect(h.state()).toEqual({ kind: 'done' });
  });
});

describe('request building', () => {
  it('sends only the fields that were filled in', () => {
    expect(worktreeParams({ ...INPUT, name: '', base: '' })).toEqual({ project: '/repo' });
    expect(worktreeParams({ ...INPUT, branch: ' feat/x ' })).toMatchObject({ branch: 'feat/x' });
    expect(agentParams({ ...INPUT, name: '', prompt: '   ' }, 'demo', '/d')).toEqual({
      harnessId: 'demo',
      location: { kind: 'dir', path: '/d' },
    });
    expect(
      agentParams(
        { ...INPUT, harnessId: 'custom', command: ['my-agent', '--x'], allowNpx: true },
        'custom',
        '/d',
      ),
    ).toMatchObject({ command: ['my-agent', '--x'], allowNpx: true });
  });

  it('previews the branch from the name', () => {
    expect(slugify('Fix the  Parser!')).toBe('fix-the-parser');
    expect(branchPreview('')).toBe('forge/<name>-<id>');
    expect(branchPreview('Fix it')).toBe('forge/fix-it-<id>');
  });
});
