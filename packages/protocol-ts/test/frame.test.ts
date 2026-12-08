// FrameDecoder buffer management: bounded capacity on long unaligned streams.
import { describe, expect, it } from 'vitest';

import { FrameDecoder, FrameKind, MAX_FRAME_LEN, encodeFrame, type Frame } from '../src/index';

function ptyFrame(channel: number, len: number, seed: number): Frame {
  const data = new Uint8Array(len);
  for (let i = 0; i < len; i++) data[i] = (seed + i) & 0xff;
  return { kind: FrameKind.PtyOutput, channel, data };
}

function concat(parts: Uint8Array[]): Uint8Array {
  const out = new Uint8Array(parts.reduce((n, p) => n + p.length, 0));
  let off = 0;
  for (const p of parts) {
    out.set(p, off);
    off += p.length;
  }
  return out;
}

/** Feeds `stream` in `chunk`-sized pieces, draining after each; returns frames and peak capacity. */
function feed(
  stream: Uint8Array,
  chunk: number,
): { frames: Frame[]; peak: number; dec: FrameDecoder } {
  const dec = new FrameDecoder();
  const frames: Frame[] = [];
  let peak = 0;
  for (let off = 0; off < stream.length; off += chunk) {
    dec.push(stream.subarray(off, Math.min(off + chunk, stream.length)));
    peak = Math.max(peak, dec.capacity);
    for (let f = dec.next(); f !== null; f = dec.next()) frames.push(f);
  }
  return { frames, peak, dec };
}

describe('FrameDecoder buffer', () => {
  it('stays bounded on a long unaligned stream', () => {
    // ~8 MiB of 1000-byte frames fed in 777-byte chunks: never aligned to a frame boundary.
    const sent = Array.from({ length: 8000 }, (_, i) => ptyFrame(i % 7, 1000, i));
    const stream = concat(sent.map(encodeFrame));
    const { frames, peak, dec } = feed(stream, 777);
    expect(frames).toEqual(sent);
    expect(dec.buffered).toBe(0);
    expect(peak).toBeLessThanOrEqual(4096);
  });

  it('compacts in place when large chunks carry many frames', () => {
    const sent = Array.from({ length: 2000 }, (_, i) => ptyFrame(1, 300 + (i % 50), i));
    const stream = concat(sent.map(encodeFrame));
    const { frames, peak } = feed(stream, 65_537);
    expect(frames).toEqual(sent);
    // One chunk plus at most one partial frame, rounded to the doubling step.
    expect(peak).toBeLessThanOrEqual(2 * 65_537);
  });

  it('shrinks back after a large frame drains', () => {
    const big = ptyFrame(2, MAX_FRAME_LEN - 4, 3);
    const small = Array.from({ length: 200 }, (_, i) => ptyFrame(2, 100, i));
    const stream = concat([encodeFrame(big), ...small.map(encodeFrame)]);
    const dec = new FrameDecoder();
    const frames: Frame[] = [];
    let peak = 0;
    for (let off = 0; off < stream.length; off += 4093) {
      dec.push(stream.subarray(off, Math.min(off + 4093, stream.length)));
      peak = Math.max(peak, dec.capacity);
      for (let f = dec.next(); f !== null; f = dec.next()) frames.push(f);
    }
    expect(frames).toEqual([big, ...small]);
    // Growth never exceeds one maximum frame plus one chunk.
    expect(peak).toBeLessThanOrEqual(MAX_FRAME_LEN + 5 + 4093);
    expect(dec.capacity).toBeLessThanOrEqual(64 * 1024);
  });
});
