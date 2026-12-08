import { useEffect, useRef } from 'react';
import { useApp } from '../store/app';
import { agentTerminalKey, findAgentTerminal, getAgentTerminal } from '../terminal/registry';
import { detachText, exitText } from '../terminal/status-text';

/**
 * An agent's live terminal (D-040): the agent's own daemon session, attached like any pane.
 * Typing goes to the agent's process. It never starts, restarts or closes a session; when the
 * process ends the terminal stays readable.
 */
export function AgentTerminal({
  paneId,
  sessionId,
  dimmed,
}: {
  paneId: string;
  sessionId: string;
  dimmed: boolean;
}): React.JSX.Element {
  const hostRef = useRef<HTMLDivElement>(null);
  const key = agentTerminalKey(paneId);
  const status = useApp((s) => s.paneStatus[key]);
  const notice = useApp((s) => s.paneNotice[key]);

  useEffect(() => {
    const host = hostRef.current;
    if (host === null) return;
    const term = getAgentTerminal(paneId, sessionId);
    term.mount(host);
    return () => {
      term.unmount();
    };
  }, [paneId, sessionId]);

  return (
    <div
      className="relative min-h-0 min-w-0 flex-1 overflow-hidden bg-term"
      data-testid="agent-terminal"
      data-session-id={sessionId}
    >
      <div
        ref={hostRef}
        className={`absolute inset-0 py-1.5 pr-1 pl-2.5 ${dimmed ? 'opacity-80' : ''}`}
      />
      {status?.kind === 'exited' && (
        <div className="absolute inset-x-0 bottom-0 z-10 border-t border-line bg-chrome/95 px-3 py-1.5 text-xs text-muted">
          <span className="text-fg">{exitText(status)}</span>
          <span className="ml-3">The agent&apos;s terminal has ended; its output stays here.</span>
        </div>
      )}
      {notice !== undefined && (
        <div
          className="pointer-events-none absolute top-2 right-2 z-10 rounded border border-line bg-chrome/95 px-2 py-1 text-xs text-muted"
          role="status"
        >
          {notice}
        </div>
      )}
      {(status?.kind === 'detached' || status?.kind === 'error') && (
        <div className="absolute inset-x-0 bottom-0 z-10 flex items-center gap-3 border-t border-line bg-chrome/95 px-3 py-1.5 text-xs text-muted">
          <span className={status.kind === 'error' ? 'text-danger' : 'text-fg'}>
            {status.kind === 'detached'
              ? detachText(status)
              : `Cannot attach to the agent's terminal: ${status.message}`}
          </span>
          <button
            type="button"
            className="btn"
            onClick={() => {
              findAgentTerminal(paneId)?.retry();
            }}
          >
            Retry
          </button>
        </div>
      )}
    </div>
  );
}
