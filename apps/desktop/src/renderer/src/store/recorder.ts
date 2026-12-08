// Flight-recorder runs and steps, mirrored from the daemon (D-055..D-064). The daemon owns the
// recording; this store folds `recorder.runs` / `recorder.steps` results and live events into
// render-friendly shapes. Pure reducers are exported for tests; the zustand store wraps them.
import type {
  Event as DaemonEvent,
  RunId,
  RunInfo,
  StepInfo,
  StepKind,
  Topic,
} from '@forge/protocol';
import { create } from 'zustand';
import type { ForgeBridge } from '../../../shared/bridge';
import { call } from '../daemon';

/** Steps per `recorder.steps` page. */
export const STEPS_PAGE = 200;
/** Pages fetched at most by `loadAllSteps` (export warning scan). */
export const MAX_STEP_PAGES = 50;

export interface RunSteps {
  /** Loaded steps, sorted by `seq` (completion order). */
  readonly steps: readonly StepInfo[];
  /** The daemon has more steps after the last loaded one. */
  readonly more: boolean;
  readonly loading: boolean;
  readonly error: string | null;
}

export interface RecorderData {
  readonly runs: Readonly<Record<RunId, RunInfo>>;
  readonly bySteps: Readonly<Record<RunId, RunSteps>>;
}

export const EMPTY_RECORDER: RecorderData = { runs: {}, bySteps: {} };
export const EMPTY_RUN_STEPS: RunSteps = { steps: [], more: false, loading: false, error: null };

/** Merges steps into a list sorted by `seq`; an incoming step replaces one with the same `seq`. */
export function mergeSteps(
  cur: readonly StepInfo[],
  incoming: readonly StepInfo[],
): readonly StepInfo[] {
  const bySeq = new Map<number, StepInfo>();
  for (const s of cur) bySeq.set(s.seq, s);
  for (const s of incoming) bySeq.set(s.seq, s);
  return [...bySeq.values()].sort((a, b) => a.seq - b.seq);
}

/** Steps of the chosen kinds; an empty selection shows all. */
export function filterSteps(
  steps: readonly StepInfo[],
  kinds: ReadonlySet<StepKind>,
): readonly StepInfo[] {
  return kinds.size === 0 ? steps : steps.filter((s) => kinds.has(s.kind));
}

export function upsertRun(d: RecorderData, run: RunInfo): RecorderData {
  return { ...d, runs: { ...d.runs, [run.id]: run } };
}

/** The agent's latest run (by start time). */
export function runOfAgent(
  runs: Readonly<Record<RunId, RunInfo>>,
  agentId: string,
  preferred?: RunId,
): RunInfo | undefined {
  if (preferred !== undefined && runs[preferred] !== undefined) return runs[preferred];
  return Object.values(runs)
    .filter((r) => r.agentId === agentId)
    .sort((a, b) => b.startedAt - a.startedAt)[0];
}

/** Folds one daemon event. Step events for runs whose steps were never loaded are dropped. */
export function reduceRecorderEvent(d: RecorderData, e: DaemonEvent): RecorderData {
  switch (e.kind) {
    case 'recorderRunChanged':
      return upsertRun(d, e.run);
    case 'recorderStepAdded':
    case 'recorderStepUpdated': {
      const cur = d.bySteps[e.runId];
      if (cur === undefined) return d;
      const last = cur.steps.at(-1)?.seq ?? 0;
      const known = cur.steps.some((s) => s.seq === e.step.seq);
      // Unloaded pages follow: a step past the end would leave a gap; paging brings it in.
      if (!known && cur.more && e.step.seq > last) return d;
      return {
        ...d,
        bySteps: { ...d.bySteps, [e.runId]: { ...cur, steps: mergeSteps(cur.steps, [e.step]) } },
      };
    }
    default:
      return d;
  }
}

interface RecorderStore extends RecorderData {
  /** Step the timeline should select and scroll to (blame click). */
  readonly focus: { readonly runId: RunId; readonly seq: number } | null;
  apply(fn: (d: RecorderData) => RecorderData): void;
  setFocus(f: { runId: RunId; seq: number } | null): void;
}

export const useRecorder = create<RecorderStore>()((set, get) => ({
  ...EMPTY_RECORDER,
  focus: null,
  apply: (fn) => {
    const { runs, bySteps } = get();
    const next = fn({ runs, bySteps });
    set({ runs: next.runs, bySteps: next.bySteps });
  },
  setFocus: (focus) => {
    set({ focus });
  },
}));

function errText(err: unknown): string {
  return err instanceof Error ? err.message : String(err);
}

function patchSteps(runId: RunId, fn: (cur: RunSteps) => RunSteps): void {
  useRecorder.getState().apply((d) => ({
    ...d,
    bySteps: { ...d.bySteps, [runId]: fn(d.bySteps[runId] ?? EMPTY_RUN_STEPS) },
  }));
}

/** Loads the runs of an agent (or all runs). */
export async function loadRuns(agentId?: string, bridge?: ForgeBridge): Promise<void> {
  const runs = await call('recorder.runs', agentId === undefined ? {} : { agentId }, bridge);
  useRecorder.getState().apply((d) => runs.reduce(upsertRun, d));
}

/**
 * Loads the first page of a run's steps, or the next one (`next`). Pages are keyed by `since` =
 * the last loaded `seq`; a failure is kept on the run so the panel can offer a retry.
 */
export async function loadSteps(runId: RunId, next = false, bridge?: ForgeBridge): Promise<void> {
  const cur = useRecorder.getState().bySteps[runId];
  if (cur?.loading === true) return;
  if (next && cur?.more !== true) return;
  const since = next ? cur?.steps.at(-1)?.seq : undefined;
  patchSteps(runId, (c) => ({ ...c, loading: true, error: null }));
  try {
    const page = await call(
      'recorder.steps',
      { runId, limit: STEPS_PAGE, ...(since !== undefined && { since }) },
      bridge,
    );
    patchSteps(runId, (c) => ({
      steps: mergeSteps(c.steps, page.steps),
      more: page.more,
      loading: false,
      error: null,
    }));
  } catch (err) {
    patchSteps(runId, (c) => ({ ...c, loading: false, error: errText(err) }));
  }
}

/** Loads every page (bounded), for scans over all of a run's paths. */
export async function loadAllSteps(runId: RunId, bridge?: ForgeBridge): Promise<void> {
  if (useRecorder.getState().bySteps[runId] === undefined) await loadSteps(runId, false, bridge);
  for (let i = 0; i < MAX_STEP_PAGES; i++) {
    if (useRecorder.getState().bySteps[runId]?.more !== true) return;
    await loadSteps(runId, true, bridge);
    if ((useRecorder.getState().bySteps[runId]?.error ?? null) !== null) return;
  }
}

export function handleRecorderEvent(e: DaemonEvent): void {
  useRecorder.getState().apply((d) => reduceRecorderEvent(d, e));
}

/** The daemon dropped `recorder` events: reload runs and the steps already shown. */
export async function resyncRecorder(
  topics: readonly Topic[] = ['recorder'],
  bridge?: ForgeBridge,
): Promise<void> {
  if (!topics.includes('recorder')) return;
  const loaded = Object.keys(useRecorder.getState().bySteps);
  useRecorder.getState().apply((d) => ({ ...d, bySteps: {} }));
  await loadRuns(undefined, bridge);
  await Promise.all(loaded.map((id) => loadSteps(id, false, bridge)));
}

export function resetRecorder(): void {
  useRecorder.getState().apply(() => EMPTY_RECORDER);
}
