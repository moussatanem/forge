import { useEffect, useRef } from 'react';
import { formatKeys, KEYMAP } from '../keymap';
import { PLATFORM } from '../platform';
import { useApp } from '../store/app';
import { findPaneTerminal, getPaneTerminal } from './registry';
import { detachText, errorText, exitText } from './status-text';

interface Props {
  readonly paneId: string;
  readonly sessionId: string | undefined;
  readonly focused: boolean;
  /** Draw the focus marker (only meaningful when the tab has several panes). */
  readonly showFocus: boolean;
}

function commandKeys(id: string): string {
  return formatKeys(KEYMAP.find((c) => c.id === id)?.keys[PLATFORM] ?? '', PLATFORM).join(
    PLATFORM === 'mac' ? '' : '+',
  );
}

const closePaneKeys = commandKeys('pane.close');
const reattachKeys = commandKeys('pane.reattach');

/** Hosts one pane's persistent terminal and shows its exit / error state. */
export function TerminalView({ paneId, sessionId, focused, showFocus }: Props): React.JSX.Element {
  const hostRef = useRef<HTMLDivElement>(null);
  const status = useApp((s) => s.paneStatus[paneId]);
  const notice = useApp((s) => s.paneNotice[paneId]);

  useEffect(() => {
    const host = hostRef.current;
    if (host === null) return;
    // sessionId is only the initial binding; the pane terminal tracks its session afterwards.
    const pane = getPaneTerminal(paneId, sessionId);
    pane.mount(host);
    return () => {
      pane.unmount();
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [paneId]);

  return (
    <div className="relative h-full w-full overflow-hidden bg-term" data-pane-id={paneId}>
      {showFocus && (
        <div
          className={`pointer-events-none absolute inset-x-0 top-0 z-10 h-px ${
            focused ? 'bg-accent' : 'bg-transparent'
          }`}
        />
      )}
      <div
        ref={hostRef}
        className={`absolute inset-0 py-1.5 pl-2.5 pr-1 ${showFocus && !focused ? 'opacity-80' : ''}`}
      />
      {status?.kind === 'exited' && (
        <div className="absolute inset-x-0 bottom-0 z-10 flex items-center gap-3 border-t border-line bg-chrome/95 px-3 py-1.5 text-xs text-muted">
          <span className="text-fg">{exitText(status)}</span>
          <span>
            Press <kbd className="kbd">Enter</kbd> to restart or{' '}
            <kbd className="kbd">{closePaneKeys}</kbd> to close
          </span>
        </div>
      )}
      {notice !== undefined && (
        <div
          className="pointer-events-none absolute right-2 top-2 z-10 rounded border border-line bg-chrome/95 px-2 py-1 text-xs text-muted"
          role="status"
          data-testid="pane-notice"
        >
          {notice}
        </div>
      )}
      {status?.kind === 'detached' && (
        <div
          className="absolute inset-x-0 bottom-0 z-10 flex items-center gap-3 border-t border-line bg-chrome/95 px-3 py-1.5 text-xs text-muted"
          data-testid="pane-detached"
        >
          <span className="text-fg">{detachText(status)}</span>
          <button
            type="button"
            className="rounded border border-line px-2 py-0.5 text-fg hover:bg-line"
            onClick={() => {
              findPaneTerminal(paneId)?.reattach();
            }}
          >
            Reattach now
          </button>
          <span>
            or press <kbd className="kbd">Enter</kbd> / <kbd className="kbd">{reattachKeys}</kbd>
          </span>
        </div>
      )}
      {status?.kind === 'error' && (
        <div
          className="absolute inset-x-0 bottom-0 z-10 flex items-center gap-3 border-t border-line bg-chrome/95 px-3 py-1.5 text-xs text-muted"
          data-testid="pane-error"
        >
          <span className="text-danger">{errorText(status)}</span>
          <button
            type="button"
            className="rounded border border-line px-2 py-0.5 text-fg hover:bg-line"
            onClick={() => {
              findPaneTerminal(paneId)?.retry();
            }}
          >
            Retry
          </button>
          <span>
            or press <kbd className="kbd">Enter</kbd> / <kbd className="kbd">{reattachKeys}</kbd>
          </span>
        </div>
      )}
    </div>
  );
}
