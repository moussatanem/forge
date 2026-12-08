import type { RecorderForkResult, RunId } from '@forge/protocol';
import { useEffect, useState } from 'react';
import { listHarnesses } from '../agents/controller';
import { errorText } from '../agents/errors';
import { HarnessRow } from '../composer/HarnessPicker';
import { useAgents } from '../store/agents';
import { useRecorder } from '../store/recorder';
import { submitFork } from './flows';
import { Modal } from './Modal';

/**
 * Fork a run at a step: a new agent in a new worktree that starts from that step's files, with
 * a generated summary of the run so far and your instruction.
 */
export function ForkDialog({
  runId,
  seq,
  onClose,
}: {
  runId: RunId;
  seq: number;
  onClose: () => void;
}): React.JSX.Element {
  const harnesses = useAgents((s) => s.harnesses);
  const run = useRecorder((s) => s.runs[runId]);
  const [harnessId, setHarnessId] = useState<string | null>(run?.harnessId ?? null);
  const [name, setName] = useState('');
  const [instruction, setInstruction] = useState('');
  const [allowNpx, setAllowNpx] = useState(false);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [result, setResult] = useState<RecorderForkResult | null>(null);

  useEffect(() => {
    listHarnesses().catch((err: unknown) => {
      setError(errorText(err));
    });
  }, []);

  const chosen = harnesses?.find((h) => h.id === harnessId) ?? null;
  const ready = chosen?.available === true && (chosen.viaNpx !== true || allowNpx);

  const submit = (): void => {
    if (!ready || busy) return;
    setBusy(true);
    setError(null);
    submitFork({ runId, seq, harnessId, name, instruction, allowNpx }).then(
      (r) => {
        if (r.primerPath === undefined) onClose();
        else {
          setResult(r);
          setBusy(false);
        }
      },
      (err: unknown) => {
        setError(errorText(err));
        setBusy(false);
      },
    );
  };

  if (result?.primerPath !== undefined) {
    return (
      <Modal label="Fork created" onClose={onClose}>
        <div className="px-5 py-4 text-xs text-muted">
          <p>
            This harness takes no first prompt, so the summary of the run was written to a file in
            the new worktree. Ask the agent to read it:
          </p>
          <code
            className="mt-2 block rounded border border-line bg-chrome px-2 py-1 font-mono text-[11px] break-all text-fg/85 select-text"
            data-testid="fork-primer"
          >
            {result.primerPath}
          </code>
        </div>
        <footer className="flex border-t border-line px-5 py-3">
          <button type="button" autoFocus className="btn btn-primary ml-auto" onClick={onClose}>
            Done
          </button>
        </footer>
      </Modal>
    );
  }

  return (
    <Modal label={`Fork from step ${String(seq)}`} onClose={onClose} busy={busy}>
      <div className="scroll-quiet min-h-0 flex-1 space-y-3 overflow-y-auto px-5 py-4 text-xs text-muted">
        <p className="leading-relaxed">
          Starts a new agent in a new worktree with the files as they were after step {seq}. It gets
          a summary of what happened, then your instruction. Nothing in the original run changes.
        </p>
        <div className="space-y-1.5" data-testid="fork-harnesses">
          {harnesses === null ? (
            <p>Detecting installed harnesses</p>
          ) : (
            harnesses.map((h) => (
              <HarnessRow
                key={h.id}
                h={h}
                selected={h.id === harnessId}
                alternative={null}
                onSelect={() => {
                  setHarnessId(h.id);
                }}
              />
            ))
          )}
        </div>
        {chosen?.viaNpx === true && (
          <label className="flex items-center gap-2">
            <input
              type="checkbox"
              checked={allowNpx}
              onChange={(e) => {
                setAllowNpx(e.target.checked);
              }}
            />
            Allow running {chosen.name} through npx
          </label>
        )}
        <label className="block">
          <span className="mb-1 block">Name (optional)</span>
          <input
            className="field w-full"
            value={name}
            placeholder={run === undefined ? 'Agent' : `${run.agentName} (fork)`}
            onChange={(e) => {
              setName(e.target.value);
            }}
          />
        </label>
        <label className="block">
          <span className="mb-1 block">Instruction (optional)</span>
          <textarea
            className="field w-full"
            rows={3}
            value={instruction}
            placeholder="What should the fork do from here?"
            onChange={(e) => {
              setInstruction(e.target.value);
            }}
            onKeyDown={(e) => {
              if (e.key === 'Enter' && (e.metaKey || e.ctrlKey)) submit();
            }}
          />
        </label>
        {error !== null && (
          <p className="break-words text-danger" role="alert">
            {error}
          </p>
        )}
      </div>
      <footer className="flex items-center gap-2 border-t border-line px-5 py-3">
        <button type="button" className="btn ml-auto" disabled={busy} onClick={onClose}>
          Cancel
        </button>
        <button
          type="button"
          className="btn btn-primary"
          data-testid="fork-submit"
          disabled={!ready || busy}
          onClick={submit}
        >
          {busy ? 'Forking...' : 'Fork'}
        </button>
      </footer>
    </Modal>
  );
}
