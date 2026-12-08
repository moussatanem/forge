import type { ConnectionStatus } from '../../../shared/bridge';
import { runCommand } from '../commands';
import { formatVersions } from '../format';
import { keysFor } from '../keys';
import { useAgents } from '../store/agents';
import { isUserSession, useApp } from '../store/app';
import { useLayout } from '../store/layout';
import { usePrefs } from '../store/prefs';
import { summarizeActivity } from './activity';

const LABEL: Readonly<Record<ConnectionStatus, string>> = {
  connecting: 'Connecting',
  ready: 'Connected',
  lost: 'Reconnecting',
  incompatible: 'Incompatible daemon',
  failed: 'Daemon unavailable',
};

const DOT: Readonly<Record<ConnectionStatus, string>> = {
  connecting: 'bg-warn',
  ready: 'bg-ok',
  lost: 'bg-warn',
  incompatible: 'bg-danger',
  failed: 'bg-danger',
};

export function StatusBar(): React.JSX.Element {
  const conn = useApp((s) => s.connection);
  const sessionCount = useApp((s) => Object.values(s.sessions).filter(isUserSession).length);
  const agentCount = useAgents((s) => Object.keys(s.agents).length);
  const notice = useApp((s) => s.notice);
  const agents = useAgents((s) => s.agents);
  const workspace = useLayout((s) => s.workspaces.active);
  const pending = useAgents((s) => s.inbox.length);
  const inboxOpen = useApp((s) => s.inboxOpen);
  const terminalFirst = usePrefs((s) => s.terminalFirst);
  const activity = summarizeActivity(agents, workspace);
  const tabCount = useLayout((s) => s.layout.tabs.length);
  return (
    <footer className="flex h-6 shrink-0 items-center gap-4 border-t border-line bg-chrome px-3 text-[11px] text-muted select-none">
      <span className="flex items-center gap-1.5" data-testid="connection-status">
        <span className={`h-1.5 w-1.5 rounded-full ${DOT[conn.status]}`} />
        {LABEL[conn.status]}
      </span>
      {conn.daemonVersion !== undefined && (
        <span className="font-mono" title={formatVersions(window.forge.versions)}>
          forged {conn.daemonVersion}
        </span>
      )}
      {notice !== null && (
        <span className="truncate text-danger" role="alert" data-testid="app-notice" title={notice}>
          {notice}
        </span>
      )}
      {activity.total > 0 && (
        <span className="tabular-nums" data-testid="agent-activity">
          {activity.working} working · {activity.waiting} waiting
        </span>
      )}
      <span className="ml-auto flex items-center gap-4">
        <button
          type="button"
          className={`hover:text-fg ${terminalFirst ? 'text-accent' : ''}`}
          title={`Toggle terminal-first keys (${keysFor('keys.terminalFirst')})`}
          data-testid="terminal-first"
          aria-pressed={terminalFirst}
          onClick={() => {
            runCommand('keys.terminalFirst');
          }}
        >
          keys: {terminalFirst ? 'terminal first' : 'app shortcuts'}
        </button>
        <button
          type="button"
          className={`tabular-nums hover:text-fg ${pending > 0 ? 'text-st-approval' : ''}`}
          title={`Inbox (${keysFor('inbox.toggle')})`}
          data-testid="inbox-button"
          aria-pressed={inboxOpen}
          onClick={() => {
            runCommand('inbox.toggle');
          }}
        >
          Inbox {pending}
        </button>
      </span>
      <span className="tabular-nums">
        {tabCount} {tabCount === 1 ? 'tab' : 'tabs'} · {sessionCount}{' '}
        {sessionCount === 1 ? 'session' : 'sessions'}
        {agentCount > 0 && ` · ${String(agentCount)} ${agentCount === 1 ? 'agent' : 'agents'}`}
      </span>
    </footer>
  );
}
