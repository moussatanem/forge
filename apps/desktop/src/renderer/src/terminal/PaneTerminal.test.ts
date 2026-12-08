// PaneTerminal binding logic with xterm, the DOM and the daemon bridge replaced by fakes.
/* eslint-disable @typescript-eslint/no-empty-function, @typescript-eslint/no-extraneous-class --
   no-op fakes for xterm and DOM APIs */
import { ErrorCode } from '@forge/protocol';
import { afterEach, beforeEach, describe, expect, it, vi, type Mock } from 'vitest';
import type { ForgeBridge } from '../../../shared/bridge';
import type { PaneStatus } from '../store/app';

const fakes = vi.hoisted(() => ({
  terms: [] as { write: (d: unknown) => void; reset: () => void; log: string[] }[],
  call: null as unknown as Mock<(method: string, params?: unknown) => Promise<unknown>>,
}));

vi.mock('@xterm/xterm', () => ({
  Terminal: class {
    cols = 80;
    rows = 24;
    unicode = { activeVersion: '' };
    log: string[] = [];
    constructor() {
      fakes.terms.push(this);
    }
    loadAddon(): void {}
    attachCustomKeyEventHandler(): void {}
    onData(): void {}
    onBinary(): void {}
    onResize(): void {}
    open(): void {}
    focus(): void {}
    dispose(): void {}
    write(d: unknown): void {
      this.log.push(
        typeof d === 'string' ? d : `bytes:${new TextDecoder().decode(d as Uint8Array)}`,
      );
    }
    reset(): void {
      this.log.push('<reset>');
    }
  },
}));
vi.mock('@xterm/addon-fit', () => ({
  FitAddon: class {
    fit(): void {}
  },
}));
vi.mock('@xterm/addon-unicode11', () => ({ Unicode11Addon: class {} }));
vi.mock('@xterm/addon-web-links', () => ({ WebLinksAddon: class {} }));
vi.mock('@xterm/addon-webgl', () => ({
  WebglAddon: class {
    onContextLoss(): void {}
  },
}));
vi.mock('../daemon', async () => {
  const { vi: v } = await import('vitest');
  fakes.call = v.fn();
  return {
    call: fakes.call,
    DaemonError: class extends Error {
      constructor(
        readonly code: number,
        message: string,
      ) {
        super(message);
      }
    },
  };
});

const { PaneTerminal, reattachDelay } = await import('./PaneTerminal');
const { DaemonError } = await import('../daemon');

function fakeBridge(): ForgeBridge & { emit(channel: number, text: string): void; writes: Mock } {
  const listeners = new Map<number, Set<(d: Uint8Array) => void>>();
  const write = vi.fn();
  return {
    writes: write,
    versions: {} as ForgeBridge['versions'],
    rpc: vi.fn(),
    onEvent: () => () => undefined,
    write,
    onOutput: (channel, cb) => {
      let set = listeners.get(channel);
      if (set === undefined) listeners.set(channel, (set = new Set()));
      set.add(cb);
      return () => set.delete(cb);
    },
    onConnection: () => () => undefined,
    toggleDevTools: () => undefined,
    pickDirectory: () => Promise.resolve(null),
    createScratchDir: () => Promise.resolve('/tmp/scratch'),
    notify: () => undefined,
    emit(channel, text) {
      for (const cb of listeners.get(channel) ?? []) cb(new TextEncoder().encode(text));
    },
  };
}

async function flush(): Promise<void> {
  for (let i = 0; i < 10; i++) await Promise.resolve();
}

let nextChannel = 1;

interface Setup {
  pane: InstanceType<typeof PaneTerminal>;
  bridge: ReturnType<typeof fakeBridge>;
  term: { log: string[] };
  statuses: PaneStatus[];
  notices: (string | null)[];
  sessions: (string | undefined)[];
}

/** Makes the next `count` calls of `method` reject with `err`. */
function failNext(method: string, err: Error, count = 1): void {
  const base = fakes.call.getMockImplementation();
  let left = count;
  fakes.call.mockImplementation((m, params) => {
    if (m === method && left > 0) {
      left -= 1;
      return Promise.reject(err);
    }
    return base === undefined ? Promise.resolve(null) : base(m, params);
  });
}

function pressEnter(pane: InstanceType<typeof PaneTerminal>): void {
  (pane as unknown as { input(d: string): void }).input('\r');
}

function setup(sessionId: string | null = 's1', owned = false): Setup {
  const statuses: PaneStatus[] = [];
  const notices: (string | null)[] = [];
  const sessions: (string | undefined)[] = [];
  const hooks = {
    onSession: (_p: string, id: string | undefined) => sessions.push(id),
    onStatus: (_p: string, s: PaneStatus) => statuses.push(s),
    onNotice: (_p: string, t: string | null) => notices.push(t),
    onFocus: () => undefined,
    wantsFocus: () => false,
    isAppShortcut: () => false,
    sessionInfo: () => undefined,
  };
  const bridge = fakeBridge();
  const pane = new PaneTerminal('p1', sessionId ?? undefined, hooks, bridge, owned);
  pane.mount({ appendChild: () => undefined } as unknown as HTMLElement);
  pane.sync({ status: 'ready', epoch: 1 });
  const term = fakes.terms[fakes.terms.length - 1];
  if (term === undefined) throw new Error('no terminal');
  return { pane, bridge, term, statuses, notices, sessions };
}

function methods(): string[] {
  return fakes.call.mock.calls.map((c) => c[0]);
}

beforeEach(() => {
  nextChannel = 1;
  vi.stubGlobal('document', {
    createElement: () => ({
      className: '',
      parentElement: null,
      addEventListener: () => undefined,
      remove: () => undefined,
    }),
  });
  vi.stubGlobal(
    'ResizeObserver',
    class {
      observe(): void {}
      disconnect(): void {}
    },
  );
  vi.stubGlobal('cancelAnimationFrame', () => undefined);
  fakes.call.mockReset();
  fakes.call.mockImplementation((method) => {
    if (method === 'session.attach') {
      return Promise.resolve({ channel: nextChannel++, size: { cols: 80, rows: 24 } });
    }
    return Promise.resolve(null);
  });
});

afterEach(() => {
  vi.useRealTimers();
  vi.unstubAllGlobals();
});

describe('PaneTerminal detach handling', () => {
  it('re-attaches after a slow-consumer detach, from a clean screen', async () => {
    const { pane, bridge, term, statuses, notices } = setup();
    await flush();
    expect(methods()).toEqual(['session.attach']);
    bridge.emit(1, 'old');

    pane.channelDetached('s1', 1, 'slowConsumer');
    await flush();
    // The daemon already dropped channel 1: no session.detach for it.
    expect(methods()).toEqual(['session.attach', 'session.attach']);
    expect(statuses.map((s) => s.kind)).toEqual(['running', 'detached', 'starting', 'running']);
    expect(notices[0]).toMatch(/fell behind/);

    // Late output for the dead channel is dropped; the replay lands after a reset.
    bridge.emit(1, 'stale');
    bridge.emit(2, 'replay');
    expect(term.log).toEqual(['bytes:old', '<reset>', 'bytes:replay']);
  });

  it('ignores detaches of other channels or sessions', async () => {
    const { pane, statuses } = setup();
    await flush();
    pane.channelDetached('s1', 99, 'slowConsumer');
    pane.channelDetached('other', 1, 'slowConsumer');
    await flush();
    expect(methods()).toEqual(['session.attach']);
    expect(statuses.map((s) => s.kind)).toEqual(['running']);
  });

  it('backs off when detaches repeat', async () => {
    vi.useFakeTimers();
    const { pane } = setup();
    await flush();
    pane.channelDetached('s1', 1, 'slowConsumer');
    await flush();
    expect(methods()).toHaveLength(2);
    pane.channelDetached('s1', 2, 'slowConsumer');
    await flush();
    // Repeated within the window: not re-attached right away.
    expect(methods()).toHaveLength(2);
    await vi.advanceTimersByTimeAsync(250);
    await flush();
    expect(methods()).toHaveLength(3);
  });

  it('drops the session binding when the session was closed', async () => {
    const { pane, statuses, sessions } = setup();
    await flush();
    pane.channelDetached('s1', 1, 'sessionClosed');
    await flush();
    expect(methods()).toEqual(['session.attach']);
    expect(sessions).toEqual([undefined]);
    expect(pane.currentSessionId).toBeUndefined();
    expect(statuses.at(-1)).toEqual({ kind: 'exited' });
  });
});

describe('PaneTerminal failed re-attach', () => {
  it('stays detached and retries with backoff when the attach fails', async () => {
    vi.useFakeTimers();
    const { pane, bridge, statuses } = setup();
    await flush();
    failNext('session.attach', new Error('daemon busy'));
    pane.channelDetached('s1', 1, 'slowConsumer');
    await flush();
    expect(methods()).toEqual(['session.attach', 'session.attach']);
    expect(statuses.at(-1)).toEqual({ kind: 'error', op: 'reattach', message: 'daemon busy' });
    // Keys are not sent anywhere while there is no channel.
    (pane as unknown as { input(d: string): void }).input('x');
    expect(bridge.writes).not.toHaveBeenCalled();

    await vi.advanceTimersByTimeAsync(250);
    await flush();
    expect(methods()).toEqual(['session.attach', 'session.attach', 'session.attach']);
    expect(statuses.at(-1)).toEqual({ kind: 'running' });
    // Never replaced the session.
    expect(methods()).not.toContain('session.create');
  });

  it('lets the user retry a failed re-attach right away', async () => {
    vi.useFakeTimers();
    const { pane, statuses } = setup();
    await flush();
    failNext('session.attach', new Error('daemon busy'));
    pane.channelDetached('s1', 1, 'slowConsumer');
    await flush();
    expect(statuses.at(-1)?.kind).toBe('error');

    pressEnter(pane);
    await flush();
    expect(methods()).toHaveLength(3);
    expect(statuses.at(-1)).toEqual({ kind: 'running' });
    // The pending automatic retry was cancelled.
    await vi.advanceTimersByTimeAsync(10_000);
    expect(methods()).toHaveLength(3);
  });

  it('retries through the reattach command after repeated failures', async () => {
    vi.useFakeTimers();
    const { pane, statuses } = setup();
    await flush();
    failNext('session.attach', new Error('nope'), 2);
    pane.channelDetached('s1', 1, 'slowConsumer');
    await flush();
    pane.retry();
    await flush();
    expect(methods()).toHaveLength(3);
    expect(statuses.at(-1)).toMatchObject({ kind: 'error', op: 'reattach' });
    pane.retry();
    await flush();
    expect(methods()).toHaveLength(4);
    expect(statuses.at(-1)).toEqual({ kind: 'running' });
  });

  it('shows the session ended if it vanished, without starting a new shell', async () => {
    const { pane, statuses } = setup();
    await flush();
    failNext('session.attach', new DaemonError(ErrorCode.SessionNotFound, 'gone'));
    pane.channelDetached('s1', 1, 'slowConsumer');
    await flush();
    expect(methods()).toEqual(['session.attach', 'session.attach']);
    expect(statuses.at(-1)).toEqual({ kind: 'exited' });
    expect(pane.currentSessionId).toBeUndefined();
  });

  it('cancels a pending re-attach when the session ends during the backoff', async () => {
    vi.useFakeTimers();
    const { pane, statuses } = setup();
    await flush();
    pane.channelDetached('s1', 1, 'slowConsumer');
    await flush();
    pane.channelDetached('s1', 2, 'slowConsumer');
    await flush();
    expect(methods()).toHaveLength(2);

    pane.sessionEnded('s1', 0);
    await vi.advanceTimersByTimeAsync(10_000);
    await flush();
    expect(methods()).toHaveLength(2);
    expect(statuses.at(-1)).toEqual({ kind: 'exited', code: 0 });
    // The reattach command does nothing for an ended session.
    pane.retry();
    await flush();
    expect(methods()).toHaveLength(2);
  });
});

describe('PaneTerminal failed start', () => {
  it('reports a failed start and retries it on demand', async () => {
    failNext('session.create', new Error('no shell'));
    const { pane, statuses, sessions } = setup(null);
    await flush();
    expect(methods()).toEqual(['session.create']);
    expect(statuses.at(-1)).toEqual({ kind: 'error', op: 'start', message: 'no shell' });

    fakes.call.mockImplementation((method) =>
      Promise.resolve(
        method === 'session.create'
          ? { id: 's2' }
          : { channel: nextChannel++, size: { cols: 80, rows: 24 } },
      ),
    );
    pressEnter(pane);
    await flush();
    expect(methods()).toEqual(['session.create', 'session.create', 'session.attach']);
    expect(sessions).toEqual(['s2']);
    expect(statuses.at(-1)).toEqual({ kind: 'running' });
  });
});

describe('PaneTerminal owned by an agent', () => {
  it('attaches to the agent session and forwards typing to it', async () => {
    const { pane, bridge } = setup('agent-s', true);
    await flush();
    expect(fakes.call.mock.calls).toEqual([['session.attach', { id: 'agent-s' }]]);
    (pane as unknown as { input(d: string): void }).input('y\r');
    expect(bridge.writes).toHaveBeenCalledWith(1, 'y\r');
  });

  it('never starts or restarts a session, and never closes it', async () => {
    const { pane, statuses } = setup('agent-s', true);
    await flush();
    pane.sessionEnded('agent-s', 0);
    pressEnter(pane);
    await flush();
    pane.dispose(true);
    await flush();
    expect(methods()).toEqual(['session.attach', 'session.detach']);
    expect(statuses.at(-1)).toEqual({ kind: 'exited', code: 0 });
  });

  it('shows the session as ended when it is gone, instead of starting a shell', async () => {
    failNext('session.attach', new DaemonError(ErrorCode.SessionNotFound, 'gone'));
    const { statuses } = setup('agent-s', true);
    await flush();
    expect(methods()).toEqual(['session.attach']);
    expect(statuses.at(-1)).toEqual({ kind: 'exited' });
  });
});

describe('reattachDelay', () => {
  it('is immediate first, then doubles while detaches repeat, capped', () => {
    expect(reattachDelay(null, Infinity)).toBe(0);
    expect(reattachDelay(0, 100)).toBe(250);
    expect(reattachDelay(250, 100)).toBe(500);
    expect(reattachDelay(4000, 100)).toBe(5000);
    expect(reattachDelay(5000, 100)).toBe(5000);
    expect(reattachDelay(5000, 60_000)).toBe(0);
  });
});
