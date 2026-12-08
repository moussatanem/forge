import { ErrorCode, METHODS } from '@forge/protocol';
import type { WebContents } from 'electron';
import { describe, expect, it, vi } from 'vitest';
import { IpcChannel } from '../../shared/bridge';
import { DaemonRpcError } from './client';
import {
  ChannelTracker,
  handleRpc,
  isRendererMethod,
  isTrustedSender,
  isValidWrite,
  registerIpc,
  trustedUrlMatcher,
  type RpcBackend,
  type SenderInfo,
} from './ipc';

const INDEX = 'file:///opt/forge/resources/app/out/renderer/index.html';
const prodUrl = trustedUrlMatcher(undefined, INDEX);
const app: SenderInfo = { frameUrl: `${INDEX}#e2e`, isTopFrame: true, isAppWindow: true };

function backend(result: unknown = null): { b: RpcBackend; calls: unknown[][] } {
  const calls: unknown[][] = [];
  const b: RpcBackend = {
    request: (method, params) => {
      calls.push([method, params]);
      return Promise.resolve(result as never);
    },
  };
  return { b, calls };
}

describe('renderer method allowlist', () => {
  it('allows every generated method except the handshake', () => {
    for (const m of METHODS) expect(isRendererMethod(m)).toBe(m !== 'system.hello');
  });

  it('rejects unknown or malformed method names', () => {
    for (const m of ['session.destroy', 'system', '', 'constructor', '__proto__', 42, null, {}]) {
      expect(isRendererMethod(m)).toBe(false);
    }
  });
});

describe('handleRpc', () => {
  it('rejects methods outside the allowlist without calling the daemon', async () => {
    const { b, calls } = backend();
    for (const m of ['fs.read', 'system.hello', 7]) {
      const out = await handleRpc(b, app, prodUrl, m, {});
      expect(out).toMatchObject({ ok: false, error: { code: ErrorCode.MethodNotFound } });
    }
    expect(calls).toEqual([]);
  });

  it('rejects untrusted senders', async () => {
    const { b, calls } = backend();
    const senders: SenderInfo[] = [
      { ...app, isAppWindow: false },
      { ...app, isTopFrame: false },
      { ...app, frameUrl: null },
      { ...app, frameUrl: 'https://evil.example/index.html' },
      { ...app, frameUrl: 'file:///tmp/other.html' },
    ];
    for (const s of senders) {
      const out = await handleRpc(b, s, prodUrl, 'session.list', {});
      expect(out).toMatchObject({ ok: false, error: { code: ErrorCode.Unauthorized } });
    }
    expect(calls).toEqual([]);
  });

  it('forwards allowed calls and wraps results and errors', async () => {
    const ok = backend([{ id: 'a' }]);
    expect(await handleRpc(ok.b, app, prodUrl, 'session.list', {})).toEqual({
      ok: true,
      result: [{ id: 'a' }],
    });
    expect(ok.calls).toEqual([['session.list', {}]]);

    const failing: RpcBackend = {
      request: () => Promise.reject(new DaemonRpcError(ErrorCode.SessionNotFound, 'gone')),
    };
    expect(await handleRpc(failing, app, prodUrl, 'session.attach', { id: 'x' })).toEqual({
      ok: false,
      error: { code: ErrorCode.SessionNotFound, message: 'gone' },
    });
  });
});

describe('trusted URLs', () => {
  it('accepts only the dev server origin in dev', () => {
    const dev = trustedUrlMatcher('http://localhost:5173/', INDEX);
    expect(dev('http://localhost:5173/index.html')).toBe(true);
    expect(dev('http://localhost:5174/')).toBe(false);
    expect(dev(INDEX)).toBe(false);
  });

  it('accepts only the bundled index.html in production', () => {
    expect(prodUrl(INDEX)).toBe(true);
    expect(prodUrl('http://localhost:5173/')).toBe(false);
    expect(prodUrl('not a url')).toBe(false);
    expect(isTrustedSender(app, prodUrl)).toBe(true);
  });
});

describe('writes', () => {
  it('validates channel and payload', () => {
    expect(isValidWrite(1, 'ls')).toBe(true);
    expect(isValidWrite(1, new Uint8Array([1]))).toBe(true);
    expect(isValidWrite(0, 'x')).toBe(false);
    expect(isValidWrite(1.5, 'x')).toBe(false);
    expect(isValidWrite(2 ** 32, 'x')).toBe(false);
    expect(isValidWrite('1', 'x')).toBe(false);
    expect(isValidWrite(1, 42)).toBe(false);
  });
});

const READY_1 = { status: 'ready', epoch: 1 } as const;

describe('ChannelTracker', () => {
  it('tracks channels per renderer', () => {
    const t = new ChannelTracker();
    t.setConnection(READY_1);
    t.add(1, 10, 1);
    t.add(1, 11, 1);
    t.add(2, 20, 1);
    t.remove(1, 11);
    expect(t.has(1, 10)).toBe(true);
    expect(t.has(1, 11)).toBe(false);
    expect(t.has(2, 10)).toBe(false);
    expect(t.take(1)).toEqual([10]);
    expect(t.take(1)).toEqual([]);
  });

  it('forgets a channel the daemon detached, whoever owns it', () => {
    const t = new ChannelTracker();
    t.setConnection(READY_1);
    t.add(1, 10, 1);
    t.add(1, 11, 1);
    t.add(2, 20, 1);
    t.forget(11);
    t.forget(20);
    t.forget(99);
    expect(t.take(1)).toEqual([10]);
    expect(t.take(2)).toEqual([]);
  });

  it('keeps channels of the current connection epoch only', () => {
    const t = new ChannelTracker();
    // No ready connection yet: nothing can be recorded.
    t.add(1, 1, t.epoch);
    expect(t.has(1, 1)).toBe(false);

    t.setConnection(READY_1);
    t.add(1, 1, t.epoch);
    // Same epoch again (e.g. a repeated state event) keeps the channels.
    t.setConnection(READY_1);
    expect(t.has(1, 1)).toBe(true);

    t.setConnection({ status: 'lost', epoch: 1 });
    expect(t.has(1, 1)).toBe(false);
    t.setConnection({ status: 'ready', epoch: 2 });
    expect(t.has(1, 1)).toBe(false);
    // An attach that started on epoch 1 and finished on epoch 2 is not recorded.
    t.add(1, 1, 1);
    expect(t.has(1, 1)).toBe(false);
    t.add(1, 1, 2);
    expect(t.has(1, 1)).toBe(true);
  });
});

describe('registerIpc writes', () => {
  function harness(): {
    tracker: ChannelTracker;
    write: ReturnType<typeof vi.fn>;
    rpc: (sender: object, method: string, params: unknown) => Promise<unknown>;
    send: (sender: object, channel: number, data: string) => void;
    contents: object;
    nextChannel: { value: number };
  } {
    const handlers = new Map<string, (...args: unknown[]) => unknown>();
    const ipcMain = {
      handle: (name: string, fn: (...args: unknown[]) => unknown) => handlers.set(name, fn),
      on: (name: string, fn: (...args: unknown[]) => unknown) => handlers.set(name, fn),
    };
    const contents = { id: 7 };
    const nextChannel = { value: 1 };
    const write = vi.fn();
    const tracker = new ChannelTracker();
    registerIpc({
      ipcMain: ipcMain as unknown as Electron.IpcMain,
      backend: {
        request: (method) =>
          Promise.resolve(
            (method === 'session.attach'
              ? { channel: nextChannel.value++, size: { cols: 80, rows: 24 } }
              : null) as never,
          ),
        write,
      },
      isTrustedUrl: prodUrl,
      appContents: () => contents as unknown as WebContents,
      getConnection: () => null,
      isDev: false,
      tracker,
    });
    const event = (sender: object): object => ({
      sender,
      senderFrame: { url: INDEX, parent: null },
    });
    return {
      tracker,
      write,
      contents,
      nextChannel,
      rpc: (sender, method, params) =>
        Promise.resolve(handlers.get(IpcChannel.Rpc)?.(event(sender), method, params)),
      send: (sender, channel, data) => {
        handlers.get(IpcChannel.Write)?.(event(sender), channel, data);
      },
    };
  }

  it('forwards writes only to channels the renderer attached on this connection', async () => {
    const h = harness();
    h.tracker.setConnection(READY_1);
    // Not attached yet: dropped.
    h.send(h.contents, 1, 'early');
    expect(h.write).not.toHaveBeenCalled();

    await h.rpc(h.contents, 'session.attach', { id: 's1' });
    h.send(h.contents, 1, 'ls');
    h.send(h.contents, 2, 'other');
    expect(h.write.mock.calls).toEqual([[1, 'ls']]);

    // Reconnected: channel numbers restart, the old channel 1 is someone else's now.
    h.tracker.setConnection({ status: 'lost', epoch: 1 });
    h.tracker.setConnection({ status: 'ready', epoch: 2 });
    h.send(h.contents, 1, 'stale');
    expect(h.write).toHaveBeenCalledTimes(1);

    h.nextChannel.value = 1;
    await h.rpc(h.contents, 'session.attach', { id: 's1' });
    h.send(h.contents, 1, 'fresh');
    expect(h.write.mock.calls.at(-1)).toEqual([1, 'fresh']);

    // Detached: dropped again.
    await h.rpc(h.contents, 'session.detach', { channel: 1 });
    h.send(h.contents, 1, 'late');
    expect(h.write).toHaveBeenCalledTimes(2);
  });

  it('drops writes from other senders', async () => {
    const h = harness();
    h.tracker.setConnection(READY_1);
    await h.rpc(h.contents, 'session.attach', { id: 's1' });
    h.send({ id: 7 }, 1, 'x');
    expect(h.write).not.toHaveBeenCalled();
  });
});
