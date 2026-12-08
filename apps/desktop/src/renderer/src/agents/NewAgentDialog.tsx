import type { AgentCreateParams, HarnessInfo } from '@forge/protocol';
import { useEffect, useRef, useState } from 'react';
import { PLATFORM } from '../platform';
import { useAgents } from '../store/agents';
import { parseArgv, quoteArg } from './argv';
import { createAgent, listHarnesses, showAgent } from './controller';
import { errorText, gitErrorOf, harnessUnavailableOf } from './errors';
import { availableAlternative } from './format';
import { buildLocation, type RunIn } from './location';

const DEMO_ID = 'demo';
const DEMO_PROMPT = 'demo';
const CUSTOM_ID = 'custom';
/**
 * Scratch folder made by main for the Demo agent, reused until an agent is created in it, so
 * opening the dialog repeatedly does not litter the temp dir.
 */
let scratchDir: string | null = null;

async function ensureScratchDir(): Promise<string> {
  scratchDir ??= await window.forge.createScratchDir();
  return scratchDir;
}

/** Copies `text` to the clipboard; resolves false when the clipboard is unavailable. */
function copyText(text: string): Promise<boolean> {
  return navigator.clipboard.writeText(text).then(
    () => true,
    () => false,
  );
}

/** A command the user may want to run themselves (install hint), with a copy button. */
export function CopyableCommand({ text }: { text: string }): React.JSX.Element {
  const [copied, setCopied] = useState<boolean | null>(null);
  return (
    <span className="mt-1 flex items-start gap-2" data-testid="install-hint">
      <code className="min-w-0 flex-1 rounded border border-line bg-chrome px-2 py-1 font-mono text-[11px] break-all text-fg/85 select-text">
        {text}
      </code>
      <button
        type="button"
        className="btn h-6 shrink-0 px-2 text-[11px]"
        onClick={(e) => {
          e.preventDefault();
          void copyText(text).then(setCopied);
        }}
      >
        {copied === true ? 'Copied' : copied === false ? 'Copy failed' : 'Copy'}
      </button>
    </span>
  );
}

function HarnessRow({
  h,
  selected,
  onSelect,
  alternative,
}: {
  h: HarnessInfo;
  selected: boolean;
  onSelect: () => void;
  /** A harness that works today in place of this unavailable one. */
  alternative: { readonly harness: HarnessInfo; readonly pick: () => void } | null;
}): React.JSX.Element {
  return (
    <div
      className={`flex gap-3 rounded border px-3 py-2 ${
        !h.available
          ? 'border-line opacity-80'
          : selected
            ? 'border-accent/50 bg-accent/[0.07]'
            : 'border-line hover:border-white/15'
      }`}
      data-testid="harness"
      data-harness-id={h.id}
    >
      <input
        id={`harness-${h.id}`}
        type="radio"
        name="harness"
        className="mt-0.5 accent-[var(--color-accent)]"
        checked={selected}
        disabled={!h.available}
        onChange={onSelect}
      />
      <span className="min-w-0 flex-1">
        <label htmlFor={`harness-${h.id}`} className="flex items-center gap-2 text-[13px] text-fg">
          {h.name}
          {h.kind === 'pty' && (
            <span className="rounded border border-line px-1 font-mono text-[10px] leading-4 text-muted">
              terminal
            </span>
          )}
          {h.version !== undefined && (
            <span className="font-mono text-[11px] text-faint">{h.version}</span>
          )}
          <span className={`ml-auto text-[11px] ${h.available ? 'text-st-done' : 'text-faint'}`}>
            {h.available ? (h.viaNpx === true ? 'Available via npx' : 'Available') : 'Not found'}
          </span>
        </label>
        {!h.available && h.missingReason !== undefined && (
          <span className="mt-0.5 block text-[11px] text-muted">{h.missingReason}</span>
        )}
        {(!h.available || h.viaNpx === true) && h.installHint !== undefined && (
          <CopyableCommand text={h.installHint} />
        )}
        {alternative !== null && (
          <span className="mt-1.5 flex items-center gap-2 text-[11px] text-muted">
            <span>{alternative.harness.name} is available instead.</span>
            <button
              type="button"
              className="btn h-6 px-2 text-[11px]"
              data-testid="use-alternative"
              onClick={alternative.pick}
            >
              Use {alternative.harness.name}
            </button>
          </span>
        )}
      </span>
    </div>
  );
}

/** Live preview of the argv the custom harness will run. */
function ArgvPreview({ command }: { command: string }): React.JSX.Element | null {
  if (command.trim() === '') return null;
  const parsed = parseArgv(command);
  if (!parsed.ok) {
    return (
      <p className="mt-1.5 text-[11px] text-danger" data-testid="argv-error">
        {parsed.error}
      </p>
    );
  }
  return (
    <div className="mt-1.5 flex flex-wrap items-center gap-1" data-testid="argv-preview">
      <span className="mr-1 text-[11px] text-faint">Runs</span>
      {parsed.argv.map((a, i) => (
        <code
          // Arguments may repeat; their position is their identity.
          key={i}
          className={`rounded border px-1.5 font-mono text-[11px] leading-5 break-all ${
            i === 0 ? 'border-accent/30 text-fg' : 'border-line text-fg/80'
          }`}
          data-testid="argv-item"
        >
          {quoteArg(a)}
        </code>
      ))}
    </div>
  );
}

function RunInToggle({
  value,
  onChange,
}: {
  value: RunIn;
  onChange: (v: RunIn) => void;
}): React.JSX.Element {
  const options: readonly { v: RunIn; label: string }[] = [
    { v: 'dir', label: 'Directory' },
    { v: 'worktree', label: 'New git worktree' },
  ];
  return (
    <div role="radiogroup" aria-label="Run in" className="grid grid-cols-2 gap-1.5">
      {options.map((o) => (
        <button
          key={o.v}
          type="button"
          role="radio"
          aria-checked={value === o.v}
          data-testid="run-in"
          data-run-in={o.v}
          className={`rounded border px-3 py-1.5 text-left text-xs ${
            value === o.v
              ? 'border-accent/50 bg-accent/[0.07] text-fg'
              : 'border-line text-muted hover:border-white/15 hover:text-fg'
          }`}
          onClick={() => {
            onChange(o.v);
          }}
        >
          {o.label}
        </button>
      ))}
    </div>
  );
}

function Form({ onClose }: { onClose: () => void }): React.JSX.Element {
  const harnesses = useAgents((s) => s.harnesses);
  const [loadError, setLoadError] = useState<string | null>(null);
  const [harnessId, setHarnessId] = useState<string | null>(null);
  const [dir, setDir] = useState('');
  const [runIn, setRunIn] = useState<RunIn>('dir');
  const [branch, setBranch] = useState('');
  const [command, setCommand] = useState('');
  const [name, setName] = useState('');
  const [prompt, setPrompt] = useState('');
  const [allowNpx, setAllowNpx] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [hint, setHint] = useState<string | null>(null);
  /** Harness id the last HarnessUnavailable error suggested instead. */
  const [suggested, setSuggested] = useState<string | undefined>(undefined);
  const [submitting, setSubmitting] = useState(false);
  const dirRef = useRef<HTMLInputElement>(null);

  const harness = harnesses?.find((h) => h.id === harnessId) ?? null;
  const suggestion = availableAlternative(harnesses, suggested);
  const isCustom = harnessId === CUSTOM_ID;

  // Picks a harness and adjusts the defaults that belong to it.
  const select = (h: HarnessInfo): void => {
    setHarnessId(h.id);
    setError(null);
    setHint(null);
    setSuggested(undefined);
    if (h.id === DEMO_ID) {
      setPrompt((p) => (p === '' ? DEMO_PROMPT : p));
      if (runIn === 'dir' && (dir === '' || dir === scratchDir)) {
        ensureScratchDir().then(setDir, (err: unknown) => {
          setError(`Cannot create a scratch folder: ${errorText(err)}`);
        });
      }
    } else {
      setPrompt((p) => (p === DEMO_PROMPT ? '' : p));
      if (dir === scratchDir) setDir('');
    }
  };

  // Fresh detection on open; then default to the Demo agent, else the first available harness.
  useEffect(() => {
    let live = true;
    listHarnesses().then(
      () => {
        const list = useAgents.getState().harnesses ?? [];
        const first =
          list.find((h) => h.id === DEMO_ID && h.available) ?? list.find((h) => h.available);
        if (live && first !== undefined) select(first);
      },
      (err: unknown) => {
        if (live) setLoadError(errorText(err));
      },
    );
    return () => {
      live = false;
    };
    // Runs once per dialog opening; `select` only reads state set before the call.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  // An unavailable harness offers the one the daemon names as its stand-in, if usable now.
  const altFor = (h: HarnessInfo): { harness: HarnessInfo; pick: () => void } | null => {
    if (h.available) return null;
    const alt = availableAlternative(harnesses, h.alternative);
    return alt === null
      ? null
      : {
          harness: alt,
          pick: () => {
            select(alt);
          },
        };
  };

  const location = buildLocation(runIn, dir, branch);
  const argv = isCustom ? parseArgv(command) : null;
  const canSubmit =
    harness !== null &&
    harness.available &&
    location.ok &&
    (argv === null || argv.ok) &&
    (harness.viaNpx !== true || allowNpx) &&
    !submitting;

  const submit = (): void => {
    if (!canSubmit) return;
    const params: AgentCreateParams = {
      harnessId: harness.id,
      location: location.location,
      ...(argv?.ok === true ? { command: [...argv.argv] } : {}),
      ...(name.trim() !== '' ? { name: name.trim() } : {}),
      // Sent exactly as typed (N13); only an all-blank prompt is left out.
      ...(prompt.trim() !== '' ? { prompt } : {}),
      ...(harness.viaNpx === true && allowNpx ? { allowNpx: true } : {}),
    };
    setSubmitting(true);
    setError(null);
    setHint(null);
    setSuggested(undefined);
    createAgent(params)
      .then((id) => {
        if (dir === scratchDir) scratchDir = null;
        onClose();
        showAgent(id);
      })
      .catch((err: unknown) => {
        const git = gitErrorOf(err);
        const unavailable = harnessUnavailableOf(err);
        setError(
          git?.stderr !== undefined ? `${errorText(err)}\n${git.stderr.trim()}` : errorText(err),
        );
        setHint(unavailable?.installHint ?? null);
        setSuggested(unavailable?.alternative ?? harness.alternative);
      })
      .finally(() => {
        setSubmitting(false);
      });
  };

  const dirLabel = runIn === 'worktree' ? 'Repository' : 'Folder';
  const locationError =
    !location.ok && (dir.trim() !== '' || branch.trim() !== '') ? location.error : null;

  return (
    <form
      className="flex max-h-[86vh] w-[min(620px,92vw)] flex-col overflow-hidden rounded-lg border border-white/10 bg-panel shadow-2xl shadow-black/50"
      onSubmit={(e) => {
        e.preventDefault();
        submit();
      }}
      onKeyDown={(e) => {
        if (e.key === 'Escape') {
          e.preventDefault();
          onClose();
        } else if (e.key === 'Enter' && (PLATFORM === 'mac' ? e.metaKey : e.ctrlKey)) {
          e.preventDefault();
          submit();
        }
      }}
      onMouseDown={(e) => {
        e.stopPropagation();
      }}
      data-testid="new-agent-dialog"
    >
      <header className="border-b border-line px-5 py-3.5">
        <h2 className="text-sm font-medium text-fg">New agent</h2>
      </header>
      <div className="scroll-quiet min-h-0 flex-1 space-y-5 overflow-y-auto px-5 py-4">
        <fieldset>
          <legend className="mb-2 text-xs text-muted">Harness</legend>
          {loadError !== null ? (
            <p className="text-xs text-danger">Cannot list harnesses: {loadError}</p>
          ) : harnesses === null ? (
            <p className="text-xs text-muted">Detecting installed harnesses</p>
          ) : (
            <div className="space-y-1.5">
              {harnesses.map((h) => (
                <HarnessRow
                  key={h.id}
                  h={h}
                  selected={h.id === harnessId}
                  onSelect={() => {
                    select(h);
                  }}
                  alternative={altFor(h)}
                />
              ))}
            </div>
          )}
          {harness?.kind === 'pty' && !isCustom && (
            <p
              className="mt-2 rounded border border-line bg-chrome/60 px-3 py-2 text-[11px] leading-relaxed text-muted"
              data-testid="pty-harness-note"
            >
              Runs your normal interactive {harness.name} with your own login, in a terminal Forge
              shows. Approvals happen in that terminal: Forge lists them in the Inbox and never
              answers them for you.
            </p>
          )}
        </fieldset>

        {isCustom && (
          <div>
            <label className="mb-1.5 block text-xs text-muted" htmlFor="agent-command">
              Command
            </label>
            <input
              id="agent-command"
              className="field font-mono text-xs"
              placeholder={`my-agent --flag "two words"`}
              value={command}
              spellCheck={false}
              onChange={(e) => {
                setCommand(e.target.value);
              }}
            />
            <ArgvPreview command={command} />
            <p className="mt-1.5 text-[11px] text-faint">
              Split like a shell does (quotes and backslashes), but run directly: no variables,
              globs or pipes. For those, use{' '}
              <code className="font-mono">sh -c &apos;...&apos;</code>.
            </p>
          </div>
        )}

        <div>
          <div className="mb-1.5 text-xs text-muted">Run in</div>
          <RunInToggle
            value={runIn}
            onChange={(v) => {
              setRunIn(v);
              // The scratch folder is never a repository.
              if (v === 'worktree' && dir === scratchDir) setDir('');
            }}
          />
          <p className="mt-1.5 text-[11px] text-faint">
            {runIn === 'worktree'
              ? 'Forge adds a worktree of the repository on a new branch, so the agent never touches your checkout.'
              : 'The agent works directly in this folder. For a git repository, a worktree keeps its changes apart.'}
          </p>
        </div>

        <div>
          <label className="mb-1.5 block text-xs text-muted" htmlFor="agent-dir">
            {dirLabel}
          </label>
          <div className="flex gap-2">
            <input
              id="agent-dir"
              ref={dirRef}
              autoFocus
              className="field font-mono text-xs"
              placeholder={
                runIn === 'worktree' ? '/absolute/path/to/repository' : '/absolute/path/to/folder'
              }
              value={dir}
              spellCheck={false}
              onChange={(e) => {
                setDir(e.target.value);
              }}
            />
            <button
              type="button"
              className="btn h-[34px] shrink-0"
              onClick={() => {
                window.forge
                  .pickDirectory(dir.startsWith('/') ? dir : undefined)
                  .then((p) => {
                    if (p !== null) setDir(p);
                    dirRef.current?.focus();
                  })
                  .catch((err: unknown) => {
                    setError(errorText(err));
                  });
              }}
            >
              Browse
            </button>
          </div>
          {harnessId === DEMO_ID && dir === scratchDir && dir !== '' && (
            <p className="mt-1.5 text-[11px] text-faint">
              A fresh scratch folder, so the Demo agent never touches a real project.
            </p>
          )}
        </div>

        {runIn === 'worktree' && (
          <div>
            <label className="mb-1.5 block text-xs text-muted" htmlFor="agent-branch">
              Branch <span className="text-faint">(optional, created from HEAD)</span>
            </label>
            <input
              id="agent-branch"
              className="field font-mono text-xs"
              placeholder="forge/<name>-<id>"
              value={branch}
              spellCheck={false}
              onChange={(e) => {
                setBranch(e.target.value);
              }}
            />
          </div>
        )}
        {locationError !== null && (
          <p className="-mt-3 text-[11px] text-danger" data-testid="location-error">
            {locationError}
          </p>
        )}

        <div>
          <label className="mb-1.5 block text-xs text-muted" htmlFor="agent-name">
            Name <span className="text-faint">(optional)</span>
          </label>
          <input
            id="agent-name"
            className="field"
            placeholder={harness?.name ?? 'Agent'}
            value={name}
            onChange={(e) => {
              setName(e.target.value);
            }}
          />
        </div>

        <div>
          <label className="mb-1.5 block text-xs text-muted" htmlFor="agent-prompt">
            First prompt <span className="text-faint">(optional)</span>
          </label>
          <textarea
            id="agent-prompt"
            className="field scroll-quiet resize-y leading-snug"
            rows={3}
            value={prompt}
            onChange={(e) => {
              setPrompt(e.target.value);
            }}
          />
          {harnessId === DEMO_ID && (
            <p className="mt-1.5 text-[11px] text-faint">
              The Demo agent understands: demo, permission, cancel, error, slow, multi-turn.
            </p>
          )}
          {harness?.kind === 'pty' && (
            <p className="mt-1.5 text-[11px] text-faint">
              Handed to the agent when it starts. Forge never types it into a question or dialog on
              screen; if it cannot be sent, the Inbox says so.
            </p>
          )}
        </div>

        {harness?.viaNpx === true && (
          <label className="flex items-start gap-2 text-xs text-fg/85">
            <input
              type="checkbox"
              className="mt-0.5 accent-[var(--color-accent)]"
              checked={allowNpx}
              onChange={(e) => {
                setAllowNpx(e.target.checked);
              }}
            />
            <span>
              Allow launching through npx. This downloads and runs a pinned package from the npm
              registry.
            </span>
          </label>
        )}

        {error !== null && (
          <div className="text-xs break-words whitespace-pre-wrap text-danger" role="alert">
            {error}
            {hint !== null && <CopyableCommand text={hint} />}
            {suggestion !== null && (
              <span className="mt-1.5 flex items-center gap-2 text-[11px] text-muted">
                {suggestion.name} is available instead.
                <button
                  type="button"
                  className="btn h-6 px-2 text-[11px]"
                  data-testid="use-suggested"
                  onClick={() => {
                    select(suggestion);
                  }}
                >
                  Use {suggestion.name}
                </button>
              </span>
            )}
          </div>
        )}
      </div>
      <footer className="flex items-center gap-2 border-t border-line px-5 py-3">
        <span className="text-[11px] text-faint">
          {PLATFORM === 'mac' ? '⌘' : 'Ctrl+'}Enter to start · Esc to cancel
        </span>
        <button type="button" className="btn ml-auto" onClick={onClose}>
          Cancel
        </button>
        <button type="submit" className="btn btn-primary" disabled={!canSubmit}>
          {submitting ? 'Starting' : 'Start agent'}
        </button>
      </footer>
    </form>
  );
}

/** Modal for `agent.create` (harness, location, name, first prompt). */
export function NewAgentDialog(): React.JSX.Element | null {
  const open = useAgents((s) => s.newAgentOpen);
  if (!open) return null;
  const close = (): void => {
    useAgents.getState().setNewAgentOpen(false);
  };
  return (
    <div
      className="fixed inset-0 z-40 flex items-start justify-center bg-black/45 pt-[10vh]"
      onMouseDown={close}
    >
      <Form onClose={close} />
    </div>
  );
}
