import { create } from 'zustand';
import type { DropEdge } from './tree';

/** Which edge of a pane a pointer at (x, y) inside a w by h box points at (nearest edge). */
export function edgeAt(x: number, y: number, w: number, h: number): DropEdge {
  const fx = w <= 0 ? 0.5 : x / w;
  const fy = h <= 0 ? 0.5 : y / h;
  const dl = fx;
  const dr = 1 - fx;
  const dt = fy;
  const db = 1 - fy;
  const m = Math.min(dl, dr, dt, db);
  if (m === dl) return 'left';
  if (m === dr) return 'right';
  if (m === dt) return 'top';
  return 'bottom';
}

interface TabDrag {
  /** Tab being dragged, or null. UI-only transient state. */
  readonly tabId: string | null;
  start(tabId: string): void;
  end(): void;
}

export const useTabDrag = create<TabDrag>()((set) => ({
  tabId: null,
  start: (tabId) => {
    set({ tabId });
  },
  end: () => {
    set({ tabId: null });
  },
}));

export const TAB_DRAG_MIME = 'application/x-forge-tab';
