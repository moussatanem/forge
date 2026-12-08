import { describe, expect, it } from 'vitest';
import {
  bindingId,
  commandForEvent,
  commandsFor,
  detectPlatform,
  formatKeys,
  KEYMAP,
  parseBinding,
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

  it('binds the view, agent and inbox commands on both platforms', () => {
    const ev = { ctrlKey: true, shiftKey: true, altKey: false, metaKey: false };
    expect(commandForEvent('linux', false, { ...ev, code: 'Digit1' })).toBe('view.terminals');
    expect(commandForEvent('linux', false, { ...ev, code: 'Digit2' })).toBe('view.agents');
    expect(commandForEvent('linux', false, { ...ev, code: 'Digit3' })).toBe('view.inbox');
    expect(commandForEvent('linux', false, { ...ev, code: 'KeyN' })).toBe('agent.new');
    const mac = { ctrlKey: false, shiftKey: false, altKey: false, metaKey: true };
    expect(commandForEvent('mac', false, { ...mac, code: 'Digit2' })).toBe('view.agents');
    expect(commandForEvent('mac', false, { ...mac, code: 'Period' })).toBe('agent.interrupt');
    expect(
      commandForEvent('mac', false, { ...mac, shiftKey: true, altKey: true, code: 'KeyY' }),
    ).toBe('inbox.allowAlways');
  });

  it('binds the agent view toggle and remove on both platforms', () => {
    const linux = { ctrlKey: true, shiftKey: true, altKey: false, metaKey: false };
    const mac = { ctrlKey: false, shiftKey: true, altKey: false, metaKey: true };
    expect(commandForEvent('linux', false, { ...linux, code: 'KeyJ' })).toBe('agent.toggleView');
    expect(commandForEvent('mac', false, { ...mac, code: 'KeyJ' })).toBe('agent.toggleView');
    expect(commandForEvent('linux', false, { ...linux, code: 'Backspace' })).toBe('agent.remove');
    expect(commandForEvent('mac', false, { ...mac, code: 'Backspace' })).toBe('agent.remove');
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
