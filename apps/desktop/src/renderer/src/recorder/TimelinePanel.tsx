import type { RunId, StepInfo, StepKind } from '@forge/protocol';
import { useEffect, useMemo, useRef, useState } from 'react';
import { useAgents } from '../store/agents';
import {
  EMPTY_RUN_STEPS,
  filterSteps,
  loadRuns,
  loadSteps,
  runOfAgent,
  useRecorder,
} from '../store/recorder';
import { ExportButton } from './ExportButton';
import { ForkDialog } from './ForkDialog';
import { RewindDialog } from './RewindDialog';
import { StepPreview } from './StepPreview';
import { LIST_HEIGHT, ROW_HEIGHT, visibleRange } from './timeline-model';

const KINDS: readonly { kind: StepKind; label: string }[] = [
  { kind: 'message', label: 'Messages' },
  { kind: 'toolCall', label: 'Tools' },
  { kind: 'command', label: 'Commands' },
  { kind: 'fileChange', label: 'Files' },
  { kind: 'permission', label: 'Permissions' },
  { kind: 'rewind', label: 'Rewinds' },
];

function Row({
  step,
  selected,
  onSelect,
}: {
  step: StepInfo;
  selected: boolean;
  onSelect: () => void;
}): React.JSX.Element {
  const attribution = step.attribution;
  return (
    <button
      type="button"
      data-testid="timeline-step"
      data-seq={step.seq}
      aria-current={selected}
      onClick={onSelect}
      style={{ height: ROW_HEIGHT }}
      className={`flex w-full items-center gap-1.5 px-1.5 text-left text-[11px] hover:bg-panel ${
        selected ? 'bg-accent/10' : ''
      }`}
    >
      <span className="w-6 shrink-0 text-right tabular-nums text-faint">{step.seq}</span>
      <span className="min-w-0 flex-1">
        <span className="block truncate text-fg/90" title={step.title}>
          {step.title}
        </span>
        <span className="block truncate text-faint">
          {new Date(step.at).toLocaleTimeString()} - {step.kind}
          {step.snapshot !== undefined &&
            step.snapshot.files > 0 &&
            `, ${String(step.snapshot.files)} files`}
        </span>
      </span>
      {attribution !== undefined && (
        <span
          className={`shrink-0 rounded border px-1 text-[10px] leading-4 ${
            attribution === 'exact' ? 'border-line text-muted' : 'border-warn/40 text-warn'
          }`}
          title={
            attribution === 'exact'
              ? 'The snapshot holds exactly this step'
              : 'The snapshot also covers neighbouring steps'
          }
        >
          {attribution}
        </span>
      )}
    </button>
  );
}

function Timeline({ runId }: { runId: RunId }): React.JSX.Element {
  const run = useRecorder((s) => s.runs[runId]);
  const data = useRecorder((s) => s.bySteps[runId]) ?? EMPTY_RUN_STEPS;
  const focus = useRecorder((s) => s.focus);
  const [kinds, setKinds] = useState<ReadonlySet<StepKind>>(new Set());
  const [selected, setSelected] = useState<number | null>(null);
  const [scrollTop, setScrollTop] = useState(0);
  const [dialog, setDialog] = useState<'rewind' | 'fork' | null>(null);
  const list = useRef<HTMLDivElement>(null);

  useEffect(() => {
    if (useRecorder.getState().bySteps[runId] === undefined) void loadSteps(runId);
  }, [runId]);

  const steps = useMemo(() => filterSteps(data.steps, kinds), [data.steps, kinds]);
  const current = steps.find((s) => s.seq === selected) ?? null;

  const select = (seq: number, scroll: boolean): void => {
    setSelected(seq);
    if (!scroll || list.current === null) return;
    const i = steps.findIndex((s) => s.seq === seq);
    if (i >= 0) list.current.scrollTop = Math.max(0, i * ROW_HEIGHT - LIST_HEIGHT / 2);
  };

  // A blame click asks to show a step: select it once loaded (adjusting state while rendering
  // is the supported way to react to a prop change), then scroll and load more pages in effects.
  const [seen, setSeen] = useState<typeof focus>(null);
  const focusHere = focus?.runId === runId ? focus : null;
  const focusReady = focusHere !== null && data.steps.some((s) => s.seq === focusHere.seq);
  if (focusHere !== null && focusReady && seen !== focusHere) {
    setSeen(focusHere);
    setKinds(new Set());
    setSelected(focusHere.seq);
  }
  const scrolled = useRef<number | null>(null);
  useEffect(() => {
    if (focusHere === null) return;
    if (focusReady) {
      const i = data.steps.findIndex((s) => s.seq === focusHere.seq);
      if (list.current !== null && scrolled.current !== focusHere.seq) {
        list.current.scrollTop = Math.max(0, i * ROW_HEIGHT - LIST_HEIGHT / 2);
        scrolled.current = focusHere.seq;
      }
      useRecorder.getState().setFocus(null);
    } else if (data.more && !data.loading) void loadSteps(runId, true);
    else if (!data.more && !data.loading && data.steps.length > 0) {
      useRecorder.getState().setFocus(null);
    }
  }, [focusHere, focusReady, data, runId]);

  const toggle = (k: StepKind): void => {
    setKinds((cur) => {
      const next = new Set(cur);
      if (next.has(k)) next.delete(k);
      else next.add(k);
      return next;
    });
  };

  const { start, end } = visibleRange(scrollTop, steps.length);
  const selIndex = current === null ? 0 : steps.indexOf(current);

  return (
    <div data-testid="timeline">
      <div className="mb-1.5 flex items-center gap-1.5 text-[11px] text-muted">
        <span>
          {run?.stepCount ?? data.steps.length} steps
          {run?.status === 'active' && ', recording'}
        </span>
        <span className="ml-auto">
          <ExportButton runId={runId} />
        </span>
      </div>
      <div className="mb-1.5 flex flex-wrap gap-1" role="group" aria-label="Filter steps">
        {KINDS.map(({ kind, label }) => (
          <button
            key={kind}
            type="button"
            aria-pressed={kinds.has(kind)}
            data-testid={`timeline-filter-${kind}`}
            className={`rounded border px-1.5 text-[10px] leading-4 ${
              kinds.has(kind) ? 'border-accent/50 bg-accent/10 text-fg' : 'border-line text-muted'
            }`}
            onClick={() => {
              toggle(kind);
            }}
          >
            {label}
          </button>
        ))}
      </div>
      {steps.length > 1 && (
        <input
          type="range"
          aria-label="Scrub through steps"
          data-testid="timeline-scrub"
          className="mb-1.5 w-full accent-[var(--color-accent)]"
          min={0}
          max={steps.length - 1}
          value={selIndex}
          onChange={(e) => {
            const s = steps[Number(e.target.value)];
            if (s !== undefined) select(s.seq, true);
          }}
        />
      )}
      {data.error !== null && (
        <p className="text-[11px] text-danger" role="alert">
          {data.error}{' '}
          <button
            type="button"
            className="underline"
            onClick={() => {
              void loadSteps(runId, data.steps.length > 0);
            }}
          >
            Retry
          </button>
        </p>
      )}
      {steps.length === 0 && !data.loading && data.error === null && (
        <p className="text-[11px] text-faint">
          {data.steps.length === 0 ? 'Nothing recorded yet.' : 'No steps match the filter.'}
        </p>
      )}
      {steps.length > 0 && (
        <div
          ref={list}
          className="scroll-quiet overflow-y-auto rounded border border-line"
          style={{ height: Math.min(LIST_HEIGHT, steps.length * ROW_HEIGHT) }}
          onScroll={(e) => {
            setScrollTop(e.currentTarget.scrollTop);
          }}
        >
          <div style={{ height: steps.length * ROW_HEIGHT, position: 'relative' }}>
            <div style={{ position: 'absolute', top: start * ROW_HEIGHT, left: 0, right: 0 }}>
              {steps.slice(start, end).map((s) => (
                <Row
                  key={s.seq}
                  step={s}
                  selected={s.seq === selected}
                  onSelect={() => {
                    select(s.seq, false);
                  }}
                />
              ))}
            </div>
          </div>
        </div>
      )}
      {(data.more || data.loading) && (
        <button
          type="button"
          className="btn mt-1.5 h-6 w-full text-[11px]"
          data-testid="timeline-more"
          disabled={data.loading}
          onClick={() => {
            void loadSteps(runId, true);
          }}
        >
          {data.loading ? 'Loading...' : 'Load more steps'}
        </button>
      )}
      {current !== null && (
        <div className="mt-2">
          <StepPreview
            key={current.seq}
            runId={runId}
            step={current}
            onRewind={() => {
              setDialog('rewind');
            }}
            onFork={() => {
              setDialog('fork');
            }}
          />
        </div>
      )}
      {dialog === 'rewind' && current !== null && (
        <RewindDialog
          runId={runId}
          seq={current.seq}
          onClose={() => {
            setDialog(null);
          }}
          onFork={() => {
            setDialog('fork');
          }}
        />
      )}
      {dialog === 'fork' && current !== null && (
        <ForkDialog
          runId={runId}
          seq={current.seq}
          onClose={() => {
            setDialog(null);
          }}
        />
      )}
    </div>
  );
}

/** Flight-recorder timeline of an agent's run: scrub, preview, rewind, fork, export. */
export function TimelinePanel({ agentId }: { agentId: string }): React.JSX.Element {
  const preferred = useAgents((s) => s.agents[agentId]?.runId);
  const run = useRecorder((s) => runOfAgent(s.runs, agentId, preferred));
  const [open, setOpen] = useState(true);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    if (useRecorder.getState().runs[preferred ?? ''] !== undefined) return;
    loadRuns(agentId).catch((err: unknown) => {
      setError(err instanceof Error ? err.message : String(err));
    });
  }, [agentId, preferred]);

  const focus = useRecorder((s) => s.focus);
  const wanted = focus !== null && focus.runId === run?.id;
  const shown = open || wanted;

  return (
    <section className="border-b border-line px-3 py-3" data-testid="panel-timeline">
      <h3 className="mb-2 text-[11px] font-medium text-muted">
        <button
          type="button"
          aria-expanded={shown}
          className="flex w-full items-center gap-1 text-left"
          onClick={() => {
            setOpen(!shown);
          }}
        >
          <span className="w-3 text-faint">{shown ? 'v' : '>'}</span>
          Timeline
          {run !== undefined && (
            <span className="ml-auto font-normal text-faint">{run.stepCount}</span>
          )}
        </button>
      </h3>
      {shown &&
        (run === undefined ? (
          <p className="text-[11px] text-faint">
            {error ?? 'No recording for this agent (the recorder may be off).'}
          </p>
        ) : (
          <Timeline key={run.id} runId={run.id} />
        ))}
    </section>
  );
}
