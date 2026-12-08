// Test/preview-only ForgeBridge (the renderer-side counterpart of main's FakeTransport, D-024).
// Answers RPCs through a handler and lets the caller push events and connection states. Never
// imported by the app entry, so never bundled into the app.
import {
  ErrorCode,
  type Event as DaemonEvent,
  type MethodName,
  type MethodParams,
  type RpcError,
} from '@forge/protocol';
import type { ConnectionState, DesktopNote, ForgeBridge, RpcOutcome } from '../../../shared/bridge';

export interface FakeCall {
  readonly method: MethodName;
  readonly params: unknown;
}

/** Result for a call, a thrown `RpcError`-shaped object, or undefined for "method not found". */
export type FakeHandler = (method: MethodName, params: unknown) => unknown;

/** Thrown by a handler to answer with a JSON-RPC error. */
export class FakeRpcError extends Error {
  constructor(readonly error: RpcError) {
    super(error.message);
  }
}

export class FakeBridge implements ForgeBridge {
  readonly versions = { electron: '0', chrome: '0', node: '0' };
  readonly calls: FakeCall[] = [];
  readonly notes: DesktopNote[] = [];
  private readonly events = new Set<(e: DaemonEvent) => void>();
  private readonly conns = new Set<(s: ConnectionState) => void>();
  private conn: ConnectionState | null = null;

  constructor(private readonly handler: FakeHandler) {}

  rpc<M extends MethodName>(method: M, params: MethodParams<M>): Promise<RpcOutcome<M>> {
    this.calls.push({ method, params });
    try {
      const result = this.handler(method, params);
      if (result === undefined) {
        return Promise.resolve({
          ok: false,
          error: { code: ErrorCode.MethodNotFound, message: `no fake for ${method}` },
        });
      }
      return Promise.resolve({ ok: true, result } as RpcOutcome<M>);
    } catch (err) {
      if (err instanceof FakeRpcError) return Promise.resolve({ ok: false, error: err.error });
      throw err;
    }
  }

  onEvent(cb: (e: DaemonEvent) => void): () => void {
    this.events.add(cb);
    return () => {
      this.events.delete(cb);
    };
  }

  write(): void {
    // No PTY in agent tests.
  }

  onOutput(): () => void {
    return () => undefined;
  }

  onConnection(cb: (s: ConnectionState) => void): () => void {
    this.conns.add(cb);
    if (this.conn !== null) cb(this.conn);
    return () => {
      this.conns.delete(cb);
    };
  }

  toggleDevTools(): void {
    // Not in tests.
  }

  pickDirectory(): Promise<string | null> {
    return Promise.resolve(null);
  }

  createScratchDir(): Promise<string> {
    return Promise.resolve('/tmp/forge-demo-scratch');
  }

  notify(note: DesktopNote): void {
    this.notes.push(note);
  }

  /** Pushes a daemon event to every listener. */
  emit(e: DaemonEvent): void {
    for (const cb of this.events) cb(e);
  }

  setConnection(s: ConnectionState): void {
    this.conn = s;
    for (const cb of this.conns) cb(s);
  }

  callsOf(method: MethodName): unknown[] {
    return this.calls.filter((c) => c.method === method).map((c) => c.params);
  }
}

/** Lets pending promise chains settle. */
export async function flushPromises(rounds = 10): Promise<void> {
  for (let i = 0; i < rounds; i++) await Promise.resolve();
}
