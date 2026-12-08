import { useEffect, useRef } from 'react';
import { useApp } from '../store/app';
import { ControlRoom } from './ControlRoom';

/** Control room as a full overlay over the main area (toggled by `view.controlRoom`). */
export function ControlRoomOverlay(): React.JSX.Element | null {
  const open = useApp((s) => s.controlRoomOpen);
  const ref = useRef<HTMLElement>(null);
  useEffect(() => {
    if (open) ref.current?.focus();
  }, [open]);
  if (!open) return null;
  return (
    <section
      ref={ref}
      tabIndex={-1}
      aria-label="Agents"
      data-testid="control-room-overlay"
      className="absolute inset-0 z-10 bg-term outline-none"
      onKeyDown={(e) => {
        if (
          e.key === 'Escape' &&
          !e.defaultPrevented &&
          ref.current?.contains(document.activeElement) === true
        ) {
          e.preventDefault();
          e.stopPropagation();
          useApp.getState().setControlRoomOpen(false);
        }
      }}
    >
      <ControlRoom />
    </section>
  );
}
