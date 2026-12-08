/** Pure statistics helpers for the renderer benchmark (no DOM access, unit-tested). */

export interface Summary {
  n: number;
  min: number;
  p50: number;
  p95: number;
  p99: number;
  max: number;
  mean: number;
}

/** Nearest-rank percentile (p in [0, 100]) of an already sorted ascending array. */
export function percentileSorted(sorted: readonly number[], p: number): number {
  if (sorted.length === 0) {
    return Number.NaN;
  }
  const clamped = Math.min(100, Math.max(0, p));
  const rank = Math.ceil((clamped / 100) * sorted.length);
  const idx = Math.min(sorted.length - 1, Math.max(0, rank - 1));
  return sorted[idx] ?? Number.NaN;
}

export function summarize(values: readonly number[]): Summary {
  const sorted = [...values].sort((a, b) => a - b);
  const n = sorted.length;
  const sum = sorted.reduce((acc, v) => acc + v, 0);
  return {
    n,
    min: n > 0 ? (sorted[0] ?? Number.NaN) : Number.NaN,
    p50: percentileSorted(sorted, 50),
    p95: percentileSorted(sorted, 95),
    p99: percentileSorted(sorted, 99),
    max: n > 0 ? (sorted[n - 1] ?? Number.NaN) : Number.NaN,
    mean: n > 0 ? sum / n : Number.NaN,
  };
}

export interface FrameStats {
  frames: number;
  durationMs: number;
  fps: number;
  /** Frame intervals longer than 2 vsyncs at 60 Hz (> 33.4 ms): visible stutter. */
  jankyFrames: number;
  /** Estimated number of 60 Hz frames that were never produced. */
  droppedFrames: number;
  maxIntervalMs: number;
  p95IntervalMs: number;
}

const VSYNC_60HZ_MS = 1000 / 60;

/** Derives frame pacing stats from consecutive requestAnimationFrame timestamps. */
export function frameStats(timestamps: readonly number[]): FrameStats {
  const intervals: number[] = [];
  for (let i = 1; i < timestamps.length; i++) {
    const cur = timestamps[i];
    const prev = timestamps[i - 1];
    if (cur !== undefined && prev !== undefined) {
      intervals.push(cur - prev);
    }
  }
  const first = timestamps[0];
  const last = timestamps[timestamps.length - 1];
  const durationMs = first !== undefined && last !== undefined ? last - first : 0;
  let janky = 0;
  let dropped = 0;
  for (const iv of intervals) {
    if (iv > 2 * VSYNC_60HZ_MS + 0.1) {
      janky++;
    }
    dropped += Math.max(0, Math.round(iv / VSYNC_60HZ_MS) - 1);
  }
  const s = summarize(intervals);
  return {
    frames: intervals.length,
    durationMs,
    fps: durationMs > 0 ? (intervals.length * 1000) / durationMs : 0,
    jankyFrames: janky,
    droppedFrames: dropped,
    maxIntervalMs: intervals.length > 0 ? s.max : 0,
    p95IntervalMs: intervals.length > 0 ? s.p95 : 0,
  };
}
