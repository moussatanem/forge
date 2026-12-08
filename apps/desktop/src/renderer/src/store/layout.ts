import { create } from 'zustand';
import { EMPTY_LAYOUT, type LayoutState } from '../layout/tree';

interface LayoutStore {
  readonly layout: LayoutState;
  /** True once the persisted layout was loaded (or defaulted); saving starts only then. */
  readonly restored: boolean;
  update(fn: (layout: LayoutState) => LayoutState): void;
  restore(layout: LayoutState): void;
}

/** UI state only: tabs, split trees and which session each pane shows. */
export const useLayout = create<LayoutStore>()((set) => ({
  layout: EMPTY_LAYOUT,
  restored: false,
  update: (fn) => {
    set((s) => {
      const layout = fn(s.layout);
      return layout === s.layout ? s : { layout };
    });
  },
  restore: (layout) => {
    set({ layout, restored: true });
  },
}));
