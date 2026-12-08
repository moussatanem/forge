import { createConnection, type Socket } from 'node:net';
import { encodeFrame, FrameDecoder, type Frame } from '@forge/protocol';

/** A framed, bidirectional link to the daemon. One transport = one connection. */
export interface DaemonTransport {
  /** Queues one frame. Throws `FrameError` if it cannot be encoded. */
  send(frame: Frame): void;
  /** Called for each decoded frame, in order. */
  onFrame(cb: (frame: Frame) => void): void;
  /** Called once when the connection ends (remote close, error or `close()`). */
  onClose(cb: (reason: string) => void): void;
  close(): void;
}

/** Opens a new transport. Rejects if the daemon cannot be reached. */
export type TransportFactory = () => Promise<DaemonTransport>;

/** Unix domain socket transport using the shared frame codec (D-023). */
export class UdsTransport implements DaemonTransport {
  private readonly decoder = new FrameDecoder();
  private frameCb: ((frame: Frame) => void) | null = null;
  private closeCb: ((reason: string) => void) | null = null;
  private closed = false;

  private constructor(private readonly socket: Socket) {
    socket.on('data', (chunk: Buffer) => {
      this.onData(chunk);
    });
    socket.on('error', (err) => {
      this.finish(err.message);
    });
    socket.on('close', () => {
      this.finish('connection closed');
    });
  }

  /** Connects to `socketPath`. */
  static connect(socketPath: string): Promise<UdsTransport> {
    return new Promise((resolve, reject) => {
      const socket = createConnection(socketPath);
      const onError = (err: Error): void => {
        socket.destroy();
        reject(err);
      };
      socket.once('error', onError);
      socket.once('connect', () => {
        socket.off('error', onError);
        socket.setNoDelay(true);
        resolve(new UdsTransport(socket));
      });
    });
  }

  send(frame: Frame): void {
    if (this.closed) return;
    this.socket.write(encodeFrame(frame));
  }

  onFrame(cb: (frame: Frame) => void): void {
    this.frameCb = cb;
  }

  onClose(cb: (reason: string) => void): void {
    this.closeCb = cb;
  }

  close(): void {
    this.socket.destroy();
    this.finish('closed by client');
  }

  private onData(chunk: Uint8Array): void {
    this.decoder.push(chunk);
    try {
      for (let f = this.decoder.next(); f !== null; f = this.decoder.next()) {
        this.frameCb?.(f);
      }
    } catch (err) {
      // Framing errors leave the stream unsynchronised: drop the connection.
      this.socket.destroy();
      this.finish(err instanceof Error ? err.message : 'framing error');
    }
  }

  private finish(reason: string): void {
    if (this.closed) return;
    this.closed = true;
    this.closeCb?.(reason);
  }
}
