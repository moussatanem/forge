import { AgentsIcon, InboxIcon, TerminalIcon } from '../agents/icons';
import { runCommand } from '../commands';
import type { CommandId } from '../keymap';
import { keysFor } from '../keys';
import { useAgents } from '../store/agents';
import { useApp, type View } from '../store/app';

interface Item {
  readonly view: View;
  readonly command: CommandId;
  readonly label: string;
  readonly Icon: (p: { className?: string }) => React.JSX.Element;
}

const ITEMS: readonly Item[] = [
  { view: 'terminals', command: 'view.terminals', label: 'Terminals', Icon: TerminalIcon },
  { view: 'agents', command: 'view.agents', label: 'Agents', Icon: AgentsIcon },
  { view: 'inbox', command: 'view.inbox', label: 'Inbox', Icon: InboxIcon },
];

/** Narrow left bar switching between Terminals, Agents and Inbox (D-043). */
export function ActivityBar(): React.JSX.Element {
  const view = useApp((s) => s.view);
  const pending = useAgents((s) => s.inbox.length);
  return (
    <nav
      aria-label="Views"
      className="flex w-11 shrink-0 flex-col items-center gap-1 border-r border-line bg-chrome py-2"
    >
      {ITEMS.map(({ view: v, command, label, Icon }) => {
        const active = v === view;
        const badge = v === 'inbox' && pending > 0;
        return (
          <button
            key={v}
            type="button"
            title={`${label} (${keysFor(command)})`}
            aria-label={badge ? `${label}, ${String(pending)} pending` : label}
            aria-current={active ? 'page' : undefined}
            data-testid={`activity-${v}`}
            onClick={() => {
              runCommand(command);
            }}
            className={`relative flex h-9 w-9 items-center justify-center rounded ${
              active ? 'bg-white/[0.06] text-fg' : 'text-faint hover:bg-white/[0.03] hover:text-fg'
            }`}
          >
            {active && (
              <span className="absolute top-2 bottom-2 -left-1 w-0.5 rounded-full bg-accent" />
            )}
            <Icon className="h-[18px] w-[18px]" />
            {badge && (
              <span
                className="absolute top-1 right-0.5 flex h-4 min-w-4 items-center justify-center rounded-full bg-st-approval px-1 text-[10px] leading-none font-semibold text-chrome tabular-nums"
                data-testid="inbox-badge"
              >
                {pending > 99 ? '99+' : pending}
              </span>
            )}
          </button>
        );
      })}
    </nav>
  );
}
