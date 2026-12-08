import type { AgentInfo } from '@forge/protocol';
import { useState } from 'react';
import { useAgents } from '../store/agents';
import { removeAgent } from './controller';
import { errorText } from './errors';
import { isEnded, relPath } from './format';
import {
  removeFlow,
  removeOptions,
  REMOVE_START,
  type RemoveAction,
  type RemoveStep,
} from './remove-flow';

/** Body of the Remove dialog for one agent. `initial` is for tests and previews. */
export function RemoveAgentForm({
  info,
  onClose,
  initial = REMOVE_START,
}: {
  info: AgentInfo;
  onClose: () => void;
  initial?: RemoveStep;
}): React.JSX.Element {
  const [step, setStep] = useState(initial);
  const worktree = info.worktree;

  // Steps through the flow; entering `removing` performs the call (in the handler, not an
  // effect, so it runs exactly once per click).
  const dispatch = (action: RemoveAction): void => {
    const next = removeFlow(step, action);
    setStep(next);
    if (next.kind !== 'removing') return;
    removeAgent(info.id, removeOptions(next)).then(
      (result) => {
        const after = removeFlow(next, { type: 'result', result });
        if (after.kind === 'done') onClose();
        else setStep(after);
      },
      (err: unknown) => {
        setStep(removeFlow(next, { type: 'failed', message: errorText(err) }));
      },
    );
  };

  const busy = step.kind === 'removing';
  const dirty = step.kind === 'dirty' || (step.kind === 'removing' && step.force);
  const files = step.kind === 'dirty' || step.kind === 'removing' ? step.files : [];
  const error = step.kind === 'confirm' || step.kind === 'dirty' ? step.error : undefined;

  let actions: React.JSX.Element;
  if (step.kind === 'dirty' && step.confirming) {
    actions = (
      <>
        <button
          type="button"
          className="btn ml-auto"
          onClick={() => {
            dispatch({ type: 'back' });
          }}
        >
          Back
        </button>
        <button
          type="button"
          autoFocus
          className="btn btn-danger border-danger/50 text-danger"
          data-testid="remove-confirm-force"
          onClick={() => {
            dispatch({ type: 'confirmDiscard' });
          }}
        >
          Discard {files.length} {files.length === 1 ? 'change' : 'changes'} and remove
        </button>
      </>
    );
  } else if (dirty) {
    actions = (
      <>
        <button type="button" className="btn ml-auto" disabled={busy} onClick={onClose}>
          Keep agent
        </button>
        <button
          type="button"
          autoFocus
          className="btn btn-danger"
          disabled={busy}
          data-testid="remove-anyway"
          onClick={() => {
            dispatch({ type: 'removeAnyway' });
          }}
        >
          {busy ? 'Removing' : 'Remove anyway'}
        </button>
      </>
    );
  } else {
    actions = (
      <>
        <button type="button" className="btn ml-auto" disabled={busy} onClick={onClose}>
          Cancel
        </button>
        <button
          type="button"
          autoFocus
          className="btn btn-danger"
          disabled={busy}
          data-testid="remove-confirm"
          onClick={() => {
            dispatch({ type: 'submit' });
          }}
        >
          {busy ? 'Removing' : 'Remove'}
        </button>
      </>
    );
  }

  return (
    <div
      role="dialog"
      aria-modal="true"
      aria-labelledby="remove-agent-title"
      className="w-[min(520px,92vw)] rounded-lg border border-white/10 bg-panel shadow-2xl shadow-black/50"
      data-testid="remove-agent-dialog"
      data-step={step.kind}
      onMouseDown={(e) => {
        e.stopPropagation();
      }}
      onKeyDown={(e) => {
        if (e.key === 'Escape' && !busy) {
          e.preventDefault();
          onClose();
        }
      }}
    >
      <div className="px-5 pt-4 pb-3">
        <h2 id="remove-agent-title" className="text-sm font-medium text-fg">
          Remove {info.name}?
        </h2>
        <p className="mt-1.5 text-xs leading-relaxed text-muted">
          {isEnded(info.status) ? 'Forgets this agent' : 'Stops this agent and forgets it'}, along
          with its transcript.
        </p>

        {worktree !== undefined && !dirty && (
          <label className="mt-3 flex items-start gap-2 text-xs text-fg/85">
            <input
              type="checkbox"
              className="mt-0.5 accent-[var(--color-accent)]"
              checked={step.kind === 'confirm' ? step.removeWorktree : true}
              disabled={busy}
              data-testid="remove-worktree"
              onChange={() => {
                dispatch({ type: 'toggleWorktree' });
              }}
            />
            <span>
              Also remove its worktree
              <span className="mt-0.5 block font-mono text-[11px] break-all text-faint">
                {worktree.path}
              </span>
              <span className="mt-0.5 block text-[11px] text-faint">
                Branch <span className="font-mono">{worktree.branch}</span> is kept either way.
              </span>
              <span className="mt-0.5 block text-[11px] text-faint" data-testid="ignored-note">
                Files git ignores in it (such as <span className="font-mono">.env</span>, build
                output or caches) are deleted with it and are not checked first.
              </span>
            </span>
          </label>
        )}

        {dirty && (
          <div className="mt-3" data-testid="remove-dirty">
            <p className="text-xs text-st-approval">
              The worktree has uncommitted changes, so it was kept (and so was the agent).
            </p>
            <ul className="scroll-quiet mt-2 max-h-40 overflow-y-auto rounded border border-line bg-chrome px-2.5 py-1.5 font-mono text-[11px] text-fg/80">
              {files.map((f) => (
                <li key={f} className="truncate" title={f} data-testid="dirty-file">
                  {relPath(f, worktree?.path)}
                </li>
              ))}
            </ul>
            {step.kind === 'dirty' && step.confirming && (
              <p className="mt-2 text-xs text-danger">
                These changes are lost for good. The branch keeps only what was committed.
              </p>
            )}
          </div>
        )}

        {error !== undefined && (
          <p className="mt-3 text-xs break-words text-danger" role="alert">
            {error}
          </p>
        )}
      </div>
      <footer className="flex items-center gap-2 border-t border-line px-5 py-3">{actions}</footer>
    </div>
  );
}

function closeRemoveDialog(): void {
  useAgents.getState().setRemoveTarget(null);
}

/** Modal for removing an agent (opened by Remove buttons and the remove shortcut). */
export function RemoveAgentDialog(): React.JSX.Element | null {
  const target = useAgents((s) => s.removeTarget);
  const info = useAgents((s) => (target === null ? undefined : s.agents[target]));
  if (target === null || info === undefined) return null;
  return (
    <div
      className="fixed inset-0 z-40 flex items-start justify-center bg-black/45 pt-[16vh]"
      onMouseDown={closeRemoveDialog}
    >
      <RemoveAgentForm key={target} info={info} onClose={closeRemoveDialog} />
    </div>
  );
}
