import { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import type { DiffFile, DiffLine, WorktreeDiff } from '@forge/protocol';
import { call, DaemonError } from '../daemon';
import { useBlameGutter } from '../recorder/BlameGutter';
import { useAgents } from '../store/agents';
import {
  agentsForWorktree,
  buildTree,
  formatNote,
  KIND_CLASS,
  KIND_MARK,
  lineNumber,
  mergeDiff,
  needsHunks,
  STATUS_LABEL,
  totals,
  type HunkState,
  type TreeNode,
} from './diff-model';

/** Extra per-line gutter content (Phase 5 blame); rendered between the numbers and the text. */
export type DiffGutter = (file: DiffFile, line: DiffLine) => React.ReactNode;

interface Props {
  readonly worktreePath: string;
  readonly base?: string | undefined;
  readonly gutter?: DiffGutter | undefined;
}

function errMessage(err: unknown): string {
  return err instanceof Error ? err.message : String(err);
}

export function Counts({ a, d }: { a: number; d: number }): React.JSX.Element {
  return (
    <span className="shrink-0 tabular-nums">
      <span className="text-diff-add">+{a}</span> <span className="text-diff-del">-{d}</span>
    </span>
  );
}

interface NoteTarget {
  readonly file: DiffFile;
  readonly line: DiffLine;
}

function NoteBox({
  target,
  worktreePath,
  onClose,
}: {
  target: NoteTarget;
  worktreePath: string;
  onClose: () => void;
}): React.JSX.Element {
  const agentsMap = useAgents((s) => s.agents);
  const agents = useMemo(
    () => agentsForWorktree(agentsMap, worktreePath),
    [agentsMap, worktreePath],
  );
  const [agentId, setAgentId] = useState(agents[0]?.id ?? '');
  const [text, setText] = useState('');
  const [error, setError] = useState<string | null>(null);
  const [sending, setSending] = useState(false);
  const chosen = agents.some((a) => a.id === agentId) ? agentId : (agents[0]?.id ?? '');

  const send = (): void => {
    if (chosen === '' || text.trim() === '') return;
    setSending(true);
    setError(null);
    call('agent.prompt', { id: chosen, text: formatNote(target.file.path, target.line, text) })
      .then(onClose)
      .catch((err: unknown) => {
        // Never queue silently: an agent that cannot take a prompt now says so here.
        setError(err instanceof DaemonError ? err.message : errMessage(err));
        setSending(false);
      });
  };

  return (
    <div className="my-1 ml-16 mr-3 rounded border border-line bg-panel p-2 font-sans text-xs">
      {agents.length === 0 ? (
        <div className="text-muted">No agent is working in this worktree.</div>
      ) : (
        <>
          <div className="mb-1.5 flex items-center gap-2">
            <span className="text-muted">Send to</span>
            <select
              className="field py-0.5"
              value={chosen}
              onChange={(e) => {
                setAgentId(e.target.value);
              }}
            >
              {agents.map((a) => (
                <option key={a.id} value={a.id}>
                  {a.name} ({a.status})
                </option>
              ))}
            </select>
          </div>
          <textarea
            className="field w-full"
            rows={2}
            autoFocus
            placeholder="Note for the agent"
            value={text}
            onChange={(e) => {
              setText(e.target.value);
            }}
            onKeyDown={(e) => {
              if (e.key === 'Enter' && (e.metaKey || e.ctrlKey)) send();
              if (e.key === 'Escape') onClose();
            }}
          />
        </>
      )}
      {error !== null && (
        <div role="alert" className="mt-1 text-danger">
          {error}
        </div>
      )}
      <div className="mt-1.5 flex gap-2">
        {agents.length > 0 && (
          <button
            type="button"
            className="btn btn-primary"
            disabled={sending || text.trim() === ''}
            onClick={send}
          >
            Send note
          </button>
        )}
        <button type="button" className="btn" onClick={onClose}>
          Cancel
        </button>
      </div>
    </div>
  );
}

function FileSection({
  file,
  open,
  state,
  gutter,
  worktreePath,
  onToggle,
  onRetry,
}: {
  file: DiffFile;
  open: boolean;
  state: HunkState;
  gutter?: DiffGutter | undefined;
  worktreePath: string;
  onToggle: () => void;
  onRetry: () => void;
}): React.JSX.Element {
  const [note, setNote] = useState<(NoteTarget & { key: string }) | null>(null);
  return (
    <section data-file={file.path} className="border-b border-line">
      <button
        type="button"
        aria-expanded={open}
        onClick={onToggle}
        className="sticky top-0 z-10 flex w-full items-center gap-2 bg-chrome px-3 py-1 text-left text-xs hover:bg-panel"
      >
        <span className="w-3 text-faint">{open ? 'v' : '>'}</span>
        <span className="w-3 text-muted" title={file.status}>
          {STATUS_LABEL[file.status]}
        </span>
        <span className="min-w-0 flex-1 truncate">
          {file.oldPath !== undefined && (
            <span className="text-faint">
              {file.oldPath} {'->'}{' '}
            </span>
          )}
          {file.path}
        </span>
        {file.binary ? (
          <span className="text-faint">binary</span>
        ) : (
          <Counts a={file.additions} d={file.deletions} />
        )}
      </button>
      {open && (
        <div className="font-mono text-[12px] leading-[18px]">
          {file.binary && <div className="px-3 py-1 text-faint">Binary file not shown.</div>}
          {state === 'loading' && <div className="px-3 py-1 text-muted">Loading...</div>}
          {state === 'error' && (
            <div className="px-3 py-1 text-danger">
              Could not load this file.{' '}
              <button type="button" className="underline" onClick={onRetry}>
                Retry
              </button>
            </div>
          )}
          {file.hunks?.length === 0 && state !== 'loading' && !file.binary && (
            <div className="px-3 py-1 text-faint">No textual changes.</div>
          )}
          {file.hunks?.map((h, hi) => (
            <div key={`${h.header}:${String(hi)}`}>
              <div className="bg-panel px-3 text-faint">{h.header}</div>
              {h.lines.map((line, li) => {
                const key = `${String(hi)}:${String(li)}`;
                return (
                  <div key={key}>
                    <div className={`group flex whitespace-pre ${KIND_CLASS[line.kind]}`}>
                      <span className="w-10 shrink-0 select-none pr-1 text-right text-faint">
                        {line.oldNo}
                      </span>
                      <span className="w-10 shrink-0 select-none pr-1 text-right text-faint">
                        {line.newNo}
                      </span>
                      {gutter?.(file, line)}
                      <button
                        type="button"
                        title="Send note to agent"
                        aria-label={`Send note on line ${String(lineNumber(line) ?? '')}`}
                        className="w-4 shrink-0 select-none text-faint opacity-0 hover:text-accent focus:opacity-100 group-hover:opacity-100"
                        onClick={() => {
                          setNote(note?.key === key ? null : { file, line, key });
                        }}
                      >
                        +
                      </button>
                      <span className="select-none">{KIND_MARK[line.kind]}</span>
                      <span className="min-w-0 flex-1 select-text">{line.text}</span>
                    </div>
                    {note?.key === key && (
                      <NoteBox
                        target={note}
                        worktreePath={worktreePath}
                        onClose={() => {
                          setNote(null);
                        }}
                      />
                    )}
                  </div>
                );
              })}
            </div>
          ))}
          {file.truncated === true && state !== 'loading' && (
            <div className="px-3 py-1 text-warn">Diff truncated for size.</div>
          )}
        </div>
      )}
    </section>
  );
}

function flatten(nodes: readonly TreeNode[], out: DiffFile[] = []): DiffFile[] {
  for (const n of nodes) {
    if (n.type === 'dir') flatten(n.children, out);
    else out.push(n.file);
  }
  return out;
}

function TreeList({
  nodes,
  depth,
  onJump,
}: {
  nodes: readonly TreeNode[];
  depth: number;
  onJump: (path: string) => void;
}): React.JSX.Element {
  return (
    <ul>
      {nodes.map((n) => (
        <li key={`${n.type}:${n.path}`}>
          {n.type === 'dir' ? (
            <>
              <div
                className="flex gap-2 py-0.5 pr-2 text-faint"
                style={{ paddingLeft: 8 + depth * 10 }}
              >
                <span className="min-w-0 flex-1 truncate">{n.name}/</span>
                <Counts a={n.additions} d={n.deletions} />
              </div>
              <TreeList nodes={n.children} depth={depth + 1} onJump={onJump} />
            </>
          ) : (
            <button
              type="button"
              className="flex w-full gap-2 py-0.5 pr-2 text-left hover:bg-panel"
              style={{ paddingLeft: 8 + depth * 10 }}
              onClick={() => {
                onJump(n.path);
              }}
            >
              <span className="w-3 text-muted">{STATUS_LABEL[n.file.status]}</span>
              <span className="min-w-0 flex-1 truncate">{n.name}</span>
              <Counts a={n.file.additions} d={n.file.deletions} />
            </button>
          )}
        </li>
      ))}
    </ul>
  );
}

/** Read-only diff of a worktree against a base ref. Hunks load per file, on expand. */
export function WorktreeDiffView({ worktreePath, base, gutter }: Props): React.JSX.Element {
  const [baseInput, setBaseInput] = useState(base ?? '');
  const [baseRef, setBaseRef] = useState(base);
  const [diff, setDiff] = useState<WorktreeDiff | null>(null);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);
  const [open, setOpen] = useState<ReadonlySet<string>>(new Set());
  const [states, setStates] = useState<Readonly<Record<string, HunkState>>>({});
  const generation = useRef(0);
  const root = useRef<HTMLDivElement>(null);

  const fetchSummary = useCallback(() => {
    const gen = ++generation.current;
    call('workspace.diff', {
      worktree: worktreePath,
      ...(baseRef !== undefined && { base: baseRef }),
      summaryOnly: true,
    })
      .then((d) => {
        if (gen !== generation.current) return;
        setDiff(d);
        setStates({});
        setOpen(new Set());
        setLoading(false);
      })
      .catch((err: unknown) => {
        if (gen !== generation.current) return;
        setError(errMessage(err));
        setLoading(false);
      });
  }, [worktreePath, baseRef]);

  /** Starts a fetch from an event handler (state may be set synchronously there). */
  const refresh = (): void => {
    setLoading(true);
    setError(null);
    fetchSummary();
  };

  useEffect(() => {
    const gen = generation;
    fetchSummary();
    return () => {
      gen.current++;
    };
  }, [fetchSummary]);

  const fetchHunks = useCallback(
    (file: DiffFile) => {
      const gen = generation.current;
      setStates((s) => ({ ...s, [file.path]: 'loading' }));
      call('workspace.diff', {
        worktree: worktreePath,
        ...(baseRef !== undefined && { base: baseRef }),
        paths: [file.path],
      })
        .then((d) => {
          if (gen !== generation.current) return;
          setDiff((cur) => (cur === null ? cur : mergeDiff(cur, d)));
          setStates((s) => ({ ...s, [file.path]: 'loaded' }));
        })
        .catch(() => {
          if (gen !== generation.current) return;
          setStates((s) => ({ ...s, [file.path]: 'error' }));
        });
    },
    [worktreePath, baseRef],
  );

  const toggle = (file: DiffFile): void => {
    const opening = !open.has(file.path);
    setOpen((cur) => {
      const next = new Set(cur);
      if (opening) next.add(file.path);
      else next.delete(file.path);
      return next;
    });
    if (opening && needsHunks(file, states[file.path])) fetchHunks(file);
  };

  const jump = (path: string): void => {
    const file = diff?.files.find((f) => f.path === path);
    if (file === undefined) return;
    if (!open.has(path)) toggle(file);
    root.current
      ?.querySelector(`[data-file="${CSS.escape(path)}"]`)
      ?.scrollIntoView({ block: 'start' });
  };

  // Stable across hunk loads: only a changed file list or change counts invalidates blame.
  const blameKey = useMemo(
    () =>
      (diff?.files ?? [])
        .map((f) => `${f.path}:${String(f.additions)}:${String(f.deletions)}`)
        .join('|'),
    [diff],
  );
  const blame = useBlameGutter(worktreePath, open, blameKey);
  const lineGutter = gutter ?? blame.gutter;

  const tree = useMemo(() => buildTree(diff?.files ?? []), [diff]);
  const files = useMemo(() => flatten(tree), [tree]);
  const sum = totals(diff?.files ?? []);

  return (
    <div className="flex h-full w-full flex-col bg-term text-xs text-fg" ref={root}>
      <form
        className="flex items-center gap-2 border-b border-line px-3 py-1.5"
        onSubmit={(e) => {
          e.preventDefault();
          const next = baseInput.trim() === '' ? undefined : baseInput.trim();
          if (next === baseRef) refresh();
          else {
            setLoading(true);
            setError(null);
            setBaseRef(next);
          }
        }}
      >
        <span className="text-muted">Base</span>
        <input
          className="field w-48 py-0.5"
          aria-label="Base ref"
          placeholder={diff?.base ?? 'default'}
          value={baseInput}
          onChange={(e) => {
            setBaseInput(e.target.value);
          }}
        />
        <button type="submit" className="btn" disabled={loading}>
          Refresh
        </button>
        <button
          type="button"
          className="btn"
          aria-pressed={blame.enabled}
          data-testid="blame-toggle"
          title="Show which agent step wrote each line"
          onClick={blame.toggle}
        >
          Blame
        </button>
        <span className="ml-2 min-w-0 flex-1 truncate text-faint">
          {diff !== null &&
            `${diff.base} @ ${diff.mergeBase.slice(0, 8)} - ${String(diff.files.length)} files`}
        </span>
        {diff !== null && <Counts a={sum.additions} d={sum.deletions} />}
      </form>
      {error !== null && (
        <div role="alert" className="px-3 py-2 text-danger">
          {error}
        </div>
      )}
      {diff?.truncated === true && (
        <div className="px-3 py-1 text-warn">Some changes were left out because of size.</div>
      )}
      {loading && diff === null && <div className="px-3 py-2 text-muted">Loading...</div>}
      {diff !== null && diff.files.length === 0 && !loading && (
        <div className="px-3 py-2 text-muted">No changes against {diff.base}.</div>
      )}
      {diff !== null && diff.files.length > 0 && (
        <div className="flex min-h-0 flex-1">
          <nav
            aria-label="Changed files"
            className="w-64 shrink-0 overflow-auto border-r border-line py-1"
          >
            <TreeList nodes={tree} depth={0} onJump={jump} />
          </nav>
          <div className="min-w-0 flex-1 overflow-auto">
            {files.map((file) => (
              <FileSection
                key={file.path}
                file={file}
                open={open.has(file.path)}
                state={states[file.path] ?? 'none'}
                gutter={lineGutter}
                worktreePath={worktreePath}
                onToggle={() => {
                  toggle(file);
                }}
                onRetry={() => {
                  fetchHunks(file);
                }}
              />
            ))}
          </div>
        </div>
      )}
    </div>
  );
}
