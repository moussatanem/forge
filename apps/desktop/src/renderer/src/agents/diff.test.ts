import { describe, expect, it } from 'vitest';
import { diffLines, diffStat, MAX_LCS_CELLS, splitLines, toHunks, unifiedDiff } from './diff';

function render(oldText: string | undefined, newText: string, context = 3): string[] {
  return unifiedDiff(oldText, newText, context).flatMap((h) => [
    h.header,
    ...h.lines.map((l) => `${l.kind === 'add' ? '+' : l.kind === 'del' ? '-' : ' '}${l.text}`),
  ]);
}

describe('unified diff', () => {
  it('splits lines without a phantom trailing line', () => {
    expect(splitLines('')).toEqual([]);
    expect(splitLines('a\nb\n')).toEqual(['a', 'b']);
    expect(splitLines('a\nb')).toEqual(['a', 'b']);
  });

  it('shows a new file as all additions', () => {
    expect(render(undefined, '# Demo\n\nhi\n')).toEqual(['@@ -0,0 +1,3 @@', '+# Demo', '+', '+hi']);
  });

  it('shows a deleted file as all removals', () => {
    expect(render('a\nb\n', '')).toEqual(['@@ -1,2 +0,0 @@', '-a', '-b']);
  });

  it('produces minimal edits with context', () => {
    const a = 'one\ntwo\nthree\nfour\nfive\n';
    const b = 'one\ntwo\nTHREE\nfour\nfive\nsix\n';
    expect(render(a, b, 1)).toEqual([
      '@@ -2,4 +2,5 @@',
      ' two',
      '-three',
      '+THREE',
      ' four',
      ' five',
      '+six',
    ]);
  });

  it('splits distant changes into separate hunks with correct numbers', () => {
    const a = Array.from({ length: 20 }, (_, i) => `l${String(i + 1)}`);
    const b = [...a];
    b[1] = 'X';
    b[17] = 'Y';
    const hunks = unifiedDiff(a.join('\n'), b.join('\n'));
    expect(hunks.map((h) => h.header)).toEqual(['@@ -1,5 +1,5 @@', '@@ -15,6 +15,6 @@']);
    expect(diffStat(hunks)).toEqual({ added: 2, removed: 2 });
  });

  it('numbers old and new lines independently', () => {
    const lines = diffLines(['a', 'b', 'c'], ['a', 'x', 'y', 'c']);
    expect(lines).toEqual([
      { kind: 'ctx', text: 'a', oldNo: 1, newNo: 1 },
      { kind: 'del', text: 'b', oldNo: 2 },
      { kind: 'add', text: 'x', newNo: 2 },
      { kind: 'add', text: 'y', newNo: 3 },
      { kind: 'ctx', text: 'c', oldNo: 3, newNo: 4 },
    ]);
  });

  it('returns no hunks for identical texts', () => {
    expect(toHunks(diffLines(['a'], ['a']))).toEqual([]);
  });

  it('falls back to replace-all for huge changes', () => {
    const n = Math.ceil(Math.sqrt(MAX_LCS_CELLS)) + 1;
    const a = Array.from({ length: n }, (_, i) => `a${String(i)}`);
    const b = Array.from({ length: n }, (_, i) => `b${String(i)}`);
    const lines = diffLines(a, b);
    expect(lines.filter((l) => l.kind === 'del')).toHaveLength(n);
    expect(lines.filter((l) => l.kind === 'add')).toHaveLength(n);
  });
});
