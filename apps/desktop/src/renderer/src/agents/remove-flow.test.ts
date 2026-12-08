import { describe, expect, it } from 'vitest';
import { removeFlow, removeOptions, REMOVE_START, type RemoveStep } from './remove-flow';

const FILES = ['/wt/a.rs', '/wt/new.txt'];

function removing(s: RemoveStep): Extract<RemoveStep, { kind: 'removing' }> {
  if (s.kind !== 'removing') throw new Error(`expected removing, got ${s.kind}`);
  return s;
}

describe('remove flow', () => {
  it('removes the agent only by default', () => {
    const s = removeFlow(REMOVE_START, { type: 'submit' });
    expect(removeOptions(removing(s))).toEqual({});
    expect(removeFlow(s, { type: 'result', result: { kind: 'removed' } })).toEqual({
      kind: 'done',
    });
  });

  it('asks twice before discarding a dirty worktree', () => {
    let s = removeFlow(REMOVE_START, { type: 'toggleWorktree' });
    s = removeFlow(s, { type: 'submit' });
    expect(removeOptions(removing(s))).toEqual({ removeWorktree: true });

    s = removeFlow(s, { type: 'result', result: { kind: 'dirty', files: FILES } });
    expect(s).toEqual({ kind: 'dirty', files: FILES, confirming: false });
    // Confirming without "Remove anyway" first does nothing.
    expect(removeFlow(s, { type: 'confirmDiscard' })).toBe(s);

    s = removeFlow(s, { type: 'removeAnyway' });
    expect(s).toEqual({ kind: 'dirty', files: FILES, confirming: true });
    expect(removeFlow(s, { type: 'back' })).toEqual({
      kind: 'dirty',
      files: FILES,
      confirming: false,
    });

    s = removeFlow(s, { type: 'confirmDiscard' });
    expect(removeOptions(removing(s))).toEqual({ removeWorktree: true, force: true });
    expect(removeFlow(s, { type: 'result', result: { kind: 'removed' } }).kind).toBe('done');
  });

  it('shows errors where the user can retry', () => {
    let s = removeFlow(REMOVE_START, { type: 'submit' });
    expect(removeFlow(s, { type: 'failed', message: 'boom' })).toEqual({
      kind: 'confirm',
      removeWorktree: false,
      error: 'boom',
    });
    s = { kind: 'removing', removeWorktree: true, force: true, files: FILES };
    expect(removeFlow(s, { type: 'failed', message: 'git broke' })).toEqual({
      kind: 'dirty',
      files: FILES,
      confirming: true,
      error: 'git broke',
    });
  });

  it('ignores actions that do not belong to the current step', () => {
    const s = removeFlow(REMOVE_START, { type: 'submit' });
    expect(removeFlow(s, { type: 'toggleWorktree' })).toBe(s);
    expect(removeFlow(s, { type: 'submit' })).toBe(s);
    expect(removeFlow(REMOVE_START, { type: 'result', result: { kind: 'removed' } })).toBe(
      REMOVE_START,
    );
  });
});
