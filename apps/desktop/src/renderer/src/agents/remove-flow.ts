// Steps of the Remove agent dialog, as a pure reducer (the dialog performs the calls).
import type { RemoveOptions, RemoveResult } from './controller';

export type RemoveStep =
  /** Asking; `removeWorktree` is the "also remove worktree" choice. */
  | { readonly kind: 'confirm'; readonly removeWorktree: boolean; readonly error?: string }
  /** `agent.remove` in flight. `files`: the dirty list being discarded when `force`. */
  | {
      readonly kind: 'removing';
      readonly removeWorktree: boolean;
      readonly force: boolean;
      readonly files: readonly string[];
    }
  /**
   * The worktree has uncommitted changes and was kept (so was the agent). `confirming`: the user
   * chose "Remove anyway" and must confirm discarding them.
   */
  | {
      readonly kind: 'dirty';
      readonly files: readonly string[];
      readonly confirming: boolean;
      readonly error?: string;
    }
  | { readonly kind: 'done' };

export type RemoveAction =
  | { readonly type: 'toggleWorktree' }
  | { readonly type: 'submit' }
  | { readonly type: 'result'; readonly result: RemoveResult }
  | { readonly type: 'failed'; readonly message: string }
  | { readonly type: 'removeAnyway' }
  | { readonly type: 'confirmDiscard' }
  | { readonly type: 'back' };

export const REMOVE_START: RemoveStep = { kind: 'confirm', removeWorktree: false };

export function removeFlow(s: RemoveStep, a: RemoveAction): RemoveStep {
  switch (a.type) {
    case 'toggleWorktree':
      return s.kind === 'confirm' ? { kind: 'confirm', removeWorktree: !s.removeWorktree } : s;
    case 'submit':
      return s.kind === 'confirm'
        ? { kind: 'removing', removeWorktree: s.removeWorktree, force: false, files: [] }
        : s;
    case 'result':
      if (s.kind !== 'removing') return s;
      return a.result.kind === 'removed'
        ? { kind: 'done' }
        : { kind: 'dirty', files: a.result.files, confirming: false };
    case 'failed':
      if (s.kind !== 'removing') return s;
      return s.force
        ? { kind: 'dirty', files: s.files, confirming: true, error: a.message }
        : { kind: 'confirm', removeWorktree: s.removeWorktree, error: a.message };
    case 'removeAnyway':
      return s.kind === 'dirty' ? { kind: 'dirty', files: s.files, confirming: true } : s;
    case 'confirmDiscard':
      return s.kind === 'dirty' && s.confirming
        ? { kind: 'removing', removeWorktree: true, force: true, files: s.files }
        : s;
    case 'back':
      return s.kind === 'dirty' ? { kind: 'dirty', files: s.files, confirming: false } : s;
  }
}

/** The `agent.remove` options for a `removing` step. */
export function removeOptions(s: Extract<RemoveStep, { kind: 'removing' }>): RemoveOptions {
  if (!s.removeWorktree) return {};
  return s.force ? { removeWorktree: true, force: true } : { removeWorktree: true };
}
