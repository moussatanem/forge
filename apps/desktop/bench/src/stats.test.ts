import { describe, expect, it } from 'vitest';
import { frameStats, percentileSorted, summarize } from './stats';

describe('percentileSorted', () => {
  it('uses nearest rank', () => {
    const v = [1, 2, 3, 4, 5, 6, 7, 8, 9, 10];
    expect(percentileSorted(v, 50)).toBe(5);
    expect(percentileSorted(v, 95)).toBe(10);
    expect(percentileSorted(v, 0)).toBe(1);
    expect(percentileSorted(v, 100)).toBe(10);
  });

  it('returns NaN for empty input', () => {
    expect(percentileSorted([], 50)).toBeNaN();
  });
});

describe('summarize', () => {
  it('does not depend on input order', () => {
    const s = summarize([5, 1, 3, 2, 4]);
    expect(s).toMatchObject({ n: 5, min: 1, p50: 3, max: 5, mean: 3 });
  });
});

describe('frameStats', () => {
  it('reports a steady 60 Hz stream as jank-free', () => {
    const ts = Array.from({ length: 61 }, (_, i) => i * (1000 / 60));
    const s = frameStats(ts);
    expect(s.frames).toBe(60);
    expect(s.fps).toBeCloseTo(60, 5);
    expect(s.jankyFrames).toBe(0);
    expect(s.droppedFrames).toBe(0);
  });

  it('counts a 100 ms stall as jank with ~5 dropped frames', () => {
    const v = 1000 / 60;
    const s = frameStats([0, v, 2 * v, 2 * v + 100, 3 * v + 100]);
    expect(s.jankyFrames).toBe(1);
    expect(s.droppedFrames).toBe(5);
    expect(s.maxIntervalMs).toBeCloseTo(100, 5);
  });

  it('handles fewer than two samples', () => {
    expect(frameStats([]).frames).toBe(0);
    expect(frameStats([1]).fps).toBe(0);
  });
});
