// Wire framing codec (D-023), mirroring crates/forge-protocol/src/frame.rs.
// Frame: [u8 kind][u32 BE len][payload], len <= MAX_FRAME_LEN.
// Binary payloads (PTY output/input): [u32 BE channel][bytes].
import {
  CHANNEL_HEADER_LEN,
  FRAME_HEADER_LEN,
  FrameKind,
  MAX_FRAME_LEN,
} from './generated/methods';

export type Frame =
  | { kind: typeof FrameKind.Rpc; text: string }
  | {
      kind: typeof FrameKind.PtyOutput | typeof FrameKind.PtyInput;
      channel: number;
      data: Uint8Array;
    };

/** Framing error. The stream is unsynchronised afterwards: close the connection. */
export class FrameError extends Error {
  override name = 'FrameError';
}

const encoder = new TextEncoder();
const decoder = new TextDecoder('utf-8', { fatal: true });

/** Encode one frame. Throws `FrameError` if the payload exceeds `MAX_FRAME_LEN`. */
export function encodeFrame(frame: Frame): Uint8Array {
  const body = frame.kind === FrameKind.Rpc ? encoder.encode(frame.text) : frame.data;
  const len = frame.kind === FrameKind.Rpc ? body.length : CHANNEL_HEADER_LEN + body.length;
  if (len > MAX_FRAME_LEN) {
    throw new FrameError(`frame payload of ${len} bytes exceeds ${MAX_FRAME_LEN}`);
  }
  const out = new Uint8Array(FRAME_HEADER_LEN + len);
  const view = new DataView(out.buffer);
  view.setUint8(0, frame.kind);
  view.setUint32(1, len, false);
  let off = FRAME_HEADER_LEN;
  if (frame.kind !== FrameKind.Rpc) {
    if (!Number.isInteger(frame.channel) || frame.channel < 0 || frame.channel > 0xffffffff) {
      throw new FrameError(`invalid channel ${frame.channel}`);
    }
    view.setUint32(off, frame.channel, false);
    off += CHANNEL_HEADER_LEN;
  }
  out.set(body, off);
  return out;
}

/** Smallest buffer the decoder allocates. */
const MIN_CAPACITY = 4096;
/** Largest single frame on the wire, header included. */
const MAX_WIRE_FRAME = FRAME_HEADER_LEN + MAX_FRAME_LEN;
/** Buffers above this size are shrunk once mostly drained, so one large frame is not kept. */
const SHRINK_ABOVE = 64 * 1024;

/**
 * Incremental decoder: `push` received bytes, then call `next` until it returns null.
 *
 * The buffer is compacted in place when the live bytes fit, grows only as far as needed (doubling
 * up to one maximum frame, exactly beyond that) and shrinks back once a large frame has drained,
 * so capacity stays bounded by roughly twice the larger of one frame and one pushed chunk.
 */
export class FrameDecoder {
  private buf: Uint8Array = new Uint8Array(0);
  private start = 0;
  private end = 0;

  /** Number of buffered, not yet decoded bytes. */
  get buffered(): number {
    return this.end - this.start;
  }

  /** Current buffer capacity in bytes (for tests and diagnostics). */
  get capacity(): number {
    return this.buf.length;
  }

  push(chunk: Uint8Array): void {
    if (chunk.length === 0) return;
    if (this.end + chunk.length > this.buf.length) {
      const live = this.end - this.start;
      const need = live + chunk.length;
      if (need <= this.buf.length) {
        this.buf.copyWithin(0, this.start, this.end);
      } else {
        const grown = Math.min(this.buf.length * 2, MAX_WIRE_FRAME);
        const next = new Uint8Array(Math.max(need, grown, MIN_CAPACITY));
        next.set(this.buf.subarray(this.start, this.end), 0);
        this.buf = next;
      }
      this.start = 0;
      this.end = live;
    }
    this.buf.set(chunk, this.end);
    this.end += chunk.length;
  }

  /** After a frame is consumed: reset when empty, shrink an oversized, mostly drained buffer. */
  private reclaim(): void {
    const live = this.end - this.start;
    if (live === 0) {
      this.start = 0;
      this.end = 0;
    }
    if (this.buf.length > SHRINK_ABOVE && live * 4 <= this.buf.length) {
      const next = new Uint8Array(Math.max(MIN_CAPACITY, live * 2));
      next.set(this.buf.subarray(this.start, this.end), 0);
      this.buf = next;
      this.start = 0;
      this.end = live;
    }
  }

  /** Next complete frame, or null if more bytes are needed. Throws `FrameError`. */
  next(): Frame | null {
    if (this.buffered < FRAME_HEADER_LEN) return null;
    const view = new DataView(this.buf.buffer, this.buf.byteOffset + this.start, this.buffered);
    const kind = view.getUint8(0);
    if (kind !== FrameKind.Rpc && kind !== FrameKind.PtyOutput && kind !== FrameKind.PtyInput) {
      throw new FrameError(`unknown frame kind ${kind}`);
    }
    const len = view.getUint32(1, false);
    if (len > MAX_FRAME_LEN) {
      throw new FrameError(`frame payload of ${len} bytes exceeds ${MAX_FRAME_LEN}`);
    }
    if (this.buffered < FRAME_HEADER_LEN + len) return null;
    const payloadStart = this.start + FRAME_HEADER_LEN;
    const payload = this.buf.subarray(payloadStart, payloadStart + len);
    let frame: Frame;
    if (kind === FrameKind.Rpc) {
      let text: string;
      try {
        text = decoder.decode(payload);
      } catch {
        throw new FrameError('rpc frame is not valid utf-8');
      }
      frame = { kind, text };
    } else {
      if (len < CHANNEL_HEADER_LEN) {
        throw new FrameError(`binary frame of ${len} bytes is shorter than its channel prefix`);
      }
      const channel = view.getUint32(FRAME_HEADER_LEN, false);
      // Copy so the caller may keep the data after further pushes.
      const data = payload.slice(CHANNEL_HEADER_LEN);
      frame = { kind, channel, data };
    }
    this.start += FRAME_HEADER_LEN + len;
    this.reclaim();
    return frame;
  }
}
