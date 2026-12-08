import type { AgentInfo } from '@forge/protocol';
import { useState } from 'react';
import { keysFor } from '../keys';
import { useAgents } from '../store/agents';
import { cancelAgent, stopAgent } from './controller';
import { errorText } from './errors';
import { isBusy, isEnded } from './format';

/** Interrupt / Stop / Remove for one agent. Remove opens a confirmation dialog. */
export function AgentActions({
  info,
  onError,
}: {
  info: AgentInfo;
  onError: (message: string | null) => void;
}): React.JSX.Element {
  const [busy, setBusy] = useState(false);

  const run = (fn: () => Promise<void>): void => {
    setBusy(true);
    onError(null);
    fn()
      .catch((err: unknown) => {
        onError(errorText(err));
      })
      .finally(() => {
        setBusy(false);
      });
  };

  return (
    <div className="flex shrink-0 items-center gap-1.5">
      {info.capabilities.cancel && (
        <button
          type="button"
          className="btn"
          disabled={busy || !isBusy(info.status)}
          title={`Interrupt the current turn (${keysFor('agent.interrupt')} in its pane)`}
          onClick={() => {
            run(() => cancelAgent(info.id));
          }}
        >
          Interrupt
        </button>
      )}
      <button
        type="button"
        className="btn"
        disabled={busy || isEnded(info.status)}
        title="Stop the agent process"
        onClick={() => {
          run(() => stopAgent(info.id));
        }}
      >
        Stop
      </button>
      <button
        type="button"
        className="btn btn-danger"
        disabled={busy}
        title={`${isEnded(info.status) ? 'Forget this agent' : 'Stop and forget this agent'} (${keysFor('agent.remove')} in its pane)`}
        data-testid="agent-remove"
        onClick={() => {
          useAgents.getState().setRemoveTarget(info.id);
        }}
      >
        Remove
      </button>
    </div>
  );
}
