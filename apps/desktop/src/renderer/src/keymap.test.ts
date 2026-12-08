import { describe, expect, it } from 'vitest';
import {
  bindingId,
  commandForEvent,
  commandsFor,
  detectPlatform,
  formatKeys,
  isProtectedKey,
  KEYMAP,
  parseBinding,
  PROTECTED_EXCEPTIONS,
  TERMINAL_FIRST_COMMANDS,
  type CommandId,
  type Platform,
} from './keymap';

const PLATFORMS: Platform[] = ['mac', 'linux'];

describe('keymap', () => {
  it('has unique command ids', () => {
    expect(new Set(KEYMAP.map((c) => c.id)).size).toBe(KEYMAP.length);
  });

  it.each(PLATFORMS)('has no conflicting bindings on %s', (platform) => {
    const ids = commandsFor(platform, true).map((c) => bindingId(c.binding));
    expect(new Set(ids).size).toBe(ids.length);
  });

  it('uses Cmd for every macOS binding', () => {
    for (const c of commandsFor('mac', true)) expect(c.binding.meta).toBe(true);
  });

  it('never takes a plain Ctrl+character from the shell on Linux', () => {
    for (const c of commandsFor('linux', true)) {
      const b = c.binding;
      expect(b.meta).toBe(false);
      const charKey = /^(Key|Digit)|^(Bracket|Comma|Period|Slash|Semicolon|Quote|Minus|Equal)/.test(
        b.code,
      );
      if (charKey) expect(b.ctrl && b.shift).toBe(true);
    }
  });

  it('binds the D-049 commands on both platforms', () => {
    const L = { ctrlKey: true, shiftKey: true, altKey: false, metaKey: false };
    const M = { ctrlKey: false, shiftKey: false, altKey: false, metaKey: true };
    const lin = (code: string, over = {}): CommandId | null =>
      commandForEvent('linux', false, { ...L, ...over, code });
    const mac = (code: string, over = {}): CommandId | null =>
      commandForEvent('mac', false, { ...M, ...over, code });
    expect(lin('Digit1')).toBe('sidebar.focus');
    expect(lin('Digit2')).toBe('view.controlRoom');
    expect(lin('Digit3')).toBe('inbox.toggle');
    expect(lin('KeyB')).toBe('sidebar.toggle');
    expect(lin('KeyJ')).toBe('jump.open');
    expect(lin('KeyN')).toBe('worktree.compose');
    expect(lin('KeyY')).toBe('agent.toggleView');
    expect(lin('KeyO')).toBe('inbox.allowOnce');
    expect(lin('KeyO', { altKey: true })).toBe('inbox.allowAlways');
    expect(lin('KeyD', { altKey: true })).toBe('worktree.diff');
    expect(lin('KeyK', { altKey: true })).toBe('keys.terminalFirst');
    expect(mac('Digit1')).toBe('sidebar.focus');
    expect(mac('Digit2')).toBe('view.controlRoom');
    expect(mac('Digit3')).toBe('inbox.toggle');
    expect(mac('KeyB')).toBe('sidebar.toggle');
    expect(mac('KeyJ')).toBe('jump.open');
    expect(mac('KeyN')).toBe('worktree.compose');
    expect(mac('KeyJ', { shiftKey: true })).toBe('agent.toggleView');
    expect(mac('KeyY', { shiftKey: true })).toBe('inbox.allowOnce');
    expect(mac('KeyY', { shiftKey: true, altKey: true })).toBe('inbox.allowAlways');
    expect(mac('KeyD', { altKey: true })).toBe('worktree.diff');
    expect(mac('KeyK', { altKey: true })).toBe('keys.terminalFirst');
    expect(mac('Period')).toBe('agent.interrupt');
    expect(lin('Backspace')).toBe('agent.remove');
    expect(mac('Backspace', { shiftKey: true })).toBe('agent.remove');
  });

  it('never binds a protected terminal key, except the documented exceptions', () => {
    for (const platform of PLATFORMS) {
      for (const c of commandsFor(platform, true)) {
        const spec = c.keys[platform];
        if (PROTECTED_EXCEPTIONS[platform].includes(spec)) continue;
        expect(isProtectedKey(platform, c.binding), `${c.id} ${spec}`).toBe(false);
      }
    }
    expect(PROTECTED_EXCEPTIONS.linux).toEqual(['Ctrl+PageUp', 'Ctrl+PageDown']);
    expect(commandsFor('linux', false).map((c) => c.keys.linux)).toEqual(
      expect.arrayContaining([...PROTECTED_EXCEPTIONS.linux]),
    );
  });

  it.each([
    ['linux', 'Ctrl+C'],
    ['linux', 'Ctrl+K'],
    ['linux', 'Ctrl+1'],
    ['linux', 'Ctrl+['],
    ['linux', 'Ctrl+\\'],
    ['linux', 'Ctrl+Space'],
    ['linux', 'Alt+B'],
    ['linux', 'Alt+Shift+F'],
    ['linux', 'Ctrl+Alt+T'],
    ['linux', 'Ctrl+Shift+C'],
    ['linux', 'Ctrl+Shift+V'],
    ['linux', 'Escape'],
    ['linux', 'Tab'],
    ['linux', 'Shift+Tab'],
    ['linux', 'F5'],
    ['linux', 'ArrowLeft'],
    ['linux', 'Ctrl+ArrowLeft'],
    ['linux', 'Alt+ArrowRight'],
    ['linux', 'Home'],
    ['linux', 'PageUp'],
    ['mac', 'Ctrl+C'],
    ['mac', 'Ctrl+Shift+T'],
    ['mac', 'Alt+B'],
    ['mac', 'Ctrl+Alt+Shift+D'],
    ['mac', 'Escape'],
    ['mac', 'Tab'],
    ['mac', 'F5'],
    ['mac', 'ArrowLeft'],
  ] as const)('protects %s %s', (platform, spec) => {
    expect(isProtectedKey(platform, parseBinding(spec))).toBe(true);
  });

  it.each([
    ['linux', 'Ctrl+Shift+K'],
    ['linux', 'Ctrl+Alt+Shift+K'],
    ['linux', 'Ctrl+Shift+1'],
    ['linux', 'Ctrl+Alt+Shift+W'],
    ['mac', 'Cmd+K'],
    ['mac', 'Cmd+Alt+K'],
    ['mac', 'Cmd+Shift+['],
  ] as const)('leaves %s %s to the app', (platform, spec) => {
    expect(isProtectedKey(platform, parseBinding(spec))).toBe(false);
  });

  it('in terminal-keys-first mode only the palette and the mode toggle fire over a terminal', () => {
    const L = { ctrlKey: true, shiftKey: true, altKey: false, metaKey: false };
    const mode = { terminalFirst: true, terminalFocused: true };
    const onTerminal = { ...mode, terminalFocused: true };
    const elsewhere = { terminalFirst: true, terminalFocused: false };
    for (const c of commandsFor('linux', true)) {
      const b = c.binding;
      const e = {
        ctrlKey: b.ctrl,
        shiftKey: b.shift,
        altKey: b.alt,
        metaKey: b.meta,
        code: b.code,
      };
      const got = commandForEvent('linux', true, e, onTerminal);
      expect(got).toBe(TERMINAL_FIRST_COMMANDS.includes(c.id) ? c.id : null);
      expect(commandForEvent('linux', true, e, elsewhere)).toBe(c.id);
      expect(
        commandForEvent('linux', true, e, { terminalFirst: false, terminalFocused: true }),
      ).toBe(c.id);
    }
    expect(TERMINAL_FIRST_COMMANDS).toEqual(['palette.toggle', 'keys.terminalFirst']);
    expect(commandForEvent('linux', false, { ...L, code: 'KeyK' }, onTerminal)).toBe(
      'palette.toggle',
    );
  });

  it('parses bindings', () => {
    expect(parseBinding('Ctrl+Shift+]')).toEqual({
      ctrl: true,
      shift: true,
      alt: false,
      meta: false,
      code: 'BracketRight',
    });
    expect(parseBinding('Cmd+T').code).toBe('KeyT');
    expect(() => parseBinding('Hyper+T')).toThrow();
    expect(() => parseBinding('Ctrl+')).toThrow();
  });

  it('matches key events by physical key and exact modifiers', () => {
    const ev = { ctrlKey: true, shiftKey: true, altKey: false, metaKey: false, code: 'KeyT' };
    expect(commandForEvent('linux', false, ev)).toBe('tab.new');
    expect(commandForEvent('linux', false, { ...ev, shiftKey: false })).toBeNull();
    expect(commandForEvent('mac', false, ev)).toBeNull();
    expect(
      commandForEvent('mac', false, { ...ev, ctrlKey: false, shiftKey: false, metaKey: true }),
    ).toBe('tab.new');
  });

  it('hides dev-only commands outside development', () => {
    const dev = { ctrlKey: true, shiftKey: true, altKey: false, metaKey: false, code: 'KeyI' };
    expect(commandForEvent('linux', true, dev)).toBe('window.toggleDevTools');
    expect(commandForEvent('linux', false, dev)).toBeNull();
  });

  it('formats keys per platform', () => {
    expect(formatKeys('Cmd+Shift+D', 'mac')).toEqual(['⌘', '⇧', 'D']);
    expect(formatKeys('Ctrl+Shift+D', 'linux')).toEqual(['Ctrl', 'Shift', 'D']);
    expect(detectPlatform('Mozilla/5.0 (Macintosh; Intel Mac OS X 14_0)')).toBe('mac');
    expect(detectPlatform('Mozilla/5.0 (X11; Linux x86_64)')).toBe('linux');
  });
});
