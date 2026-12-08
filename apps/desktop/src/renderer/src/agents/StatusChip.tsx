import type { AgentStatus } from '@forge/protocol';
import { STATUS_DOT, STATUS_LABEL, STATUS_TEXT } from './format';

/** Small status label with a colored dot. Flat colors only. */
export function StatusChip({ status }: { status: AgentStatus }): React.JSX.Element {
  return (
    <span
      className={`inline-flex h-5 shrink-0 items-center gap-1.5 rounded border border-current/20 bg-current/[0.06] px-1.5 text-[11px] font-medium ${STATUS_TEXT[status]}`}
      data-testid="agent-status"
      data-status={status}
    >
      <span className={`h-1.5 w-1.5 rounded-full ${STATUS_DOT[status]}`} aria-hidden="true" />
      {STATUS_LABEL[status]}
    </span>
  );
}
