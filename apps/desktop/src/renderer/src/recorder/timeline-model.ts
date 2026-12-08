// Row windowing of the timeline list (no virtualization dependency: rows have a fixed height).
export const ROW_HEIGHT = 34;
export const LIST_HEIGHT = 204;
const OVERSCAN = 4;

/** Rows to render for a scroll offset: the visible window plus a little overscan. */
export function visibleRange(
  scrollTop: number,
  count: number,
  rowHeight = ROW_HEIGHT,
  height = LIST_HEIGHT,
): { start: number; end: number } {
  const start = Math.max(0, Math.floor(scrollTop / rowHeight) - OVERSCAN);
  const end = Math.min(count, Math.ceil((scrollTop + height) / rowHeight) + OVERSCAN);
  return { start, end };
}
