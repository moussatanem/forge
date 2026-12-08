// Test-only scripted transport (D-024). Imported by tests only, so never bundled into the app.
import { FrameKind, PROTOCOL_VERSION, type Frame } from '@forge/protocol';
import type { DaemonTransport } from '../transport';

export interface SentRequest {
  id: number;
  method: string;
  params: unknown;
}

/** Answer for a request: a result, an error, or `undefined` to leave it pending. */
export type Reply = { result: unknown } | { error: { code: number; message: string } } | undefined;

export class FakeTransport implements DaemonTransport {
  readonly requests: SentRequest[] = [];
  readonly inputs: { channel: number; data: Uint8Array }[] = [];
  closed = false;
  private frameCb: ((f: Frame) => void) | null = null;
  private closeCb: ((reason: string) => void) | null = null;

  constructor(private readonly respond: (req: SentRequest) => Reply = () => undefined) {}

  send(frame: Frame): void {
    if (this.closed) return;
    if (frame.kind === FrameKind.Rpc) {
      const req = JSON.parse(frame.text) as SentRequest;
      this.requests.push(req);
      const reply = this.respond(req);
      if (reply !== undefined) {
        // Like a socket: the answer arrives asynchronously.
        queueMicrotask(() => {
          this.push({ jsonrpc: '2.0', id: req.id, ...reply });
        });
      }
    } else {
      this.inputs.push({ channel: frame.channel, data: frame.data });
    }
  }

  onFrame(cb: (f: Frame) => void): void {
    this.frameCb = cb;
  }

  onClose(cb: (reason: string) => void): void {
    this.closeCb = cb;
  }

  close(): void {
    this.drop('closed by client');
  }

  /** Delivers a JSON-RPC message from the "daemon". */
  push(msg: unknown): void {
    this.frameCb?.({ kind: FrameKind.Rpc, text: JSON.stringify(msg) });
  }

  /** Delivers PTY output from the "daemon". */
  output(channel: number, data: Uint8Array): void {
    this.frameCb?.({ kind: FrameKind.PtyOutput, channel, data });
  }

  /** Simulates the daemon going away. */
  drop(reason = 'connection reset'): void {
    if (this.closed) return;
    this.closed = true;
    this.closeCb?.(reason);
  }
}

/** A responder implementing a healthy handshake, delegating everything else to `rest`. */
export function daemonResponder(
  rest: (req: SentRequest) => Reply = () => ({ result: null }),
  daemonVersion = '9.9.9',
): (req: SentRequest) => Reply {
  return (req) => {
    if (req.method === 'system.hello') {
      return { result: { protocolVersion: PROTOCOL_VERSION, daemonVersion, capabilities: [] } };
    }
    if (req.method === 'subscribe') return { result: { topics: ['sessions', 'agents', 'inbox', 'workspace', 'recorder'] } };
    return rest(req);
  };
}
