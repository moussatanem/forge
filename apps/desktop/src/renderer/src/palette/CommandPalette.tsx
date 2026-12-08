import { Command } from 'cmdk';
import { useEffect, useRef } from 'react';
import { runCommand } from '../commands';
import { commandsFor, formatKeys } from '../keymap';
import { IS_DEV, PLATFORM } from '../platform';
import { useApp } from '../store/app';

const COMMANDS = commandsFor(PLATFORM, IS_DEV).filter((c) => c.id !== 'palette.toggle');

function Keys({ spec }: { spec: string }): React.JSX.Element {
  return (
    <span className="ml-auto flex gap-1">
      {formatKeys(spec, PLATFORM).map((k) => (
        <kbd key={k} className="kbd">
          {k}
        </kbd>
      ))}
    </span>
  );
}

/** Cmd/Ctrl+K palette listing every command of the keymap table. */
export function CommandPalette(): React.JSX.Element | null {
  const open = useApp((s) => s.paletteOpen);
  const inputRef = useRef<HTMLInputElement>(null);

  useEffect(() => {
    if (open) inputRef.current?.focus();
  }, [open]);

  if (!open) return null;
  return (
    <div
      className="fixed inset-0 z-50 flex justify-center bg-black/40 pt-[12vh]"
      onMouseDown={() => {
        useApp.getState().setPaletteOpen(false);
      }}
    >
      <Command
        label="Command palette"
        loop
        className="h-fit w-[min(560px,90vw)] overflow-hidden rounded-lg border border-white/10 bg-panel shadow-2xl shadow-black/50"
        onMouseDown={(e) => {
          e.stopPropagation();
        }}
        onKeyDown={(e) => {
          if (e.key === 'Escape') {
            e.preventDefault();
            useApp.getState().setPaletteOpen(false);
          }
        }}
      >
        <Command.Input
          ref={inputRef}
          placeholder="Type a command"
          className="w-full border-b border-line bg-transparent px-4 py-3 text-sm text-fg outline-none placeholder:text-faint"
        />
        <Command.List className="max-h-80 overflow-y-auto p-1.5">
          <Command.Empty className="px-3 py-6 text-center text-xs text-muted">
            No matching command
          </Command.Empty>
          {COMMANDS.map((c) => (
            <Command.Item
              key={c.id}
              value={c.title}
              onSelect={() => {
                useApp.getState().setPaletteOpen(false);
                runCommand(c.id);
              }}
              className="flex cursor-default items-center rounded px-3 py-2 text-[13px] text-fg/90 data-[selected=true]:bg-white/[0.07] data-[selected=true]:text-fg"
            >
              {c.title}
              <Keys spec={c.keys[PLATFORM]} />
            </Command.Item>
          ))}
        </Command.List>
      </Command>
    </div>
  );
}
