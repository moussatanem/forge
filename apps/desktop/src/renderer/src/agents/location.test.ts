import { describe, expect, it } from 'vitest';
import { branchProblem, buildLocation } from './location';

describe('buildLocation', () => {
  it('builds a directory location', () => {
    expect(buildLocation('dir', ' /home/u/proj ', 'ignored')).toEqual({
      ok: true,
      location: { kind: 'dir', path: '/home/u/proj' },
    });
  });

  it('builds a worktree location, with the branch only when given', () => {
    expect(buildLocation('worktree', '/home/u/repo', '  ')).toEqual({
      ok: true,
      location: { kind: 'worktree', repo: '/home/u/repo' },
    });
    expect(buildLocation('worktree', '/home/u/repo', 'feat/parser')).toEqual({
      ok: true,
      location: { kind: 'worktree', repo: '/home/u/repo', branch: 'feat/parser' },
    });
  });

  it('refuses empty and relative paths', () => {
    expect(buildLocation('dir', '', '')).toEqual({ ok: false, error: 'Choose a folder' });
    expect(buildLocation('worktree', ' ', '')).toEqual({ ok: false, error: 'Choose a repository' });
    expect(buildLocation('dir', 'src', '')).toEqual({ ok: false, error: 'Use an absolute path' });
  });

  it('refuses obviously invalid branch names', () => {
    expect(buildLocation('worktree', '/r', 'my branch').ok).toBe(false);
  });
});

describe('branchProblem', () => {
  it('accepts ordinary names', () => {
    for (const b of ['', 'main', 'feat/p4-agents', 'forge/fix_1.2', 'user@host']) {
      expect(branchProblem(b)).toBeNull();
    }
  });

  it('catches what git check-ref-format refuses', () => {
    for (const b of [
      'two words',
      'a..b',
      'a~1',
      'a^',
      'a:b',
      'what?',
      'star*',
      'br[0]',
      'back\\slash',
      '-flag',
      '/lead',
      'trail/',
      'a//b',
      'x@{1}',
      '@',
      'dot.',
      'x.lock',
      '.hidden',
      'a/.b',
      'tab\there',
    ]) {
      expect(branchProblem(b), b).not.toBeNull();
    }
  });
});
