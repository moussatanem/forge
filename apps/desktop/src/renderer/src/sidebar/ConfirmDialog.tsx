import { useState } from 'react';
import { errorText } from '../agents/errors';
import { useWorkspace, type Confirmation } from '../store/workspace';

function close(): void {
  useWorkspace.getState().setConfirmation(null);
}

function Form({ c }: { c: Confirmation }): React.JSX.Element {
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const run = (): void => {
    setBusy(true);
    setError(null);
    c.run().then(
      () => {
        close();
      },
      (err: unknown) => {
        setError(errorText(err));
        setBusy(false);
      },
    );
  };
  return (
    <div
      role="alertdialog"
      aria-label={c.title}
      data-testid="confirm-dialog"
      className="flex max-h-[80vh] w-[min(460px,92vw)] flex-col overflow-hidden rounded-lg border border-white/10 bg-panel shadow-2xl shadow-black/50"
      onMouseDown={(e) => {
        e.stopPropagation();
      }}
      onKeyDown={(e) => {
        if (e.key === 'Escape' && !busy) {
          e.preventDefault();
          close();
        }
      }}
    >
      <header className="border-b border-line px-5 py-3.5">
        <h2 className="text-sm font-medium text-fg">{c.title}</h2>
      </header>
      <div className="scroll-quiet min-h-0 flex-1 overflow-y-auto px-5 py-4 text-xs text-muted">
        <p className="leading-relaxed">{c.body}</p>
        {c.details !== undefined && c.details.length > 0 && (
          <ul className="scroll-quiet mt-3 max-h-40 overflow-y-auto rounded border border-line bg-chrome px-2.5 py-1.5 font-mono text-[11px] text-fg/80">
            {c.details.map((f) => (
              <li key={f} className="truncate" title={f}>
                {f}
              </li>
            ))}
          </ul>
        )}
        {error !== null && (
          <p className="mt-3 break-words text-danger" role="alert">
            {error}
          </p>
        )}
      </div>
      <footer className="flex items-center gap-2 border-t border-line px-5 py-3">
        <button type="button" className="btn ml-auto" disabled={busy} onClick={close} autoFocus>
          Cancel
        </button>
        <button type="button" className="btn btn-danger" disabled={busy} onClick={run}>
          {busy ? 'Working' : c.confirmLabel}
        </button>
      </footer>
    </div>
  );
}

/** Modal for confirmations raised by the sidebar (forced removal, forgetting a project). */
export function ConfirmDialog(): React.JSX.Element | null {
  const c = useWorkspace((s) => s.confirmation);
  if (c === null) return null;
  return (
    <div
      className="fixed inset-0 z-40 flex items-start justify-center bg-black/45 pt-[16vh]"
      onMouseDown={close}
    >
      <Form c={c} />
    </div>
  );
}
