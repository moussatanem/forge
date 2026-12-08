import type { PlanEntry } from '@forge/protocol';
import { CheckIcon } from './icons';

function Mark({ status }: { status: PlanEntry['status'] }): React.JSX.Element {
  if (status === 'completed') {
    return (
      <span className="mt-px flex h-3.5 w-3.5 shrink-0 items-center justify-center rounded-sm bg-st-done/20 text-st-done">
        <CheckIcon className="h-3 w-3" />
      </span>
    );
  }
  return (
    <span
      className={`mt-px h-3.5 w-3.5 shrink-0 rounded-sm border ${
        status === 'inProgress' ? 'border-st-working bg-st-working/15' : 'border-white/20'
      }`}
    />
  );
}

/** The agent's plan as a checklist. */
export function PlanList({ entries }: { entries: readonly PlanEntry[] }): React.JSX.Element {
  return (
    <ol className="space-y-1.5" data-testid="plan">
      {entries.map((e, i) => (
        <li
          key={i}
          className={`flex gap-2 text-xs leading-snug ${
            e.status === 'completed'
              ? 'text-muted line-through decoration-white/20'
              : e.status === 'inProgress'
                ? 'text-fg'
                : 'text-fg/75'
          }`}
          data-status={e.status}
        >
          <Mark status={e.status} />
          <span className="min-w-0">
            {e.content}
            {e.priority === 'high' && e.status !== 'completed' && (
              <span className="ml-1.5 text-[10px] text-st-approval">high</span>
            )}
          </span>
        </li>
      ))}
    </ol>
  );
}
