import {
  EVENT_METHOD,
  ErrorCode,
  FrameKind,
  MAX_PTY_CHUNK,
  PROTOCOL_VERSION,
  type ClientInfo,
  type Event,
  type Frame,
  type JsonValue,
  type MethodName,
  type MethodParams,
  type MethodResult,
  type RpcError,
} from '@forge/protocol';
import type { ConnectionState } from '../../shared/bridge';
import type { DaemonTransport } from './transport';

/** Error returned by the daemon (or synthesised locally, e.g. timeouts). */
export class DaemonRpcError extends Error {
  override name = 'DaemonRpcError';
  constructor(
    readonly code: number,
    message: string,
    readonly data?: JsonValue,
  ) {
    super(message);
  }

  toRpcError(): RpcError {
    return this.data === undefined
      ? { code: this.code, message: this.message }
      : { code: this.code, message: this.message, data: this.data };
  }
}

/** Local error codes (outside the JSON-RPC reserved range used by the daemon). */
export const LocalErrorCode = {
  NotConnected: -32901,
  Timeout: -32902,
  ConnectionLost: -32903,
} as const;

/** Thrown by a connector when the daemon cannot be started at all (shown as `failed`). */
export class DaemonLaunchError extends Error {
  override name = 'DaemonLaunchError';
}

/** Opens a transport to a running daemon and returns the token to authenticate with. */
export type Connector = () => Promise<{ transport: DaemonTransport; token: string }>;

export interface DaemonClientOptions {
  connect: Connector;
  client: ClientInfo;
  /** Per-request timeout. */
  requestTimeoutMs?: number;
  /** Reconnect backoff: first delay and cap. */
  backoffInitialMs?: number;
  backoffMaxMs?: number;
  /** PTY output is coalesced per channel for this long before being emitted. */
  outputBatchMs?: number;
  /** A channel whose batch reaches this many bytes is flushed immediately. */
  outputBatchMaxBytes?: number;
}

interface Pending {
  resolve: (value: unknown) => void;
  reject: (err: DaemonRpcError) => void;
  timer: ReturnType<typeof setTimeout>;
}

interface OutputBatch {
  chunks: Uint8Array[];
  bytes: number;
}

type Listener<T extends unknown[]> = (...args: T) => void;

const encoder = new TextEncoder();

function isObject(v: unknown): v is Record<string, unknown> {
  return typeof v === 'object' && v !== null && !Array.isArray(v);
}

function concat(chunks: readonly Uint8Array[], total: number): Uint8Array {
  if (chunks.length === 1 && chunks[0] !== undefined) return chunks[0];
  const out = new Uint8Array(total);
  let off = 0;
  for (const c of chunks) {
    out.set(c, off);
    off += c.length;
  }
  return out;
}

/**
 * Connection to `forged` owned by Electron main (D-025): request ids and timeouts, handshake,
 * reconnect with backoff, event dispatch and per-channel output batching.
 */
export class DaemonClient {
  private readonly opts: Required<Omit<DaemonClientOptions, 'connect' | 'client'>>;
  private transport: DaemonTransport | null = null;
  private nextId = 1;
  private readonly pending = new Map<number, Pending>();
  private readonly batches = new Map<number, OutputBatch>();
  private batchTimer: ReturnType<typeof setTimeout> | null = null;
  private reconnectTimer: ReturnType<typeof setTimeout> | null = null;
  private backoff: number;
  private stopped = true;
  private ready = false;
  private epoch = 0;
  private stateValue: ConnectionState = { status: 'connecting', epoch: 0 };

  private readonly stateListeners = new Set<Listener<[ConnectionState]>>();
  private readonly eventListeners = new Set<Listener<[Event]>>();
  private readonly outputListeners = new Set<Listener<[number, Uint8Array]>>();

  constructor(private readonly options: DaemonClientOptions) {
    this.opts = {
      requestTimeoutMs: options.requestTimeoutMs ?? 15_000,
      backoffInitialMs: options.backoffInitialMs ?? 250,
      backoffMaxMs: options.backoffMaxMs ?? 5_000,
      outputBatchMs: options.outputBatchMs ?? 8,
      outputBatchMaxBytes: options.outputBatchMaxBytes ?? 512 * 1024,
    };
    this.backoff = this.opts.backoffInitialMs;
  }

  get state(): ConnectionState {
    return this.stateValue;
  }

  /** Starts connecting; reconnects automatically until `stop()`. */
  start(): void {
    if (!this.stopped) return;
    this.stopped = false;
    void this.connectOnce();
  }

  /** Closes the connection and stops reconnecting. Pending requests fail. */
  stop(): void {
    this.stopped = true;
    if (this.reconnectTimer !== null) clearTimeout(this.reconnectTimer);
    this.reconnectTimer = null;
    this.teardown('client stopped');
  }

  onState(cb: (state: ConnectionState) => void): () => void {
    this.stateListeners.add(cb);
    return () => this.stateListeners.delete(cb);
  }

  onEvent(cb: (event: Event) => void): () => void {
    this.eventListeners.add(cb);
    return () => this.eventListeners.delete(cb);
  }

  onOutput(cb: (channel: number, data: Uint8Array) => void): () => void {
    this.outputListeners.add(cb);
    return () => this.outputListeners.delete(cb);
  }

  /** Calls a method on the daemon. Rejects with `DaemonRpcError`. */
  request<M extends MethodName>(method: M, params: MethodParams<M>): Promise<MethodResult<M>> {
    if (!this.ready) {
      return Promise.reject(
        new DaemonRpcError(LocalErrorCode.NotConnected, 'not connected to the daemon'),
      );
    }
    return this.send(method, params) as Promise<MethodResult<M>>;
  }

  /** Sends PTY input on `channel`. Dropped while disconnected (channels die with the link). */
  write(channel: number, data: string | Uint8Array): void {
    const transport = this.transport;
    if (!this.ready || transport === null) return;
    const bytes = typeof data === 'string' ? encoder.encode(data) : data;
    for (let off = 0; off < bytes.length; off += MAX_PTY_CHUNK) {
      transport.send({
        kind: FrameKind.PtyInput,
        channel,
        data: bytes.subarray(off, off + MAX_PTY_CHUNK),
      });
    }
  }

  private isStopped(): boolean {
    return this.stopped;
  }

  private setState(next: Omit<ConnectionState, 'epoch'>): void {
    this.stateValue = { ...next, epoch: this.epoch };
    for (const cb of this.stateListeners) cb(this.stateValue);
  }

  private send(method: string, params: unknown): Promise<unknown> {
    const transport = this.transport;
    if (transport === null) {
      return Promise.reject(
        new DaemonRpcError(LocalErrorCode.NotConnected, 'not connected to the daemon'),
      );
    }
    const id = this.nextId++;
    return new Promise((resolve, reject) => {
      const timer = setTimeout(() => {
        this.pending.delete(id);
        reject(new DaemonRpcError(LocalErrorCode.Timeout, `${method} timed out`));
      }, this.opts.requestTimeoutMs);
      this.pending.set(id, { resolve, reject, timer });
      try {
        transport.send({
          kind: FrameKind.Rpc,
          text: JSON.stringify({ jsonrpc: '2.0', id, method, params }),
        });
      } catch (err) {
        clearTimeout(timer);
        this.pending.delete(id);
        reject(
          new DaemonRpcError(
            ErrorCode.InvalidRequest,
            err instanceof Error ? err.message : 'cannot encode request',
          ),
        );
      }
    });
  }

  private async connectOnce(): Promise<void> {
    this.reconnectTimer = null;
    if (this.stopped) return;
    if (this.stateValue.status !== 'lost' && this.stateValue.status !== 'failed') {
      this.setState({ status: 'connecting' });
    }
    let link: Awaited<ReturnType<Connector>>;
    try {
      link = await this.options.connect();
    } catch (err) {
      const detail = err instanceof Error ? err.message : String(err);
      this.setState({
        status: err instanceof DaemonLaunchError ? 'failed' : 'lost',
        detail,
      });
      this.scheduleReconnect();
      return;
    }
    // stop() may have been called while connecting.
    if (this.isStopped()) {
      link.transport.close();
      return;
    }
    const transport = link.transport;
    this.transport = transport;
    transport.onFrame((frame) => {
      if (this.transport === transport) this.onFrame(frame);
    });
    transport.onClose((reason) => {
      if (this.transport !== transport) return;
      this.teardown(reason);
      if (!this.stopped && this.stateValue.status !== 'incompatible') {
        this.setState({ status: 'lost', detail: reason });
        this.scheduleReconnect();
      }
    });

    try {
      const hello = (await this.send('system.hello', {
        protocolVersion: PROTOCOL_VERSION,
        client: this.options.client,
        token: link.token,
      } satisfies MethodParams<'system.hello'>)) as MethodResult<'system.hello'>;
      if (this.transport !== transport) return;
      await this.send('subscribe', {
        topics: ['sessions', 'agents', 'inbox', 'workspace', 'recorder'],
      } satisfies MethodParams<'subscribe'>);
      if (this.transport !== transport) return;
      this.ready = true;
      this.epoch += 1;
      this.backoff = this.opts.backoffInitialMs;
      this.setState({ status: 'ready', daemonVersion: hello.daemonVersion });
    } catch (err) {
      if (this.transport !== transport) return;
      const rpcErr =
        err instanceof DaemonRpcError
          ? err
          : new DaemonRpcError(ErrorCode.InternalError, String(err));
      this.teardown(rpcErr.message);
      if (rpcErr.code === ErrorCode.IncompatibleVersion) {
        this.setState({
          status: 'incompatible',
          detail: `daemon protocol differs from the app's (v${String(PROTOCOL_VERSION)}); update Forge`,
        });
        return;
      }
      this.setState({ status: 'lost', detail: rpcErr.message });
      this.scheduleReconnect();
    }
  }

  private scheduleReconnect(): void {
    if (this.stopped || this.reconnectTimer !== null) return;
    const delay = this.backoff;
    this.backoff = Math.min(this.backoff * 2, this.opts.backoffMaxMs);
    this.reconnectTimer = setTimeout(() => void this.connectOnce(), delay);
  }

  /** Drops the current transport, failing pending requests and discarding buffered output. */
  private teardown(reason: string): void {
    const transport = this.transport;
    this.transport = null;
    this.ready = false;
    transport?.close();
    for (const p of this.pending.values()) {
      clearTimeout(p.timer);
      p.reject(new DaemonRpcError(LocalErrorCode.ConnectionLost, `connection lost: ${reason}`));
    }
    this.pending.clear();
    this.flushOutput();
    if (this.batchTimer !== null) clearTimeout(this.batchTimer);
    this.batchTimer = null;
  }

  private onFrame(frame: Frame): void {
    if (frame.kind === FrameKind.Rpc) {
      this.onRpcText(frame.text);
    } else if (frame.kind === FrameKind.PtyOutput) {
      this.queueOutput(frame.channel, frame.data);
    }
    // PtyInput from the daemon is a protocol violation; ignore it.
  }

  private onRpcText(text: string): void {
    let msg: unknown;
    try {
      msg = JSON.parse(text);
    } catch {
      return;
    }
    if (!isObject(msg)) return;
    const id = msg['id'];
    if (typeof id === 'number' && ('result' in msg || 'error' in msg)) {
      const p = this.pending.get(id);
      if (p === undefined) return;
      this.pending.delete(id);
      clearTimeout(p.timer);
      const error = msg['error'];
      if (isObject(error)) {
        const code = typeof error['code'] === 'number' ? error['code'] : ErrorCode.InternalError;
        const message = typeof error['message'] === 'string' ? error['message'] : 'daemon error';
        p.reject(new DaemonRpcError(code, message, error['data'] as JsonValue | undefined));
      } else {
        p.resolve(msg['result']);
      }
      return;
    }
    if (msg['method'] === EVENT_METHOD && isObject(msg['params'])) {
      const event = msg['params'] as Event;
      for (const cb of this.eventListeners) cb(event);
    }
  }

  private queueOutput(channel: number, data: Uint8Array): void {
    if (data.length === 0) return;
    let batch = this.batches.get(channel);
    if (batch === undefined) {
      batch = { chunks: [], bytes: 0 };
      this.batches.set(channel, batch);
    }
    batch.chunks.push(data);
    batch.bytes += data.length;
    // A full batch is flushed on the next macrotask rather than synchronously, so output never
    // overtakes the reply to the `session.attach` that created its channel.
    const full = batch.bytes >= this.opts.outputBatchMaxBytes;
    if (full && this.batchTimer !== null) {
      clearTimeout(this.batchTimer);
      this.batchTimer = null;
    }
    this.batchTimer ??= setTimeout(
      () => {
        this.batchTimer = null;
        this.flushOutput();
      },
      full ? 0 : this.opts.outputBatchMs,
    );
  }

  private flushOutput(): void {
    for (const [channel, batch] of this.batches) this.emitBatch(channel, batch);
  }

  private emitBatch(channel: number, batch: OutputBatch): void {
    this.batches.delete(channel);
    if (batch.bytes === 0) return;
    const data = concat(batch.chunks, batch.bytes);
    for (const cb of this.outputListeners) cb(channel, data);
  }
}
