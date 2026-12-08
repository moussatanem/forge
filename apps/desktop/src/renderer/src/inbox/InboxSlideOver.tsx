import { useEffect, useRef } from 'react';
import { InboxView } from './InboxView';
import { useApp } from '../store/app';

/**
 * Inbox as a panel sliding in from the right (toggled by `inbox.toggle`). It does not dim or
 * cover the terminal area beyond its own width. Esc closes it only while focus is inside it, so
 * Esc in a terminal still reaches the PTY.
 */
export function InboxSlideOver(): React.JSX.Element | null {
  const open = useApp((s) => s.inboxOpen);
  const ref = useRef<HTMLElement>(null);
  useEffect(() => {
    if (open) ref.current?.focus();
  }, [open]);
  if (!open) return null;
  return (
    <aside
      ref={ref}
      tabIndex={-1}
      aria-label="Inbox"
      data-testid="inbox-panel"
      className="absolute inset-y-0 right-0 z-10 flex w-[460px] max-w-full flex-col border-l border-line bg-term shadow-2xl outline-none"
      onKeyDown={(e) => {
        if (
          e.key === 'Escape' &&
          !e.defaultPrevented &&
          ref.current?.contains(document.activeElement) === true
        ) {
          e.preventDefault();
          e.stopPropagation();
          useApp.getState().setInboxOpen(false);
        }
      }}
    >
      <InboxView />
    </aside>
  );
}
