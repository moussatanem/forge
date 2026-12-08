// Small line-based unified diff for tool-call and inbox previews (D-043: no diff dependency
// until the editor component is chosen). LCS over the changed middle after trimming the common
// prefix and suffix; very large changes fall back to "all removed, all added".

export type DiffLineKind = 'ctx' | 'add' | 'del';

export interface DiffLine {
  readonly kind: DiffLineKind;
  readonly text: string;
  /** 1-based line numbers in the old / new text. */
  readonly oldNo?: number;
  readonly newNo?: number;
}

export interface Hunk {
  /** `@@ -a,b +c,d @@` */
  readonly header: string;
  readonly lines: readonly DiffLine[];
}

/** Above this many LCS cells, skip the LCS and show a plain replace. */
export const MAX_LCS_CELLS = 4_000_000;

export function splitLines(text: string): string[] {
  if (text === '') return [];
  const lines = text.split('\n');
  if (lines[lines.length - 1] === '') lines.pop();
  return lines;
}

/** Edit script turning `a` into `b`. */
export function diffLines(a: readonly string[], b: readonly string[]): DiffLine[] {
  let pre = 0;
  while (pre < a.length && pre < b.length && a[pre] === b[pre]) pre++;
  let suf = 0;
  while (
    suf < a.length - pre &&
    suf < b.length - pre &&
    a[a.length - 1 - suf] === b[b.length - 1 - suf]
  ) {
    suf++;
  }
  const out: DiffLine[] = [];
  for (let i = 0; i < pre; i++) {
    out.push({ kind: 'ctx', text: a[i] ?? '', oldNo: i + 1, newNo: i + 1 });
  }
  const am = a.slice(pre, a.length - suf);
  const bm = b.slice(pre, b.length - suf);
  const n = am.length;
  const m = bm.length;
  let oi = pre;
  let ni = pre;
  const del = (text: string): void => {
    oi++;
    out.push({ kind: 'del', text, oldNo: oi });
  };
  const add = (text: string): void => {
    ni++;
    out.push({ kind: 'add', text, newNo: ni });
  };
  if (n * m > MAX_LCS_CELLS || n === 0 || m === 0) {
    for (const l of am) del(l);
    for (const l of bm) add(l);
  } else {
    // lcs[i][j] = LCS length of am[i..] and bm[j..], row-major in one typed array.
    const w = m + 1;
    const lcs = new Uint32Array((n + 1) * w);
    for (let i = n - 1; i >= 0; i--) {
      for (let j = m - 1; j >= 0; j--) {
        lcs[i * w + j] =
          am[i] === bm[j]
            ? (lcs[(i + 1) * w + j + 1] ?? 0) + 1
            : Math.max(lcs[(i + 1) * w + j] ?? 0, lcs[i * w + j + 1] ?? 0);
      }
    }
    let i = 0;
    let j = 0;
    while (i < n && j < m) {
      if (am[i] === bm[j]) {
        oi++;
        ni++;
        out.push({ kind: 'ctx', text: am[i] ?? '', oldNo: oi, newNo: ni });
        i++;
        j++;
      } else if ((lcs[(i + 1) * w + j] ?? 0) >= (lcs[i * w + j + 1] ?? 0)) {
        del(am[i] ?? '');
        i++;
      } else {
        add(bm[j] ?? '');
        j++;
      }
    }
    while (i < n) del(am[i++] ?? '');
    while (j < m) add(bm[j++] ?? '');
  }
  for (let k = 0; k < suf; k++) {
    oi++;
    ni++;
    out.push({ kind: 'ctx', text: a[a.length - suf + k] ?? '', oldNo: oi, newNo: ni });
  }
  return out;
}

/** Groups an edit script into hunks with `context` unchanged lines around each change. */
export function toHunks(lines: readonly DiffLine[], context = 3): Hunk[] {
  const changed = lines.map((l, i) => (l.kind === 'ctx' ? -1 : i)).filter((i) => i >= 0);
  if (changed.length === 0) return [];
  const ranges: [number, number][] = [];
  for (const i of changed) {
    const start = Math.max(0, i - context);
    const end = Math.min(lines.length - 1, i + context);
    const last = ranges[ranges.length - 1];
    if (last !== undefined && start <= last[1] + 1) last[1] = Math.max(last[1], end);
    else ranges.push([start, end]);
  }
  return ranges.map(([s, e]) => {
    const slice = lines.slice(s, e + 1);
    // Line numbers where the hunk starts, counting lines before it on each side.
    let oldStart = 1;
    let newStart = 1;
    for (let k = 0; k < s; k++) {
      const l = lines[k];
      if (l?.kind !== 'add') oldStart++;
      if (l?.kind !== 'del') newStart++;
    }
    const oldLen = slice.filter((l) => l.kind !== 'add').length;
    const newLen = slice.filter((l) => l.kind !== 'del').length;
    const header = `@@ -${String(oldLen === 0 ? oldStart - 1 : oldStart)},${String(oldLen)} +${String(
      newLen === 0 ? newStart - 1 : newStart,
    )},${String(newLen)} @@`;
    return { header, lines: slice };
  });
}

/** Unified diff hunks between two texts; `oldText` absent means a new file. */
export function unifiedDiff(oldText: string | undefined, newText: string, context = 3): Hunk[] {
  return toHunks(diffLines(splitLines(oldText ?? ''), splitLines(newText)), context);
}

/** Added / removed line counts. */
export function diffStat(hunks: readonly Hunk[]): { added: number; removed: number } {
  let added = 0;
  let removed = 0;
  for (const h of hunks) {
    for (const l of h.lines) {
      if (l.kind === 'add') added++;
      else if (l.kind === 'del') removed++;
    }
  }
  return { added, removed };
}
