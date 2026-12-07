import { describe, expect, it } from 'vitest';
import { generateBlock, generateChunks, makeRng, totalLength } from './workload';

describe('makeRng', () => {
  it('is deterministic and in [0, 1)', () => {
    const a = makeRng(7);
    const b = makeRng(7);
    for (let i = 0; i < 1000; i++) {
      const x = a();
      expect(x).toBe(b());
      expect(x).toBeGreaterThanOrEqual(0);
      expect(x).toBeLessThan(1);
    }
  });
});

describe('generateBlock', () => {
  it('always ends with CRLF', () => {
    const rng = makeRng(1);
    for (let i = 0; i < 500; i++) {
      expect(generateBlock(rng).endsWith('\r\n')).toBe(true);
    }
  });
});

describe('generateChunks', () => {
  const chunks = generateChunks(1024 * 1024, 64 * 1024, 42);
  const text = new TextDecoder().decode(
    chunks.reduce((acc, c) => {
      const m = new Uint8Array(acc.byteLength + c.byteLength);
      m.set(acc, 0);
      m.set(c, acc.byteLength);
      return m;
    }, new Uint8Array(0)),
  );

  it('produces fixed-size chunks totalling the requested size', () => {
    expect(totalLength(chunks)).toBe(1024 * 1024);
    for (const c of chunks) {
      expect(c.byteLength).toBe(64 * 1024);
    }
  });

  it('is deterministic for a seed', () => {
    const again = generateChunks(1024 * 1024, 64 * 1024, 42);
    expect(again[3]).toEqual(chunks[3]);
  });

  it('contains the realistic mix: SGR 16/256/truecolor, wide chars, emoji, \\r redraws', () => {
    expect(
      ['30', '31', '32', '33', '34', '35', '36', '37'].some((c) => text.includes(`\x1b[${c}`)),
    ).toBe(true);
    expect(text).toContain('\x1b[38;5;');
    expect(text).toContain('\x1b[38;2;');
    expect(text).toMatch(/[぀-ヿ一-鿿]/);
    expect(text).toMatch(/\p{Extended_Pictographic}/u);
    expect(text).toMatch(/\r[^\n]/);
    const longest = Math.max(...text.split('\r\n').map((l) => l.length));
    expect(longest).toBeGreaterThan(400);
  });

  it('rejects a non-positive chunk size', () => {
    expect(() => generateChunks(10, 0)).toThrow();
  });
});
