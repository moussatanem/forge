import type { InboxDecision, InboxItem } from '@forge/protocol';
import { respondInbox, showAgent } from '../agents/controller';
import { DiffView } from '../agents/DiffView';
import { blockedFor, lastLines, relPath, TOOL_KIND_LABEL } from '../agents/format';
import { TruncatedNote } from '../agents/TruncatedNote';
import { ToolKindIcon } from '../agents/icons';
import { useNow } from '../agents/useNow';
import { keysFor } from '../keys';
import { selectedInboxItem, useAgents, type ResolvedNote } from '../store/agents';

const DECISIONS: readonly {
  decision: InboxDecision;
  label: string;
  command: 'inbox.allowOnce' | 'inbox.allowAlways' | 'inbox.reject';
  className: string;
}[] = [
  {
    decision: 'allowOnce',
    label: 'Allow once',
    command: 'inbox.allowOnce',
    className: 'btn-primary',
  },
  { decision: 'allowAlways', label: 'Always', command: 'inbox.allowAlways', className: '' },
  { decision: 'reject', label: 'Reject', command: 'inbox.reject', className: 'btn-danger' },
];

/**
 * Lines of an attention excerpt shown in the inbox. The daemon already bounds excerpts; this only
 * guards the layout. It is generous so that a "Prompt not sent" item keeps its explanation and
 * the quoted prompt, which come before the terminal lines.
 */
const EXCERPT_LINES = 60;

function ItemCard({
  item,
  selected,
  now,
}: {
  item: InboxItem;
  selected: boolean;
  now: number;
}): React.JSX.Element {
  const agent = useAgents((s) => s.agents[item.agentId]);
  const responding = useAgents((s) => s.responding[item.id] === true);
  const error = useAgents((s) => s.respondError[item.id]);
  const cwd = agent?.cwd;
  const permission = item.kind === 'permission';
  // The diff header already names its file.
  const paths = (item.paths ?? []).filter((p) => p !== item.diff?.path);
  return (
    <article
      className={`rounded-md border bg-panel/70 ${selected ? 'border-white/15' : 'border-line'}`}
      data-testid="inbox-item"
      data-item-id={item.id}
      aria-current={selected ? 'true' : undefined}
      onMouseDown={() => {
        useAgents.getState().selectInbox(item.id);
      }}
    >
      <div className="flex items-start gap-3 px-4 pt-3.5">
        <span className="mt-0.5 text-muted">
          {item.toolKind !== undefined ? (
            <ToolKindIcon kind={item.toolKind} className="h-4 w-4" />
          ) : (
            <span className="block h-4 w-4 rounded-full border border-st-input/60" />
          )}
        </span>
        <div className="min-w-0 flex-1">
          <div className="flex items-center gap-2 text-[11px] text-muted">
            <span className="truncate text-fg/85">{agent?.name ?? 'Unknown agent'}</span>
            <span className="text-faint">
              {permission
                ? item.toolKind !== undefined
                  ? TOOL_KIND_LABEL[item.toolKind]
                  : 'Permission'
                : 'Needs attention'}
            </span>
            <span className="ml-auto shrink-0 text-st-approval tabular-nums" title="Blocked for">
              blocked {blockedFor(now - item.blockedSince)}
            </span>
          </div>
          <h3 className="mt-1 text-[13px] leading-snug text-fg">{item.title}</h3>
        </div>
      </div>

      <div className="space-y-2 px-4 pt-2.5 pl-11">
        {item.command !== undefined && (
          <pre className="scroll-quiet overflow-x-auto rounded border border-line bg-chrome px-2.5 py-1.5 font-mono text-[12px] text-fg">
            <span className="select-none text-faint">$ </span>
            {item.command}
          </pre>
        )}
        {paths.length > 0 && (
          <ul className="space-y-0.5 font-mono text-[11px] text-muted">
            {paths.map((p) => (
              <li key={p} className="truncate" title={p}>
                {relPath(p, cwd)}
              </li>
            ))}
          </ul>
        )}
        {item.excerpt !== undefined && item.excerpt.trim() !== '' && (
          <pre
            className="scroll-quiet max-h-48 overflow-auto rounded border border-line bg-term px-2.5 py-1.5 font-mono text-[12px] leading-snug whitespace-pre text-fg/85"
            data-testid="inbox-excerpt"
            aria-label="Last lines of the agent's terminal"
          >
            {lastLines(item.excerpt, EXCERPT_LINES)}
          </pre>
        )}
        {!permission && (
          <p className="text-[11px] text-faint">
            Answer it in the agent&apos;s terminal. Forge never answers for you.
          </p>
        )}
        {item.diff !== undefined && (
          <DiffView
            path={item.diff.path}
            label={relPath(item.diff.path, cwd)}
            oldText={item.diff.oldText}
            newText={item.diff.newText}
            maxLines={120}
          />
        )}
        {item.truncated === true && (
          <TruncatedNote
            what={
              permission && item.diff === undefined && item.toolKind === 'edit'
                ? 'this request (its diff did not fit)'
                : 'this request'
            }
          />
        )}
      </div>

      <div className="mt-3 flex flex-wrap items-center gap-1.5 border-t border-line px-4 py-2.5 pl-11">
        {permission &&
          DECISIONS.map((d) => (
            <button
              key={d.decision}
              type="button"
              className={`btn ${d.className}`}
              disabled={responding}
              title={selected ? `${d.label} (${keysFor(d.command)})` : d.label}
              data-decision={d.decision}
              onClick={() => {
                void respondInbox(item.id, d.decision);
              }}
            >
              {d.label}
            </button>
          ))}
        <button
          type="button"
          className="btn ml-auto"
          title={selected ? `Go to agent (${keysFor('inbox.goToAgent')})` : 'Go to agent'}
          data-testid="inbox-go-to-agent"
          onClick={() => {
            showAgent(item.agentId, 'tab', 'terminal');
          }}
        >
          Go to agent
        </button>
        {error !== undefined && (
          <span className="w-full pt-1 text-[11px] text-danger" role="alert">
            {error}
          </span>
        )}
      </div>
    </article>
  );
}

function resolvedText(n: ResolvedNote): string {
  if (n.by === 'rule') return 'Allowed by an always-allow rule';
  return 'Cancelled with the turn';
}

function ResolvedRow({ note }: { note: ResolvedNote }): React.JSX.Element {
  const agent = useAgents((s) => s.agents[note.item.agentId]);
  return (
    <div
      className="flex items-center gap-3 rounded-md border border-dashed border-line px-4 py-2 text-xs text-muted"
      data-testid="inbox-resolved"
    >
      <span className="truncate">
        <span className="text-fg/80">{agent?.name ?? 'Agent'}</span> · {note.item.title}
      </span>
      <span className="ml-auto shrink-0 text-faint">{resolvedText(note)}</span>
    </div>
  );
}

/** Pending approvals and attention requests, oldest first. */
export function InboxView(): React.JSX.Element {
  const inbox = useAgents((s) => s.inbox);
  const loaded = useAgents((s) => s.inboxLoaded);
  const resolved = useAgents((s) => s.resolved);
  const selected = useAgents((s) => selectedInboxItem(s)?.id ?? null);
  const now = useNow(1000);
  return (
    <div className="flex h-full flex-col" data-testid="inbox">
      <header className="flex h-12 shrink-0 items-center gap-3 border-b border-line px-5">
        <h1 className="text-sm font-medium text-fg">Inbox</h1>
        <span className="text-xs text-muted tabular-nums">{inbox.length} pending</span>
        {inbox.some((i) => i.kind === 'permission') && (
          <span className="ml-auto text-[11px] text-faint">
            Oldest first · <kbd className="kbd">{keysFor('inbox.allowOnce')}</kbd> allow ·{' '}
            <kbd className="kbd">{keysFor('inbox.reject')}</kbd> reject
          </span>
        )}
      </header>
      <div className="scroll-quiet min-h-0 flex-1 overflow-y-auto p-5">
        <div className="mx-auto flex max-w-3xl flex-col gap-3">
          {resolved.map((n) => (
            <ResolvedRow key={n.item.id} note={n} />
          ))}
          {!loaded ? (
            <p className="text-xs text-muted">Loading inbox</p>
          ) : inbox.length === 0 ? (
            <div className="mt-[12vh] text-center">
              <h2 className="text-sm text-fg">Nothing waiting</h2>
              <p className="mt-2 text-xs text-muted">
                Approvals and questions from agents show up here.
              </p>
            </div>
          ) : (
            inbox.map((item) => (
              <ItemCard key={item.id} item={item} selected={item.id === selected} now={now} />
            ))
          )}
        </div>
      </div>
    </div>
  );
}
