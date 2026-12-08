import { create } from 'zustand';

interface JumpStore {
  readonly open: boolean;
  setOpen(open: boolean): void;
}

/** Whether the jump palette is showing (UI only). */
export const useJump = create<JumpStore>()((set) => ({
  open: false,
  setOpen: (open) => {
    set({ open });
  },
}));
