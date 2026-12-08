import type { ITheme } from '@xterm/xterm';

/** Quiet dark palette; ANSI colors tuned for legibility on the app background. */
export const TERMINAL_THEME: ITheme = {
  background: '#0d0f12',
  foreground: '#d4d7dc',
  cursor: '#d4d7dc',
  cursorAccent: '#0d0f12',
  selectionBackground: '#2c3542',
  selectionInactiveBackground: '#232a34',
  black: '#1b1f24',
  red: '#e06c75',
  green: '#98c379',
  yellow: '#d8b26e',
  blue: '#6fa8dc',
  magenta: '#c49ad6',
  cyan: '#62b8c1',
  white: '#c9ccd1',
  brightBlack: '#5c6370',
  brightRed: '#ef8a92',
  brightGreen: '#b1d698',
  brightYellow: '#e8c88f',
  brightBlue: '#8fbfeb',
  brightMagenta: '#d6b3e4',
  brightCyan: '#86ced6',
  brightWhite: '#f0f2f4',
};

export const TERMINAL_FONT =
  "'JetBrains Mono', 'Fira Code', 'Cascadia Code', 'SF Mono', Menlo, 'DejaVu Sans Mono', monospace";
