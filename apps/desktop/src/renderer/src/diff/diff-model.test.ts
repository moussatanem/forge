import { describe, expect, it } from 'vitest';
import type { AgentInfo, DiffFile, DiffLine } from '@forge/protocol';
import {
  agentsForWorktree,
  buildTree,
  formatNote,
  mergeFiles,
  needsHunks,
  totals,
} from './diff-model';

const f = (path: string, extra: Partial<DiffFile> = {}): DiffFile => ({
  path,
  status: 'modified',
  binary: false,
  additions: 1,
  deletions: 2,
  ...extra,
});

describe('buildTree', () => {
  it('groups by directory, dirs first, collapsing single-child chains', () => {
    const tree = buildTree([f('z.txt'), f('src/a/b/x.ts'), f('src/a/b/y.ts'), f('README.md')]);
    expect(tree.map((n) => n.name)).toEqual(['src/a/b', 'README.md', 'z.txt']);
    const dir = tree[0];
    expect(dir?.type === 'dir' && dir.children.length).toBe(2);
    expect(dir?.type === 'dir' && dir.additions).toBe(2);
    expect(dir?.type === 'dir' && dir.deletions).toBe(4);
  });

  it('sums totals', () => {
    expect(totals([f('a'), f('b')])).toEqual({ additions: 2, deletions: 4 });
  });
});

describe('lazy hunks', () => {
  it('needs hunks only when absent, not binary, not already requested', () => {
    expect(needsHunks(f('a'))).toBe(true);
    expect(needsHunks(f('a'), 'error')).toBe(true);
    expect(needsHunks(f('a'), 'loading')).toBe(false);
    expect(needsHunks(f('a'), 'loaded')).toBe(false);
    expect(needsHunks(f('a', { binary: true }))).toBe(false);
    expect(needsHunks(f('a', { hunks: [] }))).toBe(false);
  });

  it('merges fetched files by path, keeping order', () => {
    const merged = mergeFiles([f('a'), f('b')], [f('b', { hunks: [] })]);
    expect(merged.map((x) => x.path)).toEqual(['a', 'b']);
    expect(merged[0]?.hunks).toBeUndefined();
    expect(merged[1]?.hunks).toEqual([]);
  });
});

describe('notes', () => {
  const add: DiffLine = { kind: 'add', text: 'let x = 1;', newNo: 12 };
  const del: DiffLine = { kind: 'del', text: 'old', oldNo: 7 };

  it('quotes path:line and the line', () => {
    expect(formatNote('src/a.ts', add, ' rename this ')).toBe(
      'Review note on src/a.ts:12\n> +let x = 1;\n\nrename this',
    );
  });

  it('marks removed lines with the old number', () => {
    expect(formatNote('a.ts', del, 'why?')).toContain('a.ts:7 (removed line)');
  });

  it('selects agents by workspace', () => {
    const agent = (id: string, workspace?: string): AgentInfo =>
      ({ id, workspace }) as unknown as AgentInfo;
    const list = agentsForWorktree(
      { a: agent('a', '/wt/x/'), b: agent('b', '/wt/y'), c: agent('c') },
      '/wt/x',
    );
    expect(list.map((x) => x.id)).toEqual(['a']);
  });
});
