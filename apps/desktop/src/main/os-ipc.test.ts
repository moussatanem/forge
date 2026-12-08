import {
  mkdirSync,
  mkdtempSync,
  readdirSync,
  realpathSync,
  rmSync,
  statSync,
  symlinkSync,
  utimesSync,
  writeFileSync,
} from 'node:fs';
import { tmpdir } from 'node:os';
import { basename, dirname, join } from 'node:path';
import type { BrowserWindow } from 'electron';
import { afterEach, describe, expect, it, vi, type Mock } from 'vitest';
import { IpcChannel } from '../shared/bridge';
import {
  createScratchDir,
  MAX_SCRATCH_DIRS,
  NOTE_BODY_MAX,
  NOTE_TITLE_MAX,
  pickerDefaultPath,
  pruneScratchDirs,
  registerOsIpc,
  sanitizeNote,
  SCRATCH_PREFIX,
  type OsIpcDeps,
} from './os-ipc';

const temps: string[] = [];
afterEach(() => {
  for (const t of temps.splice(0)) rmSync(t, { recursive: true, force: true });
});

describe('os ipc validation', () => {
  it('sanitizes notifications', () => {
    expect(sanitizeNote({ title: 'Approval needed', body: 'Demo: run make test' })).toEqual({
      title: 'Approval needed',
      body: 'Demo: run make test',
    });
    expect(sanitizeNote({ title: 'a\u0007b\nc', body: '' })).toEqual({ title: 'a b c', body: '' });
    const long = sanitizeNote({ title: 't'.repeat(500), body: 'b'.repeat(5000) });
    expect(long?.title).toHaveLength(NOTE_TITLE_MAX);
    expect(long?.body).toHaveLength(NOTE_BODY_MAX);
    for (const bad of [null, 'x', { title: 1, body: '' }, { title: '  ', body: 'x' }, {}]) {
      expect(sanitizeNote(bad)).toBeNull();
    }
  });

  it('accepts only absolute picker start paths', () => {
    expect(pickerDefaultPath('/home/me/project')).toBe('/home/me/project');
    for (const bad of ['relative/dir', '', 42, null, '/a\0b', `/${'x'.repeat(5000)}`]) {
      expect(pickerDefaultPath(bad)).toBeUndefined();
    }
  });

  it('creates fresh scratch directories under the base', async () => {
    const base = mkdtempSync(join(tmpdir(), 'forge-os-ipc-'));
    temps.push(base);
    const a = await createScratchDir(base);
    const b = await createScratchDir(base);
    expect(a).not.toBe(b);
    expect(basename(a).startsWith(SCRATCH_PREFIX)).toBe(true);
    expect(statSync(a).isDirectory()).toBe(true);
    expect(readdirSync(a)).toEqual([]);
    expect(dirname(a)).toBe(realpathSync(base));
  });

  it('prunes only old, empty scratch directories', async () => {
    const base = mkdtempSync(join(tmpdir(), 'forge-os-ipc-'));
    temps.push(base);
    const old = new Date(Date.now() - 48 * 3600 * 1000);
    const mk = (name: string, file?: string): string => {
      const p = join(base, name);
      mkdirSync(p);
      if (file !== undefined) writeFileSync(join(p, file), 'x');
      utimesSync(p, old, old);
      return p;
    };
    mk(`${SCRATCH_PREFIX}empty`);
    mk(`${SCRATCH_PREFIX}used`, 'DEMO.md');
    mk('other-empty');
    const fresh = join(base, `${SCRATCH_PREFIX}fresh`);
    mkdirSync(fresh);
    const target = mk('target');
    symlinkSync(target, join(base, `${SCRATCH_PREFIX}link`));
    expect(await pruneScratchDirs(base)).toBe(1);
    expect(readdirSync(base).sort()).toEqual(
      [
        `${SCRATCH_PREFIX}fresh`,
        `${SCRATCH_PREFIX}link`,
        `${SCRATCH_PREFIX}used`,
        'other-empty',
        'target',
      ].sort(),
    );
    expect(await pruneScratchDirs(join(base, 'missing'))).toBe(0);
  });
});

type Handler = (event: unknown, ...args: unknown[]) => unknown;

interface Setup {
  call(ch: string, ...args: unknown[]): unknown;
  showOpenDialog: Mock;
  showNotification: Mock;
  show: Mock;
  focus: Mock;
  win: BrowserWindow;
  base: string;
}

function setup(
  over: Partial<OsIpcDeps> & { trustedSender?: boolean; winFocused?: boolean } = {},
): Setup {
  const handlers = new Map<string, Handler>();
  const show = vi.fn();
  const focus = vi.fn();
  const win = {
    isFocused: () => over.winFocused ?? false,
    isDestroyed: () => false,
    isMinimized: () => false,
    restore: vi.fn(),
    show,
    focus,
  } as unknown as BrowserWindow;
  const showOpenDialog = vi.fn(() =>
    Promise.resolve({ canceled: false, filePaths: ['/picked/dir'] }),
  );
  const showNotification = vi.fn();
  const base = mkdtempSync(join(tmpdir(), 'forge-os-ipc-'));
  temps.push(base);
  registerOsIpc({
    ipcMain: {
      handle: (ch: string, fn: Handler) => handlers.set(ch, fn),
      on: (ch: string, fn: Handler) => handlers.set(ch, fn),
    } as unknown as OsIpcDeps['ipcMain'],
    trusted: () => over.trustedSender ?? true,
    window: () => win,
    headless: over.headless ?? false,
    showOpenDialog,
    showNotification,
    scratchBase: base,
  });
  const call = (ch: string, ...args: unknown[]): unknown => handlers.get(ch)?.({}, ...args);
  return { call, showOpenDialog, showNotification, show, focus, win, base };
}

describe('registerOsIpc', () => {
  it('opens the folder picker for the app window only', async () => {
    const ok = setup();
    expect(await ok.call(IpcChannel.PickDirectory, '/start')).toBe('/picked/dir');
    expect(ok.showOpenDialog).toHaveBeenCalledWith(ok.win, {
      title: 'Choose a folder',
      properties: ['openDirectory', 'createDirectory'],
      defaultPath: '/start',
    });
    const untrusted = setup({ trustedSender: false });
    expect(await untrusted.call(IpcChannel.PickDirectory)).toBeNull();
    expect(untrusted.showOpenDialog).not.toHaveBeenCalled();
  });

  it('never opens a dialog or a notification when headless', async () => {
    const h = setup({ headless: true });
    expect(await h.call(IpcChannel.PickDirectory)).toBeNull();
    h.call(IpcChannel.Notify, { title: 'x', body: 'y' });
    expect(h.showOpenDialog).not.toHaveBeenCalled();
    expect(h.showNotification).not.toHaveBeenCalled();
  });

  it('notifies only while the window is unfocused, and focuses it on click', () => {
    const focused = setup({ winFocused: true });
    focused.call(IpcChannel.Notify, { title: 'x', body: 'y' });
    expect(focused.showNotification).not.toHaveBeenCalled();

    const away = setup();
    away.call(IpcChannel.Notify, { title: 'Approval needed', body: 'Demo: make test' });
    away.call(IpcChannel.Notify, 'garbage');
    expect(away.showNotification).toHaveBeenCalledTimes(1);
    const onClick = away.showNotification.mock.calls[0]?.[1] as () => void;
    onClick();
    expect(away.show).toHaveBeenCalled();
    expect(away.focus).toHaveBeenCalled();

    const untrusted = setup({ trustedSender: false });
    untrusted.call(IpcChannel.Notify, { title: 'x', body: 'y' });
    expect(untrusted.showNotification).not.toHaveBeenCalled();
  });

  it('creates scratch dirs for trusted senders only', async () => {
    const ok = setup();
    const dir = (await ok.call(IpcChannel.CreateScratchDir)) as string;
    expect(dirname(dir)).toBe(realpathSync(ok.base));
    const bad = setup({ trustedSender: false });
    await expect(bad.call(IpcChannel.CreateScratchDir)).rejects.toThrow('untrusted');
  });

  it('caps the scratch dirs handed out in one run', async () => {
    const s = setup();
    for (let i = 0; i < MAX_SCRATCH_DIRS; i++) await s.call(IpcChannel.CreateScratchDir);
    await expect(s.call(IpcChannel.CreateScratchDir)).rejects.toThrow('too many');
    expect(readdirSync(s.base)).toHaveLength(MAX_SCRATCH_DIRS);
  });
});
