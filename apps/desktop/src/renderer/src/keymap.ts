// The one keymap table. Every command has a shortcut per platform: Cmd on macOS; on Linux,
// Ctrl+Shift (or a non-character key) so plain Ctrl+letter stays with the shell (Ctrl+K kills
// the line, Ctrl+D sends EOF, ...).

export type Platform = 'mac' | 'linux';

export type CommandId =
  | 'palette.toggle'
  | 'tab.new'
  | 'tab.close'
  | 'tab.next'
  | 'tab.prev'
  | 'pane.splitRight'
  | 'pane.splitDown'
  | 'pane.close'
  | 'pane.focusNext'
  | 'pane.focusPrev'
  | 'pane.reattach'
  | 'view.terminals'
  | 'view.agents'
  | 'view.inbox'
  | 'agent.new'
  | 'agent.interrupt'
  | 'agent.toggleView'
  | 'agent.remove'
  | 'inbox.allowOnce'
  | 'inbox.allowAlways'
  | 'inbox.reject'
  | 'inbox.goToAgent'
  | 'window.reload'
  | 'window.toggleDevTools';

export interface KeymapEntry {
  readonly id: CommandId;
  readonly title: string;
  /** Binding per platform, e.g. `Cmd+Shift+D`. Key names follow `KeyboardEvent.code` sans prefix. */
  readonly keys: Readonly<Record<Platform, string>>;
  /** Only available in development builds. */
  readonly devOnly?: boolean;
}

export const KEYMAP: readonly KeymapEntry[] = [
  { id: 'palette.toggle', title: 'Command Palette', keys: { mac: 'Cmd+K', linux: 'Ctrl+Shift+K' } },
  { id: 'tab.new', title: 'New Tab', keys: { mac: 'Cmd+T', linux: 'Ctrl+Shift+T' } },
  { id: 'tab.close', title: 'Close Tab', keys: { mac: 'Cmd+Alt+W', linux: 'Ctrl+Alt+Shift+W' } },
  { id: 'tab.next', title: 'Next Tab', keys: { mac: 'Cmd+Shift+]', linux: 'Ctrl+PageDown' } },
  { id: 'tab.prev', title: 'Previous Tab', keys: { mac: 'Cmd+Shift+[', linux: 'Ctrl+PageUp' } },
  { id: 'pane.splitRight', title: 'Split Right', keys: { mac: 'Cmd+D', linux: 'Ctrl+Shift+D' } },
  {
    id: 'pane.splitDown',
    title: 'Split Down',
    keys: { mac: 'Cmd+Shift+D', linux: 'Ctrl+Shift+E' },
  },
  { id: 'pane.close', title: 'Close Pane', keys: { mac: 'Cmd+W', linux: 'Ctrl+Shift+W' } },
  { id: 'pane.focusNext', title: 'Focus Next Pane', keys: { mac: 'Cmd+]', linux: 'Ctrl+Shift+]' } },
  {
    id: 'pane.focusPrev',
    title: 'Focus Previous Pane',
    keys: { mac: 'Cmd+[', linux: 'Ctrl+Shift+[' },
  },
  {
    id: 'pane.reattach',
    title: 'Reattach or Retry Pane',
    keys: { mac: 'Cmd+Shift+A', linux: 'Ctrl+Shift+A' },
  },
  {
    id: 'view.terminals',
    title: 'Show Terminals',
    keys: { mac: 'Cmd+1', linux: 'Ctrl+Shift+1' },
  },
  { id: 'view.agents', title: 'Show Agents', keys: { mac: 'Cmd+2', linux: 'Ctrl+Shift+2' } },
  { id: 'view.inbox', title: 'Show Inbox', keys: { mac: 'Cmd+3', linux: 'Ctrl+Shift+3' } },
  { id: 'agent.new', title: 'New Agent', keys: { mac: 'Cmd+Shift+N', linux: 'Ctrl+Shift+N' } },
  {
    id: 'agent.interrupt',
    title: 'Interrupt Focused Agent',
    keys: { mac: 'Cmd+.', linux: 'Ctrl+Shift+.' },
  },
  {
    id: 'agent.toggleView',
    title: 'Agent: Toggle Terminal / Activity',
    keys: { mac: 'Cmd+Shift+J', linux: 'Ctrl+Shift+J' },
  },
  {
    id: 'agent.remove',
    title: 'Remove Focused Agent',
    keys: { mac: 'Cmd+Shift+Backspace', linux: 'Ctrl+Shift+Backspace' },
  },
  {
    id: 'inbox.allowOnce',
    title: 'Inbox: Allow Once',
    keys: { mac: 'Cmd+Shift+Y', linux: 'Ctrl+Shift+Y' },
  },
  {
    id: 'inbox.allowAlways',
    title: 'Inbox: Always Allow',
    keys: { mac: 'Cmd+Alt+Shift+Y', linux: 'Ctrl+Alt+Shift+Y' },
  },
  {
    id: 'inbox.reject',
    title: 'Inbox: Reject',
    keys: { mac: 'Cmd+Shift+X', linux: 'Ctrl+Shift+X' },
  },
  {
    id: 'inbox.goToAgent',
    title: 'Inbox: Go to Agent',
    keys: { mac: 'Cmd+Shift+G', linux: 'Ctrl+Shift+G' },
  },
  {
    id: 'window.reload',
    title: 'Reload Window',
    keys: { mac: 'Cmd+Shift+R', linux: 'Ctrl+Shift+R' },
  },
  {
    id: 'window.toggleDevTools',
    title: 'Toggle Developer Tools',
    keys: { mac: 'Cmd+Alt+I', linux: 'Ctrl+Shift+I' },
    devOnly: true,
  },
];

export interface Binding {
  readonly ctrl: boolean;
  readonly shift: boolean;
  readonly alt: boolean;
  readonly meta: boolean;
  /** `KeyboardEvent.code`, e.g. `KeyT`, `BracketRight`, `PageDown`. */
  readonly code: string;
}

const SYMBOL_CODES: Readonly<Record<string, string>> = {
  '[': 'BracketLeft',
  ']': 'BracketRight',
  ',': 'Comma',
  '.': 'Period',
  '/': 'Slash',
  ';': 'Semicolon',
  "'": 'Quote',
  '`': 'Backquote',
  '-': 'Minus',
  '=': 'Equal',
  '\\': 'Backslash',
};

function keyToCode(key: string): string {
  if (/^[A-Z]$/.test(key)) return `Key${key}`;
  if (/^[0-9]$/.test(key)) return `Digit${key}`;
  return SYMBOL_CODES[key] ?? key;
}

/** Parses `Ctrl+Shift+T`-style strings. Throws on unknown modifiers or a missing key. */
export function parseBinding(spec: string): Binding {
  const parts = spec.split('+');
  const key = parts.pop();
  if (key === undefined || key === '') throw new Error(`binding without a key: ${spec}`);
  const b = { ctrl: false, shift: false, alt: false, meta: false };
  for (const m of parts) {
    if (m === 'Ctrl') b.ctrl = true;
    else if (m === 'Shift') b.shift = true;
    else if (m === 'Alt') b.alt = true;
    else if (m === 'Cmd') b.meta = true;
    else throw new Error(`unknown modifier ${m} in ${spec}`);
  }
  return { ...b, code: keyToCode(key) };
}

export function bindingId(b: Binding): string {
  return `${b.ctrl ? 'C' : ''}${b.shift ? 'S' : ''}${b.alt ? 'A' : ''}${b.meta ? 'M' : ''}-${b.code}`;
}

export interface KeyEventLike {
  readonly ctrlKey: boolean;
  readonly shiftKey: boolean;
  readonly altKey: boolean;
  readonly metaKey: boolean;
  readonly code: string;
}

export function matchesBinding(b: Binding, e: KeyEventLike): boolean {
  return (
    b.code === e.code &&
    b.ctrl === e.ctrlKey &&
    b.shift === e.shiftKey &&
    b.alt === e.altKey &&
    b.meta === e.metaKey
  );
}

/** Commands available on `platform`, with parsed bindings. */
export function commandsFor(
  platform: Platform,
  dev: boolean,
): readonly (KeymapEntry & { readonly binding: Binding })[] {
  return KEYMAP.filter((c) => dev || c.devOnly !== true).map((c) => ({
    ...c,
    binding: parseBinding(c.keys[platform]),
  }));
}

/** The command bound to a key event, if any. */
export function commandForEvent(
  platform: Platform,
  dev: boolean,
  e: KeyEventLike,
): CommandId | null {
  return commandsFor(platform, dev).find((c) => matchesBinding(c.binding, e))?.id ?? null;
}

const MAC_SYMBOLS: Readonly<Record<string, string>> = {
  Cmd: '⌘',
  Shift: '⇧',
  Alt: '⌥',
  Ctrl: '⌃',
};

/** Display form of a binding: `⌘⇧D` on macOS, `Ctrl+Shift+D` on Linux. */
export function formatKeys(spec: string, platform: Platform): string[] {
  const parts = spec.split('+');
  if (platform === 'linux') return parts;
  return parts.map((p) => MAC_SYMBOLS[p] ?? p);
}

export function detectPlatform(userAgent: string): Platform {
  return /Mac/i.test(userAgent) ? 'mac' : 'linux';
}
