import type { HarnessInfo } from '@forge/protocol';
import { useState } from 'react';
import { parseArgv, quoteArg } from '../agents/argv';

/** Copies `text` to the clipboard; resolves false when the clipboard is unavailable. */
function copyText(text: string): Promise<boolean> {
  return navigator.clipboard.writeText(text).then(
    () => true,
    () => false,
  );
}

/** A command the user may want to run themselves (install hint), with a copy button. */
export function CopyableCommand({ text }: { text: string }): React.JSX.Element {
  const [copied, setCopied] = useState<boolean | null>(null);
  return (
    <span className="mt-1 flex items-start gap-2" data-testid="install-hint">
      <code className="min-w-0 flex-1 rounded border border-line bg-chrome px-2 py-1 font-mono text-[11px] break-all text-fg/85 select-text">
        {text}
      </code>
      <button
        type="button"
        className="btn h-6 shrink-0 px-2 text-[11px]"
        onClick={(e) => {
          e.preventDefault();
          void copyText(text).then(setCopied);
        }}
      >
        {copied === true ? 'Copied' : copied === false ? 'Copy failed' : 'Copy'}
      </button>
    </span>
  );
}

export function HarnessRow({
  h,
  selected,
  onSelect,
  alternative,
}: {
  h: HarnessInfo;
  selected: boolean;
  onSelect: () => void;
  /** A harness that works today in place of this unavailable one. */
  alternative: { readonly harness: HarnessInfo; readonly pick: () => void } | null;
}): React.JSX.Element {
  return (
    <div
      className={`flex gap-3 rounded border px-3 py-2 ${
        !h.available
          ? 'border-line opacity-80'
          : selected
            ? 'border-accent/50 bg-accent/[0.07]'
            : 'border-line hover:border-white/15'
      }`}
      data-testid="harness"
      data-harness-id={h.id}
    >
      <input
        id={`harness-${h.id}`}
        type="radio"
        name="harness"
        className="mt-0.5 accent-[var(--color-accent)]"
        checked={selected}
        disabled={!h.available}
        onChange={onSelect}
      />
      <span className="min-w-0 flex-1">
        <label htmlFor={`harness-${h.id}`} className="flex items-center gap-2 text-[13px] text-fg">
          {h.name}
          {h.kind === 'pty' && (
            <span className="rounded border border-line px-1 font-mono text-[10px] leading-4 text-muted">
              terminal
            </span>
          )}
          {h.version !== undefined && (
            <span className="font-mono text-[11px] text-faint">{h.version}</span>
          )}
          <span className={`ml-auto text-[11px] ${h.available ? 'text-st-done' : 'text-faint'}`}>
            {h.available ? (h.viaNpx === true ? 'Available via npx' : 'Available') : 'Not found'}
          </span>
        </label>
        {!h.available && h.missingReason !== undefined && (
          <span className="mt-0.5 block text-[11px] text-muted">{h.missingReason}</span>
        )}
        {(!h.available || h.viaNpx === true) && h.installHint !== undefined && (
          <CopyableCommand text={h.installHint} />
        )}
        {alternative !== null && (
          <span className="mt-1.5 flex items-center gap-2 text-[11px] text-muted">
            <span>{alternative.harness.name} is available instead.</span>
            <button
              type="button"
              className="btn h-6 px-2 text-[11px]"
              data-testid="use-alternative"
              onClick={alternative.pick}
            >
              Use {alternative.harness.name}
            </button>
          </span>
        )}
      </span>
    </div>
  );
}

/** Live preview of the argv the custom harness will run. */
export function ArgvPreview({ command }: { command: string }): React.JSX.Element | null {
  if (command.trim() === '') return null;
  const parsed = parseArgv(command);
  if (!parsed.ok) {
    return (
      <p className="mt-1.5 text-[11px] text-danger" data-testid="argv-error">
        {parsed.error}
      </p>
    );
  }
  return (
    <div className="mt-1.5 flex flex-wrap items-center gap-1" data-testid="argv-preview">
      <span className="mr-1 text-[11px] text-faint">Runs</span>
      {parsed.argv.map((a, i) => (
        <code
          // Arguments may repeat; their position is their identity.
          key={i}
          className={`rounded border px-1.5 font-mono text-[11px] leading-5 break-all ${
            i === 0 ? 'border-accent/30 text-fg' : 'border-line text-fg/80'
          }`}
          data-testid="argv-item"
        >
          {quoteArg(a)}
        </code>
      ))}
    </div>
  );
}
