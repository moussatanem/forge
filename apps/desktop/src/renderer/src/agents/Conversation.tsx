import type { ToolCall } from '@forge/protocol';
import { useLayoutEffect, useRef, useState } from 'react';
import type { TranscriptEntry } from '../store/agents';
import { ChevronIcon } from './icons';
import { ToolCallCard } from './ToolCallCard';
import { TruncatedNote } from './TruncatedNote';

function Thought({ text, truncated }: { text: string; truncated: boolean }): React.JSX.Element {
  const [open, setOpen] = useState(false);
  const first = text.trim().split('\n')[0] ?? '';
  return (
    <div className="text-xs text-muted" data-testid="thought">
      <button
        type="button"
        className="flex max-w-full items-center gap-1.5 text-left hover:text-fg"
        aria-expanded={open}
        onClick={() => {
          setOpen((o) => !o);
        }}
      >
        <ChevronIcon open={open} />
        <span className="shrink-0 text-faint">Thinking</span>
        {!open && <span className="truncate italic">{first}</span>}
      </button>
      {open && (
        <div className="mt-1 ml-[18px] border-l border-line pl-3 leading-relaxed whitespace-pre-wrap italic">
          {text}
        </div>
      )}
      {truncated && <TruncatedNote what="this thought" />}
    </div>
  );
}

function Row({
  entry,
  toolCalls,
  truncatedCalls,
  cwd,
}: {
  entry: TranscriptEntry;
  toolCalls: Readonly<Record<string, ToolCall>>;
  truncatedCalls: Readonly<Record<string, true>>;
  cwd: string | undefined;
}): React.JSX.Element | null {
  switch (entry.kind) {
    case 'user':
      return (
        <div
          className="rounded border border-line bg-panel px-3 py-2 text-[13px] leading-relaxed whitespace-pre-wrap text-fg"
          data-testid="user-message"
        >
          <div className="mb-0.5 text-[11px] text-faint">You</div>
          {entry.text}
          {entry.truncated === true && <TruncatedNote what="this prompt" />}
        </div>
      );
    case 'message':
      return (
        <div
          className="text-[13px] leading-relaxed whitespace-pre-wrap text-fg/90"
          data-testid="agent-message"
        >
          {entry.text}
          {entry.truncated === true && <TruncatedNote what="this message" />}
        </div>
      );
    case 'thought':
      return <Thought text={entry.text} truncated={entry.truncated === true} />;
    case 'tool': {
      const call = toolCalls[entry.toolCallId];
      if (call === undefined) return null;
      return (
        <div>
          <ToolCallCard call={call} cwd={cwd} />
          {truncatedCalls[entry.toolCallId] === true && <TruncatedNote what="this tool call" />}
        </div>
      );
    }
    case 'gap':
      return (
        <div className="text-center text-[11px] text-faint">
          {entry.to - entry.from + 1} earlier updates are no longer retained
        </div>
      );
  }
}

const NONE: Readonly<Record<string, true>> = {};

interface Props {
  readonly entries: readonly TranscriptEntry[];
  readonly toolCalls: Readonly<Record<string, ToolCall>>;
  /** Tool calls whose content the daemon cut. */
  readonly truncatedCalls?: Readonly<Record<string, true>>;
  readonly cwd: string | undefined;
  /** Rendered first inside the scroller (e.g. the sticky plan in narrow panes). */
  readonly header?: React.ReactNode;
  readonly empty: React.ReactNode;
}

/** The conversation stream; follows new output while scrolled to the bottom. */
export function Conversation({
  entries,
  toolCalls,
  truncatedCalls = NONE,
  cwd,
  header,
  empty,
}: Props): React.JSX.Element {
  const ref = useRef<HTMLDivElement>(null);
  const stick = useRef(true);
  useLayoutEffect(() => {
    const el = ref.current;
    if (el !== null && stick.current) el.scrollTop = el.scrollHeight;
  }, [entries, toolCalls]);
  return (
    <div
      ref={ref}
      className="scroll-quiet min-h-0 flex-1 overflow-y-auto"
      onScroll={(e) => {
        const el = e.currentTarget;
        stick.current = el.scrollHeight - el.scrollTop - el.clientHeight < 24;
      }}
      data-testid="conversation"
    >
      {header}
      <div className="mx-auto flex max-w-3xl flex-col gap-3 px-4 py-4">
        {entries.length === 0 && empty}
        {entries.map((e) => (
          <div key={e.key} className="lazy-row">
            <Row entry={e} toolCalls={toolCalls} truncatedCalls={truncatedCalls} cwd={cwd} />
          </div>
        ))}
      </div>
    </div>
  );
}
