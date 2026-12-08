// OS integration offered to the renderer: folder picker, scratch directory for the Demo agent and
// desktop notifications. Same rules as the daemon bridge (D-025): fixed channels, sender check,
// argument validation; nothing here touches daemon state.
import { lstat, mkdtemp, readdir, realpath, rmdir } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { isAbsolute, join } from 'node:path';
import type { BrowserWindow, IpcMainEvent, IpcMainInvokeEvent } from 'electron';
import { IpcChannel, type DesktopNote } from '../shared/bridge';

export const NOTE_TITLE_MAX = 120;
export const NOTE_BODY_MAX = 400;
export const SCRATCH_PREFIX = 'forge-demo-';
/** Most scratch folders one app run hands out (one per Demo agent at most; MAX_AGENTS is 64). */
export const MAX_SCRATCH_DIRS = 64;
/** Empty scratch folders older than this are removed at startup. */
export const SCRATCH_PRUNE_AGE_MS = 24 * 60 * 60 * 1000;

function clip(s: string, max: number): string {
  // Control characters have no business in a notification.
  // eslint-disable-next-line no-control-regex
  const clean = s.replace(/[\u0000-\u001f\u007f]+/g, ' ').trim();
  return clean.length > max ? `${clean.slice(0, max - 1)}…` : clean;
}

/** Validates and clips a notification request. Null when malformed or empty. */
export function sanitizeNote(v: unknown): DesktopNote | null {
  if (typeof v !== 'object' || v === null) return null;
  const { title, body } = v as Record<string, unknown>;
  if (typeof title !== 'string' || typeof body !== 'string') return null;
  const t = clip(title, NOTE_TITLE_MAX);
  if (t === '') return null;
  return { title: t, body: clip(body, NOTE_BODY_MAX) };
}

/** A usable `defaultPath` for the folder picker: an absolute path of sane length, else undefined. */
export function pickerDefaultPath(v: unknown): string | undefined {
  if (typeof v !== 'string' || v.length === 0 || v.length > 4096 || v.includes('\0')) {
    return undefined;
  }
  return isAbsolute(v) ? v : undefined;
}

/** Creates a fresh empty directory under `base` (resolved, so macOS /var vs /private/var agree). */
export async function createScratchDir(base: string = tmpdir()): Promise<string> {
  return mkdtemp(join(await realpath(base), SCRATCH_PREFIX));
}

/**
 * Removes leftover scratch folders under `base` that are still empty and older than `maxAgeMs`
 * (never used, or a previous Demo agent never wrote anything). Only `rmdir` is used, so a folder
 * with any content, a symlink or a fresh folder an agent may be about to use is never touched.
 * Returns how many were removed; errors are ignored (best effort).
 */
export async function pruneScratchDirs(
  base: string = tmpdir(),
  now: number = Date.now(),
  maxAgeMs: number = SCRATCH_PRUNE_AGE_MS,
): Promise<number> {
  let names: string[];
  try {
    names = await readdir(base);
  } catch {
    return 0;
  }
  let removed = 0;
  for (const name of names) {
    if (!name.startsWith(SCRATCH_PREFIX)) continue;
    const path = join(base, name);
    try {
      const st = await lstat(path);
      if (!st.isDirectory() || now - st.mtimeMs < maxAgeMs) continue;
      await rmdir(path); // fails (ENOTEMPTY) unless empty
      removed += 1;
    } catch {
      // Not empty, gone, or not ours to remove.
    }
  }
  return removed;
}

/** What the OS handlers need from Electron (injectable for tests). */
export interface OsIpcDeps {
  readonly ipcMain: Pick<Electron.IpcMain, 'handle' | 'on'>;
  readonly trusted: (e: IpcMainEvent | IpcMainInvokeEvent) => boolean;
  readonly window: () => BrowserWindow | null;
  /** Headless / e2e: never open a dialog or a notification. */
  readonly headless: boolean;
  readonly showOpenDialog: (
    win: BrowserWindow,
    opts: Electron.OpenDialogOptions,
  ) => Promise<Electron.OpenDialogReturnValue>;
  /** Shows a notification; `onClick` brings the window forward. */
  readonly showNotification: (note: DesktopNote, onClick: () => void) => void;
  readonly scratchBase?: string;
}

export function registerOsIpc(deps: OsIpcDeps): void {
  const { ipcMain, trusted } = deps;

  ipcMain.handle(IpcChannel.PickDirectory, async (event, defaultPath: unknown) => {
    const win = deps.window();
    if (!trusted(event) || deps.headless || win === null) return null;
    const start = pickerDefaultPath(defaultPath);
    const res = await deps.showOpenDialog(win, {
      title: 'Choose a folder',
      properties: ['openDirectory', 'createDirectory'],
      ...(start !== undefined ? { defaultPath: start } : {}),
    });
    return res.canceled ? null : (res.filePaths[0] ?? null);
  });

  let scratchCount = 0;
  ipcMain.handle(IpcChannel.CreateScratchDir, async (event) => {
    if (!trusted(event)) throw new Error('untrusted sender');
    if (scratchCount >= MAX_SCRATCH_DIRS) {
      throw new Error(`too many scratch folders this session (max ${String(MAX_SCRATCH_DIRS)})`);
    }
    scratchCount += 1;
    return createScratchDir(deps.scratchBase);
  });

  ipcMain.on(IpcChannel.Notify, (event, note: unknown) => {
    const win = deps.window();
    if (!trusted(event) || deps.headless || win === null || win.isFocused()) return;
    const clean = sanitizeNote(note);
    if (clean === null) return;
    deps.showNotification(clean, () => {
      if (win.isDestroyed()) return;
      if (win.isMinimized()) win.restore();
      win.show();
      win.focus();
    });
  });
}
