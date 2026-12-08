import type { RunId } from '@forge/protocol';
import { useEffect, useState } from 'react';
import { STATUS_LABEL } from '../diff/diff-model';
import { Counts } from '../diff/WorktreeDiffView';
import { confirmRewind, loadRewindPreview, rewindBlocked, type RewindState } from './flows';
import { Modal } from './Modal';

/**
 * Rewind to a step: preview of the files that change, then confirm with the preview's token.
 * Rewind restores files only; the harness is not told, so Fork is the safer way to continue.
 */
export function RewindDialog({
  runId,
  seq,
  onClose,
  onFork,
}: {
  runId: RunId;
  seq: number;
  onClose: () => void;
  onFork: () => void;
}): React.JSX.Element {
  const [state, setState] = useState<RewindState>({ kind: 'loading' });

  useEffect(() => {
    let live = true;
    void loadRewindPreview(runId, seq).then((s) => {
      if (live) setState(s);
    });
    return () => {
      live = false;
    };
  }, [runId, seq]);

  const preview = state.kind === 'preview' || state.kind === 'rewinding' ? state.preview : null;
  const busy = state.kind === 'rewinding';
  const blocked = preview !== null && rewindBlocked(preview);

  const confirm = (): void => {
    if (state.kind !== 'preview') return;
    setState({ kind: 'rewinding', preview: state.preview });
    void confirmRewind(runId, seq, state.preview).then(setState);
  };

  return (
    <Modal label={`Rewind to step ${String(seq)}`} onClose={onClose} busy={busy}>
      <div className="scroll-quiet min-h-0 flex-1 overflow-y-auto px-5 py-4 text-xs text-muted">
        <p className="leading-relaxed" data-testid="rewind-notice">
          Rewind restores the files to how they were after step {seq}. The agent is not told: it
          still remembers what it did after that point. To continue from here with a clean context,
          fork instead.
        </p>
        {state.kind === 'loading' && <p className="mt-3">Comparing files...</p>}
        {state.kind === 'preview' && state.notice !== undefined && (
          <p className="mt-3 text-warn" role="status" data-testid="rewind-conflict">
            {state.notice}
          </p>
        )}
        {blocked && (
          <p className="mt-3 text-warn" role="alert">
            An agent is working in this directory. Stop it or wait until it is idle, then reopen
            this dialog.
          </p>
        )}
        {preview !== null && (
          <>
            <p className="mt-3 text-fg">
              {preview.files.length === 0
                ? 'No files differ from that step.'
                : `${String(preview.files.length)} ${preview.files.length === 1 ? 'file' : 'files'} will change.`}
            </p>
            <ul
              className="scroll-quiet mt-2 max-h-56 overflow-y-auto rounded border border-line bg-chrome px-2.5 py-1.5 font-mono text-[11px] text-fg/80"
              data-testid="rewind-files"
            >
              {preview.files.map((f) => (
                <li key={f.path} className="flex gap-2">
                  <span className="w-3 text-muted">{STATUS_LABEL[f.status]}</span>
                  <span className="min-w-0 flex-1 truncate" title={f.path}>
                    {f.path}
                  </span>
                  {!f.binary && <Counts a={f.additions} d={f.deletions} />}
                </li>
              ))}
            </ul>
          </>
        )}
        {state.kind === 'done' && (
          <p className="mt-3 text-st-done" role="status" data-testid="rewind-done">
            Files restored. The state before the rewind is kept (commit{' '}
            {state.result.safetyCommit.slice(0, 8)}).
          </p>
        )}
        {state.kind === 'error' && (
          <p className="mt-3 break-words text-danger" role="alert">
            {state.message}
          </p>
        )}
      </div>
      <footer className="flex items-center gap-2 border-t border-line px-5 py-3">
        <button type="button" className="btn" onClick={onFork}>
          Fork from here
        </button>
        <button type="button" className="btn ml-auto" disabled={busy} onClick={onClose}>
          {state.kind === 'done' ? 'Close' : 'Cancel'}
        </button>
        {state.kind !== 'done' && (
          <button
            type="button"
            className="btn btn-danger"
            data-testid="rewind-confirm"
            disabled={state.kind !== 'preview' || blocked || preview?.files.length === 0}
            onClick={confirm}
          >
            {busy ? 'Rewinding...' : 'Rewind files'}
          </button>
        )}
      </footer>
    </Modal>
  );
}
