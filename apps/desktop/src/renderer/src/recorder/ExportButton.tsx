import type { RunId } from '@forge/protocol';
import { useState } from 'react';
import { errorText } from '../agents/errors';
import { loadAllSteps, useRecorder } from '../store/recorder';
import { exportRun, sensitivePaths } from './flows';

/** Exports a run to a file. Warns first when its paths look like secrets (second confirm). */
export function ExportButton({ runId }: { runId: RunId }): React.JSX.Element {
  const [busy, setBusy] = useState(false);
  const [warn, setWarn] = useState<readonly string[] | null>(null);
  const [message, setMessage] = useState<{ ok: boolean; text: string } | null>(null);

  const run = (): void => {
    setBusy(true);
    setWarn(null);
    exportRun(runId).then(
      (r) => {
        setMessage({ ok: true, text: `Saved ${r.path}` });
        setBusy(false);
      },
      (err: unknown) => {
        setMessage({ ok: false, text: errorText(err) });
        setBusy(false);
      },
    );
  };

  const start = (): void => {
    setBusy(true);
    setMessage(null);
    void loadAllSteps(runId).then(() => {
      const steps = useRecorder.getState().bySteps[runId]?.steps ?? [];
      const hits = sensitivePaths(steps.flatMap((s) => s.paths));
      if (hits.length > 0) {
        setWarn(hits);
        setBusy(false);
      } else run();
    });
  };

  return (
    <span className="relative">
      <button
        type="button"
        className="btn h-6 px-2 text-[11px]"
        data-testid="export-run"
        disabled={busy}
        title="Export this run (steps and patches) to a file"
        onClick={start}
      >
        Export
      </button>
      {warn !== null && (
        <div
          role="alertdialog"
          aria-label="Export contains sensitive-looking files"
          className="absolute right-0 z-20 mt-1 w-64 rounded border border-warn/40 bg-panel p-2 text-[11px] text-muted shadow-lg"
          data-testid="export-warning"
        >
          <p className="text-warn">
            The patches in this export may contain secrets. These files were touched:
          </p>
          <ul className="my-1 max-h-24 overflow-y-auto font-mono text-fg/80">
            {warn.map((p) => (
              <li key={p} className="truncate" title={p}>
                {p}
              </li>
            ))}
          </ul>
          <div className="flex gap-2">
            <button
              type="button"
              className="btn h-6 px-2"
              onClick={() => {
                setWarn(null);
              }}
            >
              Cancel
            </button>
            <button
              type="button"
              className="btn btn-danger h-6 px-2"
              data-testid="export-anyway"
              onClick={run}
            >
              Export anyway
            </button>
          </div>
        </div>
      )}
      {message !== null && (
        <span
          className={`mt-1 block max-w-60 break-all text-[11px] ${message.ok ? 'text-muted' : 'text-danger'}`}
          role="status"
        >
          {message.text}
        </span>
      )}
    </span>
  );
}
