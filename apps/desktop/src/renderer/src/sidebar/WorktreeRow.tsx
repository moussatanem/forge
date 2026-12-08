import { STATUS_DOT, STATUS_LABEL } from '../agents/format';
import { showAgent } from '../agents/controller';
import type { AgentNode, WorktreeNode } from './sidebar-model';

/** Rows share one look so arrow-key walking feels uniform. */
export const ROW =
  'group flex h-6 w-full min-w-0 items-center gap-1.5 rounded px-1.5 text-left text-xs outline-none focus-visible:ring-1 focus-visible:ring-accent/60';

export function AgentRow({
  agent,
  indent,
}: {
  agent: AgentNode;
  indent: string;
}): React.JSX.Element {
  return (
    <button
      type="button"
      data-sidebar-row
      data-testid="sidebar-agent"
      data-agent-id={agent.id}
      className={`${ROW} ${indent} text-muted hover:bg-white/[0.04] hover:text-fg`}
      title={`${agent.name}: ${STATUS_LABEL[agent.status]}${agent.activity === undefined ? '' : ` (${agent.activity})`}`}
      onClick={() => {
        showAgent(agent.id);
      }}
    >
      <span className={`h-1.5 w-1.5 shrink-0 rounded-full ${STATUS_DOT[agent.status]}`} />
      <span className="truncate">{agent.name}</span>
    </button>
  );
}

function StateBadge({ w }: { w: WorktreeNode }): React.JSX.Element | null {
  if (w.state === 'creating') return <span className="text-[10px] text-warn">creating</span>;
  if (w.state === 'removing') return <span className="text-[10px] text-warn">removing</span>;
  if (w.state === 'failed') return <span className="text-[10px] text-danger">failed</span>;
  return null;
}

export function WorktreeRow({
  w,
  onOpen,
  onMenu,
  onDismiss,
}: {
  w: WorktreeNode;
  onOpen: () => void;
  onMenu: (e: React.MouseEvent) => void;
  onDismiss: () => void;
}): React.JSX.Element {
  const usable = w.state === 'ready';
  return (
    <div data-testid="sidebar-worktree" data-path={w.path} data-state={w.state}>
      <button
        type="button"
        data-sidebar-row
        data-active={w.active}
        data-unread={w.unread}
        aria-current={w.active ? 'true' : undefined}
        className={`${ROW} pl-5 ${
          w.active ? 'bg-white/[0.07] text-fg' : 'text-muted hover:bg-white/[0.04] hover:text-fg'
        } ${w.unread ? 'font-semibold text-fg' : ''} ${usable ? '' : 'opacity-70'}`}
        title={w.path}
        onClick={onOpen}
        onContextMenu={onMenu}
      >
        <span className="truncate font-mono">{w.label}</span>
        {w.isMain && <span className="shrink-0 text-[10px] text-faint">main</span>}
        <StateBadge w={w} />
        <span className="ml-auto flex shrink-0 items-center gap-1.5">
          {w.changed !== null && w.changed > 0 && (
            <span
              className="flex items-center gap-1 text-[10px] text-warn tabular-nums"
              title={`${String(w.changed)} changed files`}
              data-testid="worktree-changed"
            >
              <span className="h-1.5 w-1.5 rounded-full bg-warn" />
              {w.changed}
            </span>
          )}
          {w.agents.length > 0 && (
            <span
              className="rounded border border-line px-1 text-[10px] text-muted tabular-nums"
              title={`${String(w.agents.length)} agents`}
              data-testid="worktree-agents"
            >
              {w.agents.length}
            </span>
          )}
          {w.unread && <span className="h-1.5 w-1.5 rounded-full bg-accent" data-testid="unread" />}
        </span>
      </button>
      {w.state === 'failed' && (
        <div
          className="mx-1.5 mb-1 ml-5 rounded border border-danger/30 px-2 py-1 text-[11px] text-danger"
          role="alert"
          data-testid="worktree-error"
        >
          <p className="break-words">{w.error ?? 'Creating the worktree failed'}</p>
          <button type="button" className="mt-1 underline hover:text-fg" onClick={onDismiss}>
            Dismiss
          </button>
        </div>
      )}
      {w.agents.map((a) => (
        <AgentRow key={a.id} agent={a} indent="pl-9" />
      ))}
    </div>
  );
}
