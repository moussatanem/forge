import type { JsonValue } from '@forge/protocol';
import { create } from 'zustand';
import { call } from '../daemon';
import { setTerminalFirst } from '../keymap';

const PREFS_KEY = 'prefs';

interface PrefsStore {
  /** With a terminal focused, only the palette and this toggle are intercepted (D-049). */
  readonly terminalFirst: boolean;
  setTerminalFirst(on: boolean): void;
  /** Applies a stored `ui.state` "prefs" document; unknown or malformed values are ignored. */
  hydrate(stored: unknown): void;
}

export const usePrefs = create<PrefsStore>()((set, get) => ({
  terminalFirst: false,
  setTerminalFirst: (terminalFirst) => {
    set({ terminalFirst });
    setTerminalFirst(terminalFirst);
    savePrefs(get().terminalFirst);
  },
  hydrate: (stored) => {
    const on =
      typeof stored === 'object' &&
      stored !== null &&
      (stored as { terminalFirst?: unknown }).terminalFirst === true;
    set({ terminalFirst: on });
    setTerminalFirst(on);
  },
}));

function savePrefs(terminalFirst: boolean): void {
  const value: JsonValue = { version: 1, terminalFirst };
  call('ui.state.set', { key: PREFS_KEY, value }).catch((err: unknown) => {
    console.error('cannot save prefs', err);
  });
}

/** Loads the persisted preferences; call once the daemon connection is ready. */
export async function loadPrefs(): Promise<void> {
  const stored = await call('ui.state.get', { key: PREFS_KEY }).catch(() => null);
  usePrefs.getState().hydrate(stored);
}
