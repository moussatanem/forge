import type { HarnessInfo, RepoDetection } from '@forge/protocol';
import { useEffect, useReducer, useRef, useState } from 'react';
import { parseArgv } from '../agents/argv';
import { createAgent, listHarnesses } from '../agents/controller';
import { errorText } from '../agents/errors';
import { availableAlternative } from '../agents/format';
import { branchProblem, describeDetection, detectFolder } from '../agents/location';
import { worktreeKey } from '../layout/workspaces';
import { PLATFORM } from '../platform';
import {
  addProjectFlow,
  awaitWorktreeReady,
  createWorktree,
  openAgentTab,
  removeWorktree,
  requestRemoveWorktree,
} from '../sidebar/controller';
import { useAgents } from '../store/agents';
import { useLayout } from '../store/layout';
import { useWorkspace } from '../store/workspace';
import {
  branchPreview,
  flowReduce,
  INITIAL_FLOW,
  isBusy,
  startAgentStage,
  startFlow,
  type FlowDeps,
  type FlowInput,
} from './composer-flow';
import { ArgvPreview, CopyableCommand, HarnessRow } from './HarnessPicker';

const DEMO_ID = 'demo';
const DEMO_PROMPT = 'demo';
const CUSTOM_ID = 'custom';
/** Pseudo harness: a plain terminal tab in the new worktree. */
const BLANK_ID = 'blank';

/**
 * Scratch folder made by main for the Demo agent in folder mode, reused until an agent is created
 * in it, so opening the composer repeatedly does not litter the temp dir.
 */
let scratchDir: string | null = null;

async function ensureScratchDir(): Promise<string> {
  scratchDir ??= await window.forge.createScratchDir();
  return scratchDir;
}

const DEPS: FlowDeps = {
  createWorktree,
  awaitReady: (path) => awaitWorktreeReady(path),
  createAgent,
  openAgent: (id, worktree) => {
    openAgentTab(id, {
      first: true,
      ...(worktree !== null ? { workspace: worktreeKey(worktree) } : {}),
    });
  },
  openTerminal: (worktree) => {
    useLayout.getState().openTab(worktreeKey(worktree), { kind: 'terminal' });
  },
};

type Mode = 'worktree' | 'folder';

function ModeToggle({
  value,
  onChange,
  disabled,
}: {
  value: Mode;
  onChange: (m: Mode) => void;
  disabled: boolean;
}): React.JSX.Element {
  const options: readonly { v: Mode; label: string }[] = [
    { v: 'worktree', label: 'New git worktree' },
    { v: 'folder', label: 'Existing folder' },
  ];
  return (
    <div role="radiogroup" aria-label="Run in" className="grid grid-cols-2 gap-1.5">
      {options.map((o) => (
        <button
          key={o.v}
          type="button"
          role="radio"
          aria-checked={value === o.v}
          disabled={disabled}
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

function BlankRow({
  selected,
  onSelect,
}: {
  selected: boolean;
  onSelect: () => void;
}): React.JSX.Element {
  return (
    <div
      className={`flex gap-3 rounded border px-3 py-2 ${
        selected ? 'border-accent/50 bg-accent/[0.07]' : 'border-line hover:border-white/15'
      }`}
      data-testid="harness"
      data-harness-id={BLANK_ID}
    >
      <input
        id="harness-blank"
        type="radio"
        name="harness"
        className="mt-0.5 accent-[var(--color-accent)]"
        checked={selected}
        onChange={onSelect}
      />
      <label htmlFor="harness-blank" className="min-w-0 flex-1 text-[13px] text-fg">
        Blank terminal
        <span className="mt-0.5 block text-[11px] text-muted">
          Just a shell in the new worktree, no agent.
        </span>
      </label>
    </div>
  );
}

function Form({ onClose }: { onClose: () => void }): React.JSX.Element {
  const projects = useWorkspace((s) => s.projects);
  const target = useWorkspace((s) => s.composerTarget);
  const harnesses = useAgents((s) => s.harnesses);
  const [flow, dispatch] = useReducer(flowReduce, INITIAL_FLOW);
  const [mode, setMode] = useState<Mode>(projects.length > 0 ? 'worktree' : 'folder');
  const [project, setProject] = useState(target.project ?? projects[0]?.path ?? '');
  const [loadError, setLoadError] = useState<string | null>(null);
  const [harnessId, setHarnessId] = useState<string | null>(null);
  const [folder, setFolder] = useState('');
  const [detected, setDetected] = useState<RepoDetection | null>(null);
  const [name, setName] = useState('');
  const [branch, setBranch] = useState('');
  const [base, setBase] = useState('');
  const [command, setCommand] = useState('');
  const [prompt, setPrompt] = useState('');
  const [allowNpx, setAllowNpx] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const lastInput = useRef<FlowInput | null>(null);
  const busy = isBusy(flow);

  const blank = harnessId === BLANK_ID;
  const harness = harnesses?.find((h) => h.id === harnessId) ?? null;
  const isCustom = harnessId === CUSTOM_ID;
  const projectEntry = projects.find((p) => p.path === project);

  const select = (h: HarnessInfo | typeof BLANK_ID): void => {
    setError(null);
    if (h === BLANK_ID) {
      setHarnessId(BLANK_ID);
      return;
    }
    setHarnessId(h.id);
    if (h.id === DEMO_ID) {
      setPrompt((p) => (p === '' ? DEMO_PROMPT : p));
      if (mode === 'folder' && (folder === '' || folder === scratchDir)) {
        ensureScratchDir().then(setFolder, (err: unknown) => {
          setError(`Cannot create a scratch folder: ${errorText(err)}`);
        });
      }
    } else {
      setPrompt((p) => (p === DEMO_PROMPT ? '' : p));
      if (folder === scratchDir) setFolder('');
    }
  };

  // Fresh detection on open; default to the Demo agent, else the first available harness.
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
    // Runs once per opening; `select` only reads state set before the call.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  // What the folder is (repository, project, plain), as the daemon sees it.
  useEffect(() => {
    if (mode !== 'folder') return;
    let live = true;
    const timer = setTimeout(() => {
      detectFolder(folder).then(
        (d) => {
          if (live) setDetected(d);
        },
        () => undefined,
      );
    }, 250);
    return () => {
      live = false;
      clearTimeout(timer);
    };
  }, [folder, mode]);

  // Success closes the composer.
  useEffect(() => {
    if (flow.kind === 'done') {
      if (folder === scratchDir) scratchDir = null;
      onClose();
    }
  }, [flow.kind, folder, onClose]);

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

  const argv = isCustom ? parseArgv(command) : null;
  const branchError = mode === 'worktree' ? branchProblem(branch.trim()) : null;
  const folderOk = folder.trim().startsWith('/');
  const targetOk = mode === 'worktree' ? projectEntry !== undefined : folderOk;
  const harnessOk = blank ? mode === 'worktree' : harness?.available === true;
  const canSubmit =
    flow.kind === 'editing' &&
    harnessOk &&
    targetOk &&
    branchError === null &&
    (argv === null || argv.ok) &&
    (harness?.viaNpx !== true || allowNpx);

  const buildInput = (): FlowInput => ({
    mode,
    project,
    folder: folder.trim(),
    harnessId: blank ? null : (harness?.id ?? null),
    name,
    branch,
    base: base.trim() !== '' ? base : (projectEntry?.defaultBase ?? ''),
    prompt: blank ? '' : prompt,
    ...(argv?.ok === true ? { command: [...argv.argv] } : {}),
    allowNpx: harness?.viaNpx === true && allowNpx,
  });

  const submit = (): void => {
    if (!canSubmit) return;
    const input = buildInput();
    lastInput.current = input;
    setError(null);
    void startFlow(DEPS, input, dispatch);
  };

  const retryAgent = (): void => {
    if (flow.kind !== 'partial' || lastInput.current === null) return;
    const input = lastInput.current;
    dispatch({ type: 'retryAgent' });
    void startAgentStage(DEPS, input, flow.worktree, dispatch);
  };

  const dismissFailed = (): void => {
    if (flow.kind === 'failed' && flow.worktree !== null) {
      // The daemon keeps a failed entry listed until it is dismissed.
      removeWorktree(flow.worktree).catch((err: unknown) => {
        setError(errorText(err));
      });
    }
    dispatch({ type: 'reset' });
  };

  return (
    <form
      className="flex max-h-[86vh] w-[min(620px,92vw)] flex-col overflow-hidden rounded-lg border border-white/10 bg-panel shadow-2xl shadow-black/50"
      onSubmit={(e) => {
        e.preventDefault();
        submit();
      }}
      onKeyDown={(e) => {
        if (e.key === 'Escape' && !busy) {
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
      data-testid="composer"
      data-flow={flow.kind}
    >
      <header className="border-b border-line px-5 py-3.5">
        <h2 className="text-sm font-medium text-fg">New worktree and agent</h2>
      </header>
      <div className="scroll-quiet min-h-0 flex-1 overflow-y-auto">
        <fieldset
          disabled={busy || flow.kind === 'partial' || flow.kind === 'failed'}
          className="min-w-0 space-y-5 border-0 px-5 py-4"
        >
          <div>
            <div className="mb-1.5 text-xs text-muted">Run in</div>
            <ModeToggle
              value={mode}
              disabled={busy}
              onChange={(m) => {
                setMode(m);
                if (m === 'worktree' && harnessId === null) setHarnessId(null);
                if (m === 'folder' && blank) setHarnessId(null);
              }}
            />
            <p className="mt-1.5 text-[11px] text-faint">
              {mode === 'worktree'
                ? 'Forge adds a worktree of the project on a new branch, so the agent never touches your checkout.'
                : 'The agent works directly in this folder. For a git repository, a worktree keeps its changes apart.'}
            </p>
          </div>

          {mode === 'worktree' ? (
            <div>
              <label className="mb-1.5 block text-xs text-muted" htmlFor="composer-project">
                Project
              </label>
              {projects.length === 0 ? (
                <p className="text-xs text-muted">
                  No projects yet.{' '}
                  <button
                    type="button"
                    className="underline hover:text-fg"
                    onClick={() => {
                      void addProjectFlow();
                    }}
                  >
                    Add a project
                  </button>
                  , or run in an existing folder.
                </p>
              ) : (
                <div className="flex gap-2">
                  <select
                    id="composer-project"
                    className="field"
                    value={project}
                    onChange={(e) => {
                      setProject(e.target.value);
                    }}
                  >
                    {projects.map((p) => (
                      <option key={p.path} value={p.path}>
                        {p.name}
                      </option>
                    ))}
                  </select>
                  <button
                    type="button"
                    className="btn h-[34px] shrink-0"
                    onClick={() => {
                      void addProjectFlow();
                    }}
                  >
                    Add project
                  </button>
                </div>
              )}
            </div>
          ) : (
            <div>
              <label className="mb-1.5 block text-xs text-muted" htmlFor="composer-folder">
                Folder
              </label>
              <div className="flex gap-2">
                <input
                  id="composer-folder"
                  autoFocus
                  className="field font-mono text-xs"
                  placeholder="/absolute/path/to/folder"
                  value={folder}
                  spellCheck={false}
                  onChange={(e) => {
                    setFolder(e.target.value);
                  }}
                />
                <button
                  type="button"
                  className="btn h-[34px] shrink-0"
                  onClick={() => {
                    window.forge
                      .pickDirectory(folder.startsWith('/') ? folder : undefined)
                      .then((p) => {
                        if (p !== null) setFolder(p);
                      })
                      .catch((err: unknown) => {
                        setError(errorText(err));
                      });
                  }}
                >
                  Browse
                </button>
              </div>
              {folder.trim() !== '' && !folderOk && (
                <p className="mt-1.5 text-[11px] text-danger" data-testid="location-error">
                  Use an absolute path
                </p>
              )}
              {folderOk && detected !== null && (
                <p className="mt-1.5 text-[11px] text-faint" data-testid="folder-detection">
                  {folder === scratchDir
                    ? 'A fresh scratch folder, so the Demo agent never touches a real project.'
                    : describeDetection(detected)}
                </p>
              )}
            </div>
          )}

          <div>
            <legend className="mb-2 text-xs text-muted">Agent</legend>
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
                {mode === 'worktree' && (
                  <BlankRow
                    selected={blank}
                    onSelect={() => {
                      select(BLANK_ID);
                    }}
                  />
                )}
              </div>
            )}
            {harness?.kind === 'pty' && !isCustom && (
              <p
                className="mt-2 rounded border border-line bg-chrome/60 px-3 py-2 text-[11px] leading-relaxed text-muted"
                data-testid="pty-harness-note"
              >
                Runs your normal interactive {harness.name} with your own login, in a terminal tab.
                Approvals happen in that terminal: Forge lists them in the Inbox and never answers
                them for you.
              </p>
            )}
          </div>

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

          {mode === 'worktree' && (
            <div className="grid grid-cols-2 gap-3">
              <div>
                <label className="mb-1.5 block text-xs text-muted" htmlFor="agent-branch">
                  Branch <span className="text-faint">(optional)</span>
                </label>
                <input
                  id="agent-branch"
                  className="field font-mono text-xs"
                  placeholder={branchPreview(name)}
                  value={branch}
                  spellCheck={false}
                  onChange={(e) => {
                    setBranch(e.target.value);
                  }}
                />
              </div>
              <div>
                <label className="mb-1.5 block text-xs text-muted" htmlFor="agent-base">
                  Base <span className="text-faint">(optional)</span>
                </label>
                <input
                  id="agent-base"
                  className="field font-mono text-xs"
                  placeholder={projectEntry?.defaultBase ?? 'default branch'}
                  value={base}
                  spellCheck={false}
                  onChange={(e) => {
                    setBase(e.target.value);
                  }}
                />
              </div>
              {branchError !== null && (
                <p
                  className="col-span-2 -mt-1 text-[11px] text-danger"
                  data-testid="location-error"
                >
                  {branchError}
                </p>
              )}
              <p className="col-span-2 -mt-1 text-[11px] text-faint">
                The daemon picks the final names; the branch is created from the base.
              </p>
            </div>
          )}

          {!blank && (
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
                  Handed to the agent when it starts. Forge never types it into a question or dialog
                  on screen; if it cannot be sent, the Inbox says so.
                </p>
              )}
            </div>
          )}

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
        </fieldset>
      </div>

      <div className="px-5 pb-3" aria-live="polite">
        {flow.kind === 'creatingWorktree' && (
          <p className="text-xs text-muted" data-testid="flow-status">
            Creating the worktree
          </p>
        )}
        {flow.kind === 'startingAgent' && (
          <p className="text-xs text-muted" data-testid="flow-status">
            {blank ? 'Opening a terminal' : 'Starting the agent'}
          </p>
        )}
        {flow.kind === 'failed' && (
          <div className="text-xs text-danger" role="alert" data-testid="flow-failed">
            <p className="break-words whitespace-pre-wrap">
              The worktree was not created: {flow.error}
            </p>
            <div className="mt-2 flex gap-2">
              <button type="button" className="btn h-6 px-2 text-[11px]" onClick={dismissFailed}>
                Dismiss
              </button>
              <button
                type="button"
                className="btn h-6 px-2 text-[11px]"
                onClick={() => {
                  dispatch({ type: 'reset' });
                }}
              >
                Edit and retry
              </button>
            </div>
          </div>
        )}
        {flow.kind === 'partial' && (
          <div className="text-xs text-danger" role="alert" data-testid="flow-partial">
            <p className="break-words whitespace-pre-wrap">
              The worktree was created, but the agent did not start: {flow.error}
            </p>
            <p className="mt-1 font-mono text-[11px] break-all text-faint">{flow.worktree}</p>
            <div className="mt-2 flex gap-2">
              <button
                type="button"
                className="btn btn-primary h-6 px-2 text-[11px]"
                data-testid="retry-agent"
                onClick={retryAgent}
              >
                Start agent again
              </button>
              <button
                type="button"
                className="btn btn-danger h-6 px-2 text-[11px]"
                data-testid="remove-partial"
                onClick={() => {
                  void requestRemoveWorktree(flow.worktree);
                  onClose();
                }}
              >
                Remove worktree
              </button>
              <button type="button" className="btn h-6 px-2 text-[11px]" onClick={onClose}>
                Keep worktree
              </button>
            </div>
          </div>
        )}
        {error !== null && (
          <div className="text-xs break-words whitespace-pre-wrap text-danger" role="alert">
            {error}
            {harness?.installHint !== undefined && !harness.available && (
              <CopyableCommand text={harness.installHint} />
            )}
          </div>
        )}
      </div>

      <footer className="flex items-center gap-2 border-t border-line px-5 py-3">
        <span className="text-[11px] text-faint">
          {PLATFORM === 'mac' ? '⌘' : 'Ctrl+'}Enter to start · Esc to cancel
        </span>
        <button type="button" className="btn ml-auto" disabled={busy} onClick={onClose}>
          Cancel
        </button>
        <button type="submit" className="btn btn-primary" disabled={!canSubmit}>
          {busy ? 'Working' : mode === 'worktree' ? 'Create' : 'Start'}
        </button>
      </footer>
    </form>
  );
}

/** Modal that makes a worktree and starts an agent (or a terminal) in it (D-046). */
export function Composer(): React.JSX.Element | null {
  const open = useAgents((s) => s.newAgentOpen);
  if (!open) return null;
  const close = (): void => {
    useAgents.getState().setNewAgentOpen(false);
  };
  return (
    <div
      className="fixed inset-0 z-40 flex items-start justify-center bg-black/45 pt-[8vh]"
      onMouseDown={close}
    >
      <Form onClose={close} />
    </div>
  );
}
