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
  | 'jump.open'
  | 'worktree.compose'
  | 'worktree.diff'
  | 'sidebar.focus'
  | 'sidebar.toggle'
  | 'view.controlRoom'
  | 'inbox.toggle'
  | 'keys.terminalFirst'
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
    id: 'jump.open',
    title: 'Jump to Worktree or Agent',
    keys: { mac: 'Cmd+J', linux: 'Ctrl+Shift+J' },
  },
  {
    id: 'worktree.compose',
    title: 'New Worktree or Agent',
    keys: { mac: 'Cmd+N', linux: 'Ctrl+Shift+N' },
  },
  {
    id: 'worktree.diff',
    title: 'Review Worktree Diff',
    keys: { mac: 'Cmd+Alt+D', linux: 'Ctrl+Alt+Shift+D' },
  },
  { id: 'sidebar.focus', title: 'Focus Sidebar', keys: { mac: 'Cmd+1', linux: 'Ctrl+Shift+1' } },
  { id: 'view.controlRoom', title: 'Control Room', keys: { mac: 'Cmd+2', linux: 'Ctrl+Shift+2' } },
  { id: 'inbox.toggle', title: 'Toggle Inbox', keys: { mac: 'Cmd+3', linux: 'Ctrl+Shift+3' } },
  { id: 'sidebar.toggle', title: 'Toggle Sidebar', keys: { mac: 'Cmd+B', linux: 'Ctrl+Shift+B' } },
  {
    id: 'keys.terminalFirst',
    title: 'Toggle Terminal Keys First',
    keys: { mac: 'Cmd+Alt+K', linux: 'Ctrl+Alt+Shift+K' },
  },
  {
    id: 'agent.interrupt',
    title: 'Interrupt Focused Agent',
    keys: { mac: 'Cmd+.', linux: 'Ctrl+Shift+.' },
  },
  {
    id: 'agent.toggleView',
    title: 'Agent: Toggle Terminal / Activity',
    keys: { mac: 'Cmd+Shift+J', linux: 'Ctrl+Shift+Y' },
  },
  {
    id: 'agent.remove',
    title: 'Remove Focused Agent',
    keys: { mac: 'Cmd+Shift+Backspace', linux: 'Ctrl+Shift+Backspace' },
  },
  {
    id: 'inbox.allowOnce',
    title: 'Inbox: Allow Once',
    keys: { mac: 'Cmd+Shift+Y', linux: 'Ctrl+Shift+O' },
  },
  {
    id: 'inbox.allowAlways',
    title: 'Inbox: Always Allow',
    keys: { mac: 'Cmd+Alt+Shift+Y', linux: 'Ctrl+Alt+Shift+O' },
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
  /** Used to tell whether a terminal has focus (xterm's helper textarea lives in `.xterm`). */
  readonly target?: unknown;
}

/** Commands that stay active while a terminal is focused in "terminal keys first" mode. */
export const TERMINAL_FIRST_COMMANDS: readonly CommandId[] = [
  'palette.toggle',
  'keys.terminalFirst',
];

export interface KeyMode {
  readonly terminalFirst: boolean;
  readonly terminalFocused: boolean;
}

let terminalFirstMode = false;

/** Set from the persisted preference (store/prefs.ts); read by every shortcut check. */
export function setTerminalFirst(on: boolean): void {
  terminalFirstMode = on;
}

function isTerminalTarget(target: unknown): boolean {
  const t = target as { closest?: (sel: string) => unknown } | null | undefined;
  return typeof t?.closest === 'function' && t.closest('.xterm') !== null;
}

/** Mode derived from the global preference and the event's target. */
export function modeForEvent(e: KeyEventLike): KeyMode {
  return { terminalFirst: terminalFirstMode, terminalFocused: isTerminalTarget(e.target) };
}

/**
 * Whether a binding would take a key combination the terminal needs (D-049).
 * Linux: Ctrl+<char> without Shift, Alt without Ctrl+Shift, Ctrl+Alt+<letter> without Shift,
 * Ctrl+Shift+C/V (copy/paste), plus the keys every TUI uses. macOS: every Ctrl or Alt combo
 * without Cmd; Cmd combos are free. Exception: Linux Ctrl+PageUp/PageDown switch tabs.
 */
export function isProtectedKey(platform: Platform, b: Binding): boolean {
  const navKey = /^(Arrow(Up|Down|Left|Right)|Home|End|PageUp|PageDown)$/.test(b.code);
  const fKey = /^F([1-9]|1[0-2])$/.test(b.code);
  if (platform === 'mac') {
    if (b.meta) return false;
    return b.ctrl || b.alt || b.code === 'Escape' || b.code === 'Tab' || navKey || fKey;
  }
  if (b.code === 'Escape' || b.code === 'Tab') return true;
  if (!b.ctrl && !b.alt && !b.shift && (fKey || navKey)) return true;
  if (b.code.startsWith('Arrow') && (b.ctrl || b.alt)) return true;
  if (navKey && !b.ctrl && !b.alt) return true;
  const charKey =
    /^(Key|Digit)/.test(b.code) ||
    /^(BracketLeft|BracketRight|Backslash|Space|Minus|Backquote|Quote|Semicolon|Comma|Period|Slash|Equal)$/.test(
      b.code,
    );
  if (b.ctrl && !b.alt && !b.shift && charKey) return true;
  if (b.alt && !(b.ctrl && b.shift)) return true;
  if (b.ctrl && b.alt && !b.shift && b.code.startsWith('Key')) return true;
  if (b.ctrl && b.shift && !b.alt && (b.code === 'KeyC' || b.code === 'KeyV')) return true;
  return false;
}

/** Documented protected-key exceptions: Linux Ctrl+PageUp/PageDown (tab.prev / tab.next). */
export const PROTECTED_EXCEPTIONS: Readonly<Record<Platform, readonly string[]>> = {
  mac: [],
  linux: ['Ctrl+PageUp', 'Ctrl+PageDown'],
};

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
  mode: KeyMode = modeForEvent(e),
): CommandId | null {
  const id = commandsFor(platform, dev).find((c) => matchesBinding(c.binding, e))?.id ?? null;
  if (id === null) return null;
  if (mode.terminalFirst && mode.terminalFocused && !TERMINAL_FIRST_COMMANDS.includes(id)) {
    return null;
  }
  return id;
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
