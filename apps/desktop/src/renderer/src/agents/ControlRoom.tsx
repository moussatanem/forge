import type { AgentInfo } from '@forge/protocol';
import { useMemo, useState } from 'react';
import { keysFor } from '../keys';
import { agentOrder, useAgents } from '../store/agents';
import { useApp } from '../store/app';
import { AgentActions } from './AgentActions';
import { promptAgent, showAgent } from './controller';
import { errorText } from './errors';
import { canPromptAgent, isTerminalAgent, shortDuration, shortPath } from './format';
import { PlusIcon } from './icons';
import { StatusChip } from './StatusChip';
import { useNow } from './useNow';

function InlinePrompt({
  info,
  onDone,
}: {
  info: AgentInfo;
  onDone: () => void;
}): React.JSX.Element {
  const [text, setText] = useState('');
  const [error, setError] = useState<string | null>(null);
  const [sending, setSending] = useState(false);
  const send = (): void => {
    // Sent exactly as typed; only an all-blank prompt is refused.
    const value = text;
    if (value.trim() === '' || sending) return;
    setSending(true);
    promptAgent(info.id, value)
      .then(onDone)
      .catch((err: unknown) => {
        setError(errorText(err));
      })
      .finally(() => {
        setSending(false);
      });
  };
  return (
    <div className="mb-3">
      <input
        autoFocus
        className="field"
        placeholder={`Prompt ${info.name}`}
        value={text}
        disabled={sending}
        onChange={(e) => {
          setText(e.target.value);
        }}
        onKeyDown={(e) => {
          if (e.key === 'Enter') {
            e.preventDefault();
            send();
          } else if (e.key === 'Escape') {
            e.preventDefault();
            onDone();
          }
        }}
      />
      {error !== null && <div className="mt-1 text-[11px] text-danger">{error}</div>}
    </div>
  );
}

function AgentCard({ info, now }: { info: AgentInfo; now: number }): React.JSX.Element {
  const lastSeen = useAgents((s) => s.lastSeen[info.id] ?? info.createdAt);
  const pending = useAgents((s) => s.inbox.filter((i) => i.agentId === info.id).length);
  const [prompting, setPrompting] = useState(false);
  const [error, setError] = useState<string | null>(null);
  return (
    <article
      className="flex min-w-0 flex-col rounded-md border border-line bg-panel/70 p-3.5"
      data-testid="agent-card"
      data-agent-id={info.id}
    >
      <div className="flex items-start gap-2">
        <div className="min-w-0 flex-1">
          <h3 className="truncate text-[13px] font-medium text-fg">{info.name}</h3>
          <div className="mt-0.5 flex min-w-0 items-center gap-1.5 text-[11px] text-faint">
            <span className="truncate">{info.harnessId}</span>
            {isTerminalAgent(info) && (
              <span
                className="shrink-0 rounded border border-line px-1 font-mono text-[10px] leading-4 text-muted"
                data-testid="terminal-marker"
                title="Runs in a live terminal; its status is estimated from the output"
              >
                terminal
              </span>
            )}
            {info.worktree !== undefined && (
              <span
                className="min-w-0 truncate rounded border border-accent/25 bg-accent/[0.06] px-1 font-mono text-[10px] leading-4 text-fg/80"
                data-testid="worktree-badge"
                data-worktree-path={info.worktree.path}
                title={`Worktree of ${info.worktree.repo}\n${info.worktree.path}`}
              >
                {info.worktree.branch}
              </span>
            )}
          </div>
        </div>
        <StatusChip status={info.status} />
      </div>

      <p
        className={`mt-3 line-clamp-2 min-h-[2lh] text-xs leading-snug ${
          info.lastError !== undefined
            ? 'text-danger'
            : info.activity !== undefined
              ? 'text-fg/80'
              : 'text-faint'
        }`}
        title={info.lastError}
        data-testid={info.lastError !== undefined ? 'agent-last-error' : undefined}
      >
        {info.lastError ?? info.activity ?? 'No current activity'}
      </p>

      <dl className="mt-3 mb-3.5 space-y-1 text-[11px]">
        <div className="flex gap-2">
          <dt className="w-14 shrink-0 text-faint">
            {info.worktree !== undefined ? 'Worktree' : 'Folder'}
          </dt>
          <dd className="min-w-0 truncate font-mono text-muted" title={info.cwd}>
            {shortPath(info.cwd, 3)}
          </dd>
        </div>
        {info.worktree !== undefined && (
          <div className="flex gap-2">
            <dt className="w-14 shrink-0 text-faint">Repo</dt>
            <dd className="min-w-0 truncate font-mono text-muted" title={info.worktree.repo}>
              {shortPath(info.worktree.repo, 3)}
            </dd>
          </div>
        )}
        <div className="flex gap-2">
          <dt className="w-14 shrink-0 text-faint">Updated</dt>
          <dd className="text-muted tabular-nums">
            {shortDuration(now - lastSeen) === 'now'
              ? 'just now'
              : `${shortDuration(now - lastSeen)} ago`}
            {pending > 0 && (
              <span className="ml-2 text-st-approval">{pending} waiting in the inbox</span>
            )}
          </dd>
        </div>
      </dl>

      {prompting && (
        <InlinePrompt
          info={info}
          onDone={() => {
            setPrompting(false);
          }}
        />
      )}
      {error !== null && <div className="mb-2 truncate text-[11px] text-danger">{error}</div>}

      <div className="mt-auto flex flex-wrap items-center gap-1.5 border-t border-line pt-3">
        <button
          type="button"
          className="btn btn-primary"
          onClick={() => {
            showAgent(info.id);
          }}
        >
          Open
        </button>
        <button
          type="button"
          className="btn"
          disabled={!canPromptAgent(info)}
          aria-expanded={prompting}
          onClick={() => {
            setPrompting((p) => !p);
          }}
        >
          Prompt
        </button>
        <div className="ml-auto">
          <AgentActions info={info} onError={setError} />
        </div>
      </div>
    </article>
  );
}

/** The control room: every agent as a card (D-043). */
export function ControlRoom(): React.JSX.Element {
  const agents = useAgents((s) => s.agents);
  const loaded = useAgents((s) => s.listLoaded);
  const connected = useApp((s) => s.connection.status === 'ready');
  const list = useMemo(() => agentOrder(agents), [agents]);
  const now = useNow(1000);
  const counts = useMemo(() => {
    const working = list.filter((a) => a.status === 'working' || a.status === 'starting').length;
    const waiting = list.filter(
      (a) => a.status === 'waitingApproval' || a.status === 'waitingInput',
    ).length;
    return { working, waiting };
  }, [list]);

  return (
    <div className="flex h-full flex-col" data-testid="control-room">
      <header className="flex h-12 shrink-0 items-center gap-3 border-b border-line px-5">
        <h1 className="text-sm font-medium text-fg">Agents</h1>
        {list.length > 0 && (
          <span className="text-xs text-muted tabular-nums">
            {list.length} total · {counts.working} working · {counts.waiting} waiting
          </span>
        )}
        <button
          type="button"
          className="btn btn-primary ml-auto"
          disabled={!connected}
          title={`New agent (${keysFor('worktree.compose')})`}
          data-testid="new-agent"
          onClick={() => {
            useAgents.getState().setNewAgentOpen(true);
          }}
        >
          <PlusIcon className="h-3.5 w-3.5" />
          New agent
        </button>
      </header>
      <div className="scroll-quiet min-h-0 flex-1 overflow-y-auto p-5">
        {!loaded ? (
          <p className="text-xs text-muted">Loading agents</p>
        ) : list.length === 0 ? (
          <div className="mx-auto mt-[12vh] max-w-sm text-center">
            <h2 className="text-sm text-fg">No agents yet</h2>
            <p className="mt-2 text-xs leading-relaxed text-muted">
              Start one with New agent ({keysFor('worktree.compose')}). The Demo agent runs offline
              in a scratch folder and shows plans, tool calls, diffs and approvals.
            </p>
          </div>
        ) : (
          <div className="grid grid-cols-[repeat(auto-fill,minmax(380px,1fr))] gap-3">
            {list.map((a) => (
              <AgentCard key={a.id} info={a} now={now} />
            ))}
          </div>
        )}
      </div>
    </div>
  );
}
