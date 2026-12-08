import type { ConnectionStatus } from '../../../shared/bridge';
import { formatVersions } from '../format';
import { useAgents } from '../store/agents';
import { isUserSession, useApp } from '../store/app';
import { useLayout } from '../store/layout';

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
      <span className="ml-auto tabular-nums">
        {tabCount} {tabCount === 1 ? 'tab' : 'tabs'} · {sessionCount}{' '}
        {sessionCount === 1 ? 'session' : 'sessions'}
        {agentCount > 0 && ` · ${String(agentCount)} ${agentCount === 1 ? 'agent' : 'agents'}`}
      </span>
    </footer>
  );
}
