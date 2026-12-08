import { MAX_PROMPT_BYTES, type AgentInfo } from '@forge/protocol';
import { useState } from 'react';
import { keysFor } from '../keys';
import { cancelAgent, promptAgent } from './controller';
import { errorText } from './errors';
import { canPrompt, canPromptAgent, isBusy, isEnded, isStatusEstimated } from './format';

const encoder = new TextEncoder();

function placeholder(info: AgentInfo): string {
  if (isStatusEstimated(info)) {
    return isEnded(info.status)
      ? 'The agent has ended'
      : 'Type into the agent (sent to its terminal as text plus Enter)';
  }
  if (canPrompt(info.status))
    return 'Message the agent (Enter to send, Shift+Enter for a new line)';
  if (isEnded(info.status)) return 'The agent has ended';
  if (info.status === 'waitingApproval') return 'Waiting for your approval in the Inbox';
  return 'The agent is working';
}

/** Prompt input at the bottom of an agent pane; disabled while the agent is busy. */
export function PromptBox({
  info,
  inputRef,
}: {
  info: AgentInfo;
  inputRef: React.Ref<HTMLTextAreaElement>;
}): React.JSX.Element {
  const [text, setText] = useState('');
  const [sending, setSending] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const enabled = canPromptAgent(info) && !sending;

  const send = (): void => {
    // Sent exactly as typed; only an all-blank prompt is refused.
    const value = text;
    if (!enabled || value.trim() === '') return;
    if (encoder.encode(value).length > MAX_PROMPT_BYTES) {
      setError(`Prompt too long (max ${String(MAX_PROMPT_BYTES / 1024)} KiB)`);
      return;
    }
    setSending(true);
    setError(null);
    promptAgent(info.id, value)
      .then(() => {
        setText('');
      })
      .catch((err: unknown) => {
        setError(errorText(err));
      })
      .finally(() => {
        setSending(false);
      });
  };

  return (
    <div className="shrink-0 border-t border-line bg-chrome px-3 py-2.5">
      {error !== null && (
        <div className="mb-1.5 text-[11px] text-danger" role="alert">
          {error}
        </div>
      )}
      <div className="flex items-end gap-2">
        <textarea
          ref={inputRef}
          rows={Math.min(8, Math.max(1, text.split('\n').length))}
          value={text}
          disabled={!enabled}
          placeholder={placeholder(info)}
          aria-label="Prompt"
          data-testid="prompt-input"
          onChange={(e) => {
            setText(e.target.value);
          }}
          onKeyDown={(e) => {
            if (e.key === 'Enter' && !e.shiftKey && !e.nativeEvent.isComposing) {
              e.preventDefault();
              send();
            }
          }}
          className="field scroll-quiet min-h-[34px] flex-1 resize-none leading-snug disabled:opacity-50"
        />
        {info.capabilities.cancel && isBusy(info.status) && !isStatusEstimated(info) ? (
          <button
            type="button"
            className="btn h-[34px]"
            title={`Interrupt (${keysFor('agent.interrupt')})`}
            onClick={() => {
              cancelAgent(info.id).catch((err: unknown) => {
                setError(errorText(err));
              });
            }}
          >
            Interrupt
          </button>
        ) : (
          <button
            type="button"
            className="btn btn-primary h-[34px]"
            disabled={!enabled || text.trim() === ''}
            onClick={send}
          >
            Send
          </button>
        )}
      </div>
    </div>
  );
}
