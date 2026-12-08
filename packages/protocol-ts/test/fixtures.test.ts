// Decodes the golden fixtures in crates/forge-protocol/tests/fixtures (also checked by the
// Rust test suite) and compares them with typed literals. The literals are type-checked
// against the generated types by `pnpm typecheck`, so a shape change on either side fails.
import { readFileSync, readdirSync } from 'node:fs';
import { fileURLToPath } from 'node:url';
import { describe, expect, it } from 'vitest';

import {
  ErrorCode,
  EVENT_METHOD,
  FrameDecoder,
  FrameError,
  FrameKind,
  MAX_FRAME_LEN,
  METHODS,
  encodeFrame,
  type Event,
  type Frame,
  type MethodName,
  type MethodParams,
  type MethodResult,
  type RpcFailure,
  type RpcNotification,
  type SessionInfo,
} from '../src/index';

const FIXTURES = fileURLToPath(
  new URL('../../../crates/forge-protocol/tests/fixtures/', import.meta.url),
);

function load(name: string): unknown {
  return JSON.parse(readFileSync(`${FIXTURES}${name}.json`, 'utf8')) as unknown;
}

type Req<M extends MethodName> = {
  jsonrpc: '2.0';
  id: number | string;
  method: M;
  params: MethodParams<M>;
};
type Res<M extends MethodName> = { jsonrpc: '2.0'; id: number | string; result: MethodResult<M> };
type Pair<M extends MethodName> = { request: Req<M>; result: Res<M> };
type EventNote = Omit<RpcNotification, 'params'> & { method: typeof EVENT_METHOD; params: Event };

const SID = '01938a6e-7c4a-7d2b-9f10-3b5e8c2d4a11';
const SIZE = { cols: 120, rows: 32 };
const INFO: SessionInfo = {
  id: SID,
  title: 'zsh',
  cwd: '/home/user/project',
  size: SIZE,
  state: { kind: 'running' },
  pid: 4242,
  createdAtMs: 1765190400123.5,
};

function pair<M extends MethodName>(
  id: number | string,
  method: M,
  params: MethodParams<M>,
  result: MethodResult<M>,
): Pair<M> {
  return {
    request: { jsonrpc: '2.0', id, method, params },
    result: { jsonrpc: '2.0', id, result },
  };
}

const methods: { [M in MethodName]: Pair<M> } = {
  'system.hello': pair(
    1,
    'system.hello',
    {
      protocolVersion: 1,
      client: { name: 'forge-desktop', version: '0.0.0' },
      token: '5f0c3e9a7b2d4c6e8a1f3b5d7c9e0a2b4d6f8a0c2e4b6d8f0a1c3e5b7d9f1a3c',
    },
    {
      protocolVersion: 1,
      daemonVersion: '0.0.0',
      capabilities: ['session.binaryFrames', 'ui.state'],
    },
  ),
  'system.ping': pair(2, 'system.ping', {}, null),
  'session.create': pair(
    3,
    'session.create',
    {
      cwd: '/home/user/project',
      command: ['/bin/zsh', '-l'],
      env: { FORGE_DEMO: '1' },
      size: SIZE,
    },
    INFO,
  ),
  'session.list': pair(4, 'session.list', {}, [
    INFO,
    {
      id: '01938a6e-9e01-7aa0-8c55-0f2e6b7d9c22',
      title: 'cargo',
      size: { cols: 80, rows: 24 },
      state: { kind: 'exited', code: 0 },
      createdAtMs: 1765190300000,
    },
    {
      id: '01938a6f-0000-7000-8000-000000000003',
      title: 'sleep',
      size: { cols: 80, rows: 24 },
      state: { kind: 'exited', signal: 'SIGHUP' },
      createdAtMs: 1765190200000,
    },
    {
      id: '01938a6f-0000-7000-8000-000000000004',
      title: 'lost',
      size: { cols: 80, rows: 24 },
      state: { kind: 'ended' },
      createdAtMs: 1765190100000,
    },
  ]),
  'session.attach': pair(5, 'session.attach', { id: SID }, { channel: 1, size: SIZE }),
  'session.detach': pair(6, 'session.detach', { channel: 1 }, null),
  'session.resize': pair(7, 'session.resize', { id: SID, size: { cols: 100, rows: 40 } }, null),
  'session.write': pair(8, 'session.write', { id: SID, data: 'echo hi\n' }, null),
  'session.close': pair(9, 'session.close', { id: SID, force: false }, null),
  subscribe: pair(10, 'subscribe', { topics: ['sessions'] }, { topics: ['sessions'] }),
  unsubscribe: pair(11, 'unsubscribe', { topics: ['sessions'] }, { topics: [] }),
  'ui.state.get': pair(
    12,
    'ui.state.get',
    { key: 'layout' },
    { version: 1, tabs: [{ sessionId: SID }] },
  ),
  'ui.state.set': pair(
    'set-1',
    'ui.state.set',
    { key: 'layout', value: { version: 1, tabs: [] } },
    null,
  ),
};

function note(params: Event): EventNote {
  return { jsonrpc: '2.0', method: EVENT_METHOD, params };
}

const events: Record<string, EventNote> = {
  'event.sessionCreated': note({ kind: 'sessionCreated', info: INFO }),
  'event.sessionExited': note({ kind: 'sessionExited', id: SID, code: 130 }),
  'event.sessionClosed': note({ kind: 'sessionClosed', id: SID }),
  'event.sessionTitleChanged': note({ kind: 'sessionTitleChanged', id: SID, title: 'vim main.rs' }),
  'event.sessionCwdChanged': note({
    kind: 'sessionCwdChanged',
    id: SID,
    cwd: '/home/user/project/src',
  }),
  'event.sessionDetached': note({
    kind: 'sessionDetached',
    id: SID,
    channel: 2,
    reason: 'slowConsumer',
  }),
};

const errors: Record<string, RpcFailure> = {
  'error.parseError': {
    jsonrpc: '2.0',
    id: null,
    error: { code: ErrorCode.ParseError, message: 'expected value at line 1 column 1' },
  },
  'error.unauthorized': {
    jsonrpc: '2.0',
    id: 1,
    error: { code: ErrorCode.Unauthorized, message: 'invalid token' },
  },
  'error.incompatibleVersion': {
    jsonrpc: '2.0',
    id: 1,
    error: {
      code: ErrorCode.IncompatibleVersion,
      message: 'protocol version mismatch',
      data: { daemonProtocolVersion: 1, clientProtocolVersion: 2 },
    },
  },
  'error.sessionNotFound': {
    jsonrpc: '2.0',
    id: 5,
    error: {
      code: ErrorCode.SessionNotFound,
      message: 'no session 01938a6e-0000-7000-8000-000000000000',
    },
  },
};

const expected: Record<string, unknown> = { ...events, ...errors };
for (const m of METHODS) {
  expected[`${m}.request`] = methods[m].request;
  expected[`${m}.result`] = methods[m].result;
}

describe('golden fixtures', () => {
  it('cover every method in the allowlist', () => {
    expect(Object.keys(methods).sort()).toEqual([...METHODS].sort());
  });

  it('every fixture file has a typed expectation and vice versa', () => {
    const files = readdirSync(FIXTURES)
      .filter((f) => f.endsWith('.json'))
      .map((f) => f.slice(0, -'.json'.length))
      .filter((f) => f !== 'frames')
      .sort();
    expect(files).toEqual(Object.keys(expected).sort());
  });

  for (const [name, value] of Object.entries(expected)) {
    it(`decodes ${name}`, () => {
      expect(load(name)).toEqual(value);
    });
  }
});

type FrameVector = {
  name: string;
  kind: number;
  text?: string;
  channel?: number;
  dataHex?: string;
  hex: string;
};

function hex(s: string): Uint8Array {
  const out = new Uint8Array(s.length / 2);
  for (let i = 0; i < out.length; i++) out[i] = parseInt(s.slice(i * 2, i * 2 + 2), 16);
  return out;
}

function vectorFrame(v: FrameVector): Frame {
  if (v.kind === FrameKind.Rpc) return { kind: FrameKind.Rpc, text: v.text ?? '' };
  const kind = v.kind === FrameKind.PtyOutput ? FrameKind.PtyOutput : FrameKind.PtyInput;
  return { kind, channel: v.channel ?? 0, data: hex(v.dataHex ?? '') };
}

describe('frame codec', () => {
  const vectors = (load('frames') as { frames: FrameVector[] }).frames;

  for (const v of vectors) {
    it(`matches Rust vector: ${v.name}`, () => {
      const bytes = hex(v.hex);
      expect(encodeFrame(vectorFrame(v))).toEqual(bytes);
      const dec = new FrameDecoder();
      dec.push(bytes);
      expect(dec.next()).toEqual(vectorFrame(v));
      expect(dec.next()).toBeNull();
      expect(dec.buffered).toBe(0);
    });
  }

  it('decodes a stream fed byte by byte', () => {
    const all = vectors.map((v) => hex(v.hex));
    const stream = new Uint8Array(all.reduce((n, b) => n + b.length, 0));
    let off = 0;
    for (const b of all) {
      stream.set(b, off);
      off += b.length;
    }
    const dec = new FrameDecoder();
    const got: Frame[] = [];
    for (const byte of stream) {
      dec.push(Uint8Array.of(byte));
      for (let f = dec.next(); f !== null; f = dec.next()) got.push(f);
    }
    expect(got).toEqual(vectors.map(vectorFrame));
  });

  it('rejects oversize, unknown kind and short binary frames', () => {
    const big = new FrameDecoder();
    big.push(Uint8Array.of(0, 0, 0x10, 0, 1));
    expect(() => big.next()).toThrow(FrameError);
    const unknown = new FrameDecoder();
    unknown.push(Uint8Array.of(3, 0, 0, 0, 0));
    expect(() => unknown.next()).toThrow(FrameError);
    const short = new FrameDecoder();
    short.push(Uint8Array.of(1, 0, 0, 0, 2, 0, 0));
    expect(() => short.next()).toThrow(FrameError);
    expect(() =>
      encodeFrame({ kind: FrameKind.PtyInput, channel: 1, data: new Uint8Array(MAX_FRAME_LEN) }),
    ).toThrow(FrameError);
  });
});
