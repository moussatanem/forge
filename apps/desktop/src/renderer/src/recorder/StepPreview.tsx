import type { DiffFile, RecorderDiffResult, RunId, StepDiffBase, StepInfo } from '@forge/protocol';
import { useEffect, useState } from 'react';
import { call } from '../daemon';
import { KIND_CLASS, KIND_MARK, STATUS_LABEL } from '../diff/diff-model';
import { Counts } from '../diff/WorktreeDiffView';

function detailText(step: StepInfo): string | null {
  const d = step.detail;
  switch (d.type) {
    case 'message':
      return d.text;
    case 'command':
      return `$ ${d.command}${d.exitCode !== undefined ? `  (exit ${String(d.exitCode)})` : ''}`;
    case 'toolCall':
      return d.reasoning ?? null;
    case 'fileChange':
      return d.excerpt ?? null;
    case 'permission':
      return d.request;
    case 'policyDecision':
      return `${d.rule}: ${d.outcome}`;
    case 'rewind':
      return `Files restored to step ${String(d.toSeq)}.`;
    case 'plan':
      return d.entries.map((e) => `- ${e.content}`).join('\n');
    case 'baseline':
      return null;
  }
}

function FileBlock({ file }: { file: DiffFile }): React.JSX.Element {
  return (
    <details className="border-t border-line" open={false}>
      <summary className="flex cursor-pointer items-center gap-1.5 px-1 py-0.5 text-[11px] hover:bg-panel">
        <span className="w-3 text-muted">{STATUS_LABEL[file.status]}</span>
        <span className="min-w-0 flex-1 truncate" title={file.path}>
          {file.path}
        </span>
        {!file.binary && <Counts a={file.additions} d={file.deletions} />}
      </summary>
      <div className="overflow-x-auto font-mono text-[11px] leading-[16px]">
        {file.binary && <div className="px-2 text-faint">Binary file not shown.</div>}
        {file.hunks?.map((h, hi) => (
          <div key={`${h.header}:${String(hi)}`}>
            <div className="bg-panel px-1 text-faint">{h.header}</div>
            {h.lines.map((line, li) => (
              <div
                key={`${String(hi)}:${String(li)}`}
                className={`flex whitespace-pre ${KIND_CLASS[line.kind]}`}
              >
                <span className="w-3 shrink-0 select-none">{KIND_MARK[line.kind]}</span>
                <span className="select-text">{line.text}</span>
              </div>
            ))}
          </div>
        ))}
        {file.truncated === true && <div className="px-2 text-warn">Diff truncated for size.</div>}
      </div>
    </details>
  );
}

/** Details of one step and what its snapshot changed (`recorder.stepDiff`). */
export function StepPreview({
  runId,
  step,
  onRewind,
  onFork,
}: {
  runId: RunId;
  step: StepInfo;
  onRewind: () => void;
  onFork: () => void;
}): React.JSX.Element {
  const [against, setAgainst] = useState<StepDiffBase>('previous');
  const [result, setResult] = useState<{
    key: string;
    diff: RecorderDiffResult | null;
    error: string | null;
  } | null>(null);
  const hasSnapshot = step.snapshot !== undefined && step.snapshot.state !== 'skipped';
  const key = `${runId}:${String(step.seq)}:${against}`;

  useEffect(() => {
    if (!hasSnapshot) return;
    let live = true;
    call('recorder.stepDiff', { runId, seq: step.seq, against })
      .then((diff) => {
        if (live) setResult({ key, diff, error: null });
      })
      .catch((err: unknown) => {
        if (live) setResult({ key, diff: null, error: err instanceof Error ? err.message : '' });
      });
    return () => {
      live = false;
    };
  }, [runId, step.seq, against, hasSnapshot, key]);

  const text = detailText(step);
  const current = result?.key === key ? result : null;
  const snap = step.snapshot;
  return (
    <div className="border-t border-line pt-2 text-[11px]" data-testid="step-preview">
      <div className="flex items-center gap-1.5">
        <span className="font-medium text-fg">Step {step.seq}</span>
        <span className="text-faint">{new Date(step.at).toLocaleTimeString()}</span>
        <button type="button" className="btn ml-auto h-6 px-2 text-[11px]" onClick={onFork}>
          Fork
        </button>
        <button
          type="button"
          className="btn h-6 px-2 text-[11px]"
          data-testid="step-rewind"
          disabled={snap === undefined || snap.state === 'gced' || snap.state === 'skipped'}
          title={
            snap === undefined ? 'This step has no snapshot' : 'Restore the files to this step'
          }
          onClick={onRewind}
        >
          Rewind
        </button>
      </div>
      <p className="mt-1 break-words text-fg/90">{step.title}</p>
      {text !== null && (
        <pre className="scroll-quiet mt-1 max-h-24 overflow-auto whitespace-pre-wrap break-words text-muted select-text">
          {text}
        </pre>
      )}
      {step.truncated === true && <p className="text-faint">Text shortened.</p>}
      {snap?.state === 'gced' && <p className="mt-1 text-warn">Snapshot was cleaned up.</p>}
      {snap?.state === 'skipped' && (
        <p className="mt-1 text-warn">
          No snapshot{snap.reason !== undefined && `: ${snap.reason}`}
        </p>
      )}
      {snap?.skippedPaths !== undefined && snap.skippedPaths.length > 0 && (
        <p className="mt-1 text-warn">
          {snap.skippedPaths.length} large {snap.skippedPaths.length === 1 ? 'file' : 'files'} left
          out of the snapshot.
        </p>
      )}
      {hasSnapshot && (
        <div className="mt-2">
          <div className="mb-1 flex items-center gap-1.5 text-muted">
            <span>Changes</span>
            <select
              className="field py-0 text-[11px]"
              aria-label="Compare with"
              value={against}
              onChange={(e) => {
                setAgainst(e.target.value as StepDiffBase);
              }}
            >
              <option value="previous">vs previous step</option>
              <option value="current">vs now</option>
            </select>
          </div>
          {current === null && <p className="text-muted">Loading...</p>}
          {current?.error != null && current.error !== '' && (
            <p className="text-danger" role="alert">
              {current.error}
            </p>
          )}
          {current?.diff?.files.length === 0 && <p className="text-faint">No file changes.</p>}
          {current?.diff?.files.map((f) => (
            <FileBlock key={f.path} file={f} />
          ))}
          {current?.diff?.truncated === true && (
            <p className="text-warn">Some changes were left out because of size.</p>
          )}
        </div>
      )}
    </div>
  );
}
