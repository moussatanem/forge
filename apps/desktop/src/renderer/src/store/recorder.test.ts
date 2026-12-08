import type { Event as DaemonEvent, RunInfo, StepInfo } from '@forge/protocol';
import { beforeEach, describe, expect, it } from 'vitest';
import { FakeBridge, FakeRecorder } from '../testing/fake-bridge';
import {
  EMPTY_RECORDER,
  filterSteps,
  loadAllSteps,
  loadRuns,
  loadSteps,
  mergeSteps,
  reduceRecorderEvent,
  resyncRecorder,
  runOfAgent,
  STEPS_PAGE,
  useRecorder,
  type RecorderData,
} from './recorder';

export function step(seq: number, over: Partial<StepInfo> = {}): StepInfo {
  return {
    seq,
    at: 1000 + seq,
    kind: 'toolCall',
    turn: 1,
    title: `step ${String(seq)}`,
    detail: { type: 'baseline' },
    paths: [],
    ...over,
  };
}

export function run(id: string, over: Partial<RunInfo> = {}): RunInfo {
  return {
    id,
    agentId: 'agent-1',
    agentName: 'Demo',
    harnessId: 'demo',
    harnessKind: 'acp',
    dir: '/w',
    startedAt: 1,
    status: 'active',
    stepCount: 0,
    ...over,
  };
}

function setup(): { bridge: FakeBridge; rec: FakeRecorder } {
  const rec = new FakeRecorder();
  const bridge = new FakeBridge((m, p) => rec.handle(m, p));
  return { bridge, rec };
}

beforeEach(() => {
  useRecorder.getState().apply(() => EMPTY_RECORDER);
});

describe('step merge and filter', () => {
  it('sorts by seq and replaces an updated step', () => {
    const merged = mergeSteps([step(3), step(1)], [step(2), step(3, { title: 'new' })]);
    expect(merged.map((s) => s.seq)).toEqual([1, 2, 3]);
    expect(merged[2]?.title).toBe('new');
  });

  it('filters by kind; an empty selection shows everything', () => {
    const steps = [step(1, { kind: 'message' }), step(2), step(3, { kind: 'command' })];
    expect(filterSteps(steps, new Set()).length).toBe(3);
    expect(filterSteps(steps, new Set(['toolCall', 'command'])).map((s) => s.seq)).toEqual([2, 3]);
  });

  it('picks the preferred run, else the newest of the agent', () => {
    const runs = { a: run('a', { startedAt: 1 }), b: run('b', { startedAt: 5 }) };
    expect(runOfAgent(runs, 'agent-1')?.id).toBe('b');
    expect(runOfAgent(runs, 'agent-1', 'a')?.id).toBe('a');
    expect(runOfAgent(runs, 'other')).toBeUndefined();
  });
});

describe('recorder events', () => {
  const base: RecorderData = {
    runs: { r: run('r') },
    bySteps: { r: { steps: [step(1), step(2)], more: false, loading: false, error: null } },
  };
  const added = (seq: number, runId = 'r'): DaemonEvent => ({
    kind: 'recorderStepAdded',
    runId,
    step: step(seq),
  });
  const updated = (seq: number): DaemonEvent => ({
    kind: 'recorderStepUpdated',
    runId: 'r',
    step: step(seq),
  });

  it('appends a step and updates an existing one', () => {
    let d = reduceRecorderEvent(base, added(3));
    expect(d.bySteps['r']?.steps.map((s) => s.seq)).toEqual([1, 2, 3]);
    d = reduceRecorderEvent(d, {
      kind: 'recorderStepUpdated',
      runId: 'r',
      step: step(2, { title: 'done' }),
    });
    expect(d.bySteps['r']?.steps[1]?.title).toBe('done');
  });

  it('ignores steps of runs never loaded, and steps past an unloaded page', () => {
    expect(reduceRecorderEvent(base, added(3, 'other'))).toBe(base);
    const paged: RecorderData = {
      ...base,
      bySteps: { r: { steps: [step(1), step(2)], more: true, loading: false, error: null } },
    };
    expect(reduceRecorderEvent(paged, added(500))).toBe(paged);
    // An update inside the loaded range still applies.
    const upd = reduceRecorderEvent(paged, updated(2));
    expect(upd).not.toBe(paged);
  });

  it('folds run changes', () => {
    const d = reduceRecorderEvent(base, {
      kind: 'recorderRunChanged',
      run: run('r', { status: 'ended', stepCount: 2 }),
    });
    expect(d.runs['r']?.status).toBe('ended');
  });
});

describe('paging and resync', () => {
  it('loads pages with since = last seq until there is no more', async () => {
    const { bridge, rec } = setup();
    const n = STEPS_PAGE + 50;
    rec.steps.set(
      'r',
      Array.from({ length: n }, (_, i) => step(i + 1)),
    );
    await loadSteps('r', false, bridge);
    let cur = useRecorder.getState().bySteps['r'];
    expect(cur?.steps.length).toBe(STEPS_PAGE);
    expect(cur?.more).toBe(true);
    await loadSteps('r', true, bridge);
    cur = useRecorder.getState().bySteps['r'];
    expect(cur?.steps.length).toBe(n);
    expect(cur?.more).toBe(false);
    expect(bridge.callsOf('recorder.steps')[1]).toMatchObject({ since: STEPS_PAGE });
    // No more: next is a no-op.
    await loadSteps('r', true, bridge);
    expect(bridge.callsOf('recorder.steps')).toHaveLength(2);
  });

  it('loadAllSteps walks every page', async () => {
    const { bridge, rec } = setup();
    rec.steps.set(
      'r',
      Array.from({ length: STEPS_PAGE * 2 + 1 }, (_, i) => step(i + 1)),
    );
    await loadAllSteps('r', bridge);
    expect(useRecorder.getState().bySteps['r']?.steps.length).toBe(STEPS_PAGE * 2 + 1);
  });

  it('keeps a failed page as an error and offers a retry', async () => {
    const bridge = new FakeBridge(() => {
      throw new Error('boom');
    });
    await expect(loadSteps('r', false, bridge)).resolves.toBeUndefined();
    expect(useRecorder.getState().bySteps['r']?.error).toBe('boom');
  });

  it('resync reloads runs and the steps already shown', async () => {
    const { bridge, rec } = setup();
    rec.runs = [run('r')];
    rec.steps.set('r', [step(1)]);
    await loadSteps('r', false, bridge);
    rec.steps.set('r', [step(1), step(2)]);
    await resyncRecorder(['recorder'], bridge);
    expect(useRecorder.getState().runs['r']).toBeDefined();
    expect(useRecorder.getState().bySteps['r']?.steps.length).toBe(2);
    // Other topics do nothing.
    const before = bridge.calls.length;
    await resyncRecorder(['agents'], bridge);
    expect(bridge.calls.length).toBe(before);
  });

  it('loads runs of an agent', async () => {
    const { bridge, rec } = setup();
    rec.runs = [run('r')];
    await loadRuns('agent-1', bridge);
    expect(bridge.callsOf('recorder.runs')[0]).toEqual({ agentId: 'agent-1' });
    expect(useRecorder.getState().runs['r']).toBeDefined();
  });
});
