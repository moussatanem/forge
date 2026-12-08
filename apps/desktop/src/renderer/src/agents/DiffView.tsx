import { useMemo } from 'react';
import { diffStat, unifiedDiff, type Hunk } from './diff';

const LINE: Readonly<Record<'ctx' | 'add' | 'del', string>> = {
  ctx: 'text-fg/75',
  add: 'bg-diff-add/10 text-diff-add',
  del: 'bg-diff-del/10 text-diff-del',
};
const SIGN = { ctx: ' ', add: '+', del: '-' } as const;

interface Props {
  readonly path: string;
  readonly oldText: string | undefined;
  readonly newText: string;
  /** Header label for the file (usually relative to the agent's cwd). */
  readonly label: string;
  /** Cap on rendered lines; the rest is summarized. */
  readonly maxLines?: number;
}

function capHunks(hunks: readonly Hunk[], max: number): { shown: Hunk[]; hidden: number } {
  const shown: Hunk[] = [];
  let budget = max;
  let hidden = 0;
  for (const h of hunks) {
    const lines = h.lines.slice(0, Math.max(0, budget));
    hidden += h.lines.length - lines.length;
    budget -= lines.length;
    if (lines.length > 0) shown.push({ header: h.header, lines });
  }
  return { shown, hidden };
}

/** Hand-made unified diff with line coloring (D-043). */
export function DiffView({ oldText, newText, label, maxLines = 400 }: Props): React.JSX.Element {
  const hunks = useMemo(() => unifiedDiff(oldText, newText), [oldText, newText]);
  const stat = useMemo(() => diffStat(hunks), [hunks]);
  const { shown, hidden } = useMemo(() => capHunks(hunks, maxLines), [hunks, maxLines]);
  return (
    <div className="overflow-hidden rounded border border-line bg-chrome" data-testid="diff">
      <div className="flex items-center gap-2 border-b border-line px-2.5 py-1 text-[11px]">
        <span className="truncate font-mono text-fg/85" title={label}>
          {label}
        </span>
        {oldText === undefined && <span className="text-faint">new file</span>}
        <span className="ml-auto shrink-0 font-mono tabular-nums">
          <span className="text-diff-add">+{stat.added}</span>{' '}
          <span className="text-diff-del">-{stat.removed}</span>
        </span>
      </div>
      {hunks.length === 0 ? (
        <div className="px-2.5 py-1.5 text-[11px] text-faint">No changes</div>
      ) : (
        <div className="scroll-quiet max-h-96 overflow-auto py-1 font-mono text-[11.5px] leading-[1.55]">
          {shown.map((h) => {
            return (
              <div key={h.header}>
                <div className="px-2.5 text-faint">{h.header}</div>
                {h.lines.map((l, i) => (
                  <div
                    key={i}
                    className={`flex min-w-fit whitespace-pre ${LINE[l.kind]}`}
                    data-diff={l.kind}
                  >
                    <span className="w-9 shrink-0 select-none pr-1.5 text-right text-faint/80">
                      {l.oldNo ?? ''}
                    </span>
                    <span className="w-9 shrink-0 select-none pr-1.5 text-right text-faint/80">
                      {l.newNo ?? ''}
                    </span>
                    <span className="w-4 shrink-0 select-none text-center">{SIGN[l.kind]}</span>
                    <span className="pr-3">{l.text}</span>
                  </div>
                ))}
              </div>
            );
          })}
          {hidden > 0 && (
            <div className="px-2.5 pt-1 text-faint">{hidden} more lines not shown</div>
          )}
        </div>
      )}
    </div>
  );
}
