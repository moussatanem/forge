import { ErrorCode, PROTOCOL_VERSION, type Event } from '@forge/protocol';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import type { ConnectionState } from '../../shared/bridge';
import { DaemonClient, DaemonLaunchError, DaemonRpcError, LocalErrorCode } from './client';
import {
  daemonResponder,
  FakeTransport,
  type Reply,
  type SentRequest,
} from './testing/fake-transport';

function setup(
  respond: (req: SentRequest) => Reply = daemonResponder(),
  opts: { requestTimeoutMs?: number } = {},
): { client: DaemonClient; transports: FakeTransport[]; states: ConnectionState[] } {
  const transports: FakeTransport[] = [];
  const client = new DaemonClient({
    connect: () => {
      const t = new FakeTransport(respond);
      transports.push(t);
      return Promise.resolve({ transport: t, token: 'secret' });
    },
    client: { name: 'test', version: '0' },
    backoffInitialMs: 100,
    backoffMaxMs: 400,
    ...opts,
  });
  const states: ConnectionState[] = [];
  client.onState((s) => states.push(s));
  return { client, transports, states };
}

async function settle(ms = 0): Promise<void> {
  await vi.advanceTimersByTimeAsync(ms);
}

describe('DaemonClient', () => {
  beforeEach(() => {
    vi.useFakeTimers();
  });
  afterEach(() => {
    vi.useRealTimers();
  });

  it('performs the handshake, subscribes and becomes ready', async () => {
    const { client, transports, states } = setup();
    client.start();
    await settle();
    const t = transports[0];
    expect(t?.requests.map((r) => r.method)).toEqual(['system.hello', 'subscribe']);
    expect(t?.requests[0]?.params).toEqual({
      protocolVersion: PROTOCOL_VERSION,
      client: { name: 'test', version: '0' },
      token: 'secret',
    });
    expect(t?.requests[1]?.params).toEqual({ topics: ['sessions', 'agents', 'inbox', 'workspace', 'recorder'] });
    expect(client.state).toEqual({ status: 'ready', daemonVersion: '9.9.9', epoch: 1 });
    expect(states.map((s) => s.status)).toEqual(['connecting', 'ready']);
    client.stop();
  });

  it('matches replies to requests by id, whatever order they arrive in', async () => {
    // agent.* replies are not answered in order: hold them and answer the last one first.
    const { client, transports } = setup(
      daemonResponder((req) => (req.method.startsWith('agent.') ? undefined : { result: null })),
    );
    client.start();
    await settle();
    const t = transports[0];
    const harnesses = client.request('agent.harnesses', {});
    const create = client.request('agent.create', {
      harnessId: 'demo',
      location: { kind: 'dir', path: '/tmp/x' },
    });
    const remove = client.request('agent.remove', { id: 'a1' });
    const sent = (t?.requests ?? []).filter((r) => r.method.startsWith('agent.'));
    expect(sent.map((r) => r.method)).toEqual(['agent.harnesses', 'agent.create', 'agent.remove']);
    const reply = (method: string, result: unknown): void => {
      const req = sent.find((r) => r.method === method);
      t?.push({ jsonrpc: '2.0', id: req?.id, result });
    };
    reply('agent.remove', null);
    reply('agent.create', { id: 'new' });
    reply('agent.harnesses', [{ id: 'demo' }]);
    await expect(remove).resolves.toBeNull();
    await expect(create).resolves.toEqual({ id: 'new' });
    await expect(harnesses).resolves.toEqual([{ id: 'demo' }]);
    client.stop();
  });

  it('reports an incompatible daemon and does not retry', async () => {
    const { client, transports } = setup((req) =>
      req.method === 'system.hello'
        ? { error: { code: ErrorCode.IncompatibleVersion, message: 'protocol version mismatch' } }
        : undefined,
    );
    client.start();
    await settle();
    expect(client.state.status).toBe('incompatible');
    await settle(10_000);
    expect(transports).toHaveLength(1);
    expect(transports[0]?.closed).toBe(true);
  });

  it('reconnects with backoff after the connection drops and bumps the epoch', async () => {
    const { client, transports, states } = setup();
    client.start();
    await settle();
    const pending = client.request('session.list', {});
    // Leave session.list unanswered: the drop must fail it.
    transports[0]?.drop('daemon restarted');
    await expect(pending).rejects.toMatchObject({ code: LocalErrorCode.ConnectionLost });
    expect(client.state.status).toBe('lost');
    await settle(99);
    expect(transports).toHaveLength(1);
    await settle(1);
    expect(transports).toHaveLength(2);
    expect(client.state).toMatchObject({ status: 'ready', epoch: 2 });
    expect(states.map((s) => s.status)).toEqual(['connecting', 'ready', 'lost', 'ready']);
    client.stop();
  });

  it('keeps retrying while the daemon cannot be launched', async () => {
    let attempts = 0;
    const client = new DaemonClient({
      connect: () => {
        attempts += 1;
        return Promise.reject(new DaemonLaunchError('forged not found'));
      },
      client: { name: 'test', version: '0' },
      backoffInitialMs: 100,
      backoffMaxMs: 200,
    });
    client.start();
    await settle();
    expect(client.state).toMatchObject({ status: 'failed', detail: 'forged not found' });
    await settle(100 + 200 + 200);
    expect(attempts).toBe(4);
    client.stop();
    await settle(1000);
    expect(attempts).toBe(4);
  });

  it('times out requests', async () => {
    const { client } = setup(
      daemonResponder(() => undefined),
      { requestTimeoutMs: 1000 },
    );
    client.start();
    await settle();
    const p = client.request('session.list', {});
    const assertion = expect(p).rejects.toMatchObject({ code: LocalErrorCode.Timeout });
    await settle(1000);
    await assertion;
    client.stop();
  });

  it('rejects requests while disconnected', async () => {
    const { client } = setup();
    await expect(client.request('session.list', {})).rejects.toBeInstanceOf(DaemonRpcError);
  });

  it('resolves results and maps daemon errors', async () => {
    const { client } = setup(
      daemonResponder((req) =>
        req.method === 'session.list'
          ? { result: [] }
          : { error: { code: ErrorCode.SessionNotFound, message: 'no such session' } },
      ),
    );
    client.start();
    await settle();
    await expect(client.request('session.list', {})).resolves.toEqual([]);
    await expect(client.request('session.attach', { id: 'x' })).rejects.toMatchObject({
      code: ErrorCode.SessionNotFound,
      message: 'no such session',
    });
    client.stop();
  });

  it('dispatches events', async () => {
    const { client, transports } = setup();
    const events: Event[] = [];
    client.onEvent((e) => events.push(e));
    client.start();
    await settle();
    transports[0]?.push({
      jsonrpc: '2.0',
      method: 'event',
      params: { kind: 'sessionExited', id: 's1', code: 3 },
    });
    transports[0]?.push({ jsonrpc: '2.0', method: 'somethingElse', params: {} });
    expect(events).toEqual([{ kind: 'sessionExited', id: 's1', code: 3 }]);
    client.stop();
  });

  it('batches output per channel', async () => {
    const { client, transports } = setup();
    const out: [number, string][] = [];
    client.onOutput((ch, d) => out.push([ch, new TextDecoder().decode(d)]));
    client.start();
    await settle();
    const t = transports[0];
    const enc = new TextEncoder();
    t?.output(1, enc.encode('ab'));
    t?.output(2, enc.encode('x'));
    t?.output(1, enc.encode('cd'));
    expect(out).toEqual([]);
    await settle(8);
    expect(out).toEqual([
      [1, 'abcd'],
      [2, 'x'],
    ]);
    client.stop();
  });

  it('flushes a full batch on the next macrotask, not synchronously', async () => {
    const transports: FakeTransport[] = [];
    const client = new DaemonClient({
      connect: () => {
        const t = new FakeTransport(daemonResponder());
        transports.push(t);
        return Promise.resolve({ transport: t, token: 't' });
      },
      client: { name: 'test', version: '0' },
      outputBatchMaxBytes: 4,
    });
    const sizes: number[] = [];
    client.onOutput((_ch, d) => sizes.push(d.length));
    client.start();
    await settle();
    transports[0]?.output(1, new Uint8Array(5));
    expect(sizes).toEqual([]);
    await settle(0);
    expect(sizes).toEqual([5]);
    client.stop();
  });

  it('sends input as binary frames on the channel', async () => {
    const { client, transports } = setup();
    client.start();
    await settle();
    client.write(7, 'ls\r');
    client.write(7, new Uint8Array([3]));
    expect(transports[0]?.inputs.map((i) => [i.channel, [...i.data]])).toEqual([
      [7, [108, 115, 13]],
      [7, [3]],
    ]);
    client.stop();
  });
});
