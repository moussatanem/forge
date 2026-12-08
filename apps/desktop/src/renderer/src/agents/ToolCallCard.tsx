import type { ToolCall } from '@forge/protocol';
import { useState } from 'react';
import { DiffView } from './DiffView';
import { relPath, TOOL_KIND_LABEL, TOOL_STATUS_LABEL, TOOL_STATUS_TEXT } from './format';
import { ChevronIcon, ToolKindIcon } from './icons';

/** One tool call: kind, title, status, locations and content (text or diff). */
export function ToolCallCard({
  call,
  cwd,
}: {
  call: ToolCall;
  cwd: string | undefined;
}): React.JSX.Element {
  const diffPaths = new Set(call.content.flatMap((c) => (c.kind === 'diff' ? [c.path] : [])));
  const hasDiff = diffPaths.size > 0;
  const [open, setOpen] = useState(hasDiff || call.status !== 'completed');
  // A diff already names its file; list only the other locations.
  const locations = call.locations.filter((l) => l.line !== undefined || !diffPaths.has(l.path));
  const hasBody = call.content.length > 0 || locations.length > 0;
  return (
    <div
      className="rounded border border-line bg-panel/60"
      data-testid="tool-call"
      data-status={call.status}
    >
      <button
        type="button"
        className="flex w-full items-center gap-2 px-2.5 py-1.5 text-left text-xs"
        aria-expanded={open}
        disabled={!hasBody}
        onClick={() => {
          setOpen((o) => !o);
        }}
      >
        <span className="text-muted">
          <ToolKindIcon kind={call.toolKind} />
        </span>
        <span className="shrink-0 text-faint">{TOOL_KIND_LABEL[call.toolKind]}</span>
        <span className="min-w-0 truncate text-fg/90">{call.title}</span>
        <span className={`ml-auto shrink-0 text-[11px] ${TOOL_STATUS_TEXT[call.status]}`}>
          {TOOL_STATUS_LABEL[call.status]}
        </span>
        {hasBody && (
          <span className="shrink-0 text-faint">
            <ChevronIcon open={open} />
          </span>
        )}
      </button>
      {open && hasBody && (
        <div className="space-y-2 border-t border-line px-2.5 py-2">
          {locations.length > 0 && (
            <ul className="space-y-0.5 font-mono text-[11px] text-muted">
              {locations.map((l, i) => (
                <li
                  key={`${l.path}:${String(l.line ?? 0)}:${String(i)}`}
                  className="truncate"
                  title={l.path}
                >
                  {relPath(l.path, cwd)}
                  {l.line !== undefined && <span className="text-faint">:{l.line}</span>}
                </li>
              ))}
            </ul>
          )}
          {call.content.map((c, i) =>
            c.kind === 'diff' ? (
              <DiffView
                key={i}
                path={c.path}
                label={relPath(c.path, cwd)}
                oldText={c.oldText}
                newText={c.newText}
              />
            ) : (
              <pre
                key={i}
                className="scroll-quiet max-h-64 overflow-auto rounded bg-chrome px-2.5 py-1.5 font-mono text-[11.5px] leading-relaxed whitespace-pre-wrap text-fg/80"
              >
                {c.text}
              </pre>
            ),
          )}
        </div>
      )}
    </div>
  );
}
