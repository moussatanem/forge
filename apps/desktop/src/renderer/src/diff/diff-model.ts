// Pure model behind the worktree diff view: file tree, lazy hunk loading, review notes.
import type { AgentInfo, DiffFile, DiffLine, WorktreeDiff } from '@forge/protocol';

export interface DirNode {
  readonly type: 'dir';
  readonly name: string;
  readonly path: string;
  readonly children: readonly TreeNode[];
  readonly additions: number;
  readonly deletions: number;
}

export interface FileNode {
  readonly type: 'file';
  readonly name: string;
  readonly path: string;
  readonly file: DiffFile;
}

export type TreeNode = DirNode | FileNode;

interface MutDir {
  name: string;
  path: string;
  dirs: Map<string, MutDir>;
  files: FileNode[];
}

function freeze(d: MutDir): DirNode {
  // Collapse chains of single-child directories (`a/b/c`) into one row.
  let cur = d;
  let name = d.name;
  while (cur.files.length === 0 && cur.dirs.size === 1 && cur.path !== '') {
    const only = [...cur.dirs.values()][0];
    if (only === undefined) break;
    name = `${name}/${only.name}`;
    cur = only;
  }
  const children: TreeNode[] = [...[...cur.dirs.values()].map(freeze), ...cur.files].sort((a, b) =>
    a.type === b.type ? a.name.localeCompare(b.name) : a.type === 'dir' ? -1 : 1,
  );
  let additions = 0;
  let deletions = 0;
  for (const c of children) {
    if (c.type === 'dir') {
      additions += c.additions;
      deletions += c.deletions;
    } else {
      additions += c.file.additions;
      deletions += c.file.deletions;
    }
  }
  return { type: 'dir', name, path: cur.path, children, additions, deletions };
}

/** Groups files into a directory tree: directories first, then files, both alphabetical. */
export function buildTree(files: readonly DiffFile[]): TreeNode[] {
  const root: MutDir = { name: '', path: '', dirs: new Map(), files: [] };
  for (const file of files) {
    const parts = file.path.split('/');
    const name = parts.pop() ?? file.path;
    let dir = root;
    for (const part of parts) {
      let next = dir.dirs.get(part);
      if (next === undefined) {
        next = {
          name: part,
          path: dir.path === '' ? part : `${dir.path}/${part}`,
          dirs: new Map(),
          files: [],
        };
        dir.dirs.set(part, next);
      }
      dir = next;
    }
    dir.files.push({ type: 'file', name, path: file.path, file });
  }
  return freeze(root).children as TreeNode[];
}

export function totals(files: readonly DiffFile[]): { additions: number; deletions: number } {
  let additions = 0;
  let deletions = 0;
  for (const f of files) {
    additions += f.additions;
    deletions += f.deletions;
  }
  return { additions, deletions };
}

/** Per-file load state: hunks come from a second request, only when the file is expanded. */
export type HunkState = 'none' | 'loading' | 'loaded' | 'error';

/** True when expanding this file must fetch its hunks. */
export function needsHunks(file: DiffFile, state: HunkState = 'none'): boolean {
  if (file.binary || state === 'loading' || state === 'loaded') return false;
  return file.hunks === undefined;
}

/** Replaces files by path with freshly fetched ones (a `paths:[file]` result), keeping order. */
export function mergeFiles(current: readonly DiffFile[], fetched: readonly DiffFile[]): DiffFile[] {
  const byPath = new Map(fetched.map((f) => [f.path, f]));
  return current.map((f) => byPath.get(f.path) ?? f);
}

export function mergeDiff(current: WorktreeDiff, fetched: WorktreeDiff): WorktreeDiff {
  return { ...current, files: mergeFiles(current.files, fetched.files) };
}

export const STATUS_LABEL: Readonly<Record<DiffFile['status'], string>> = {
  added: 'A',
  modified: 'M',
  deleted: 'D',
  renamed: 'R',
  copied: 'C',
  typeChanged: 'T',
  untracked: 'U',
};

/** Line number a note refers to: the new side when present, else the old (removed) side. */
export function lineNumber(line: DiffLine): number | undefined {
  return line.newNo ?? line.oldNo;
}

/** Agents that work in this worktree and can take a note. */
export function agentsForWorktree(
  agents: Readonly<Record<string, AgentInfo>>,
  worktree: string,
): AgentInfo[] {
  const norm = (p: string): string => p.replace(/\/+$/, '');
  return Object.values(agents).filter(
    (a) => a.workspace !== undefined && norm(a.workspace) === norm(worktree),
  );
}

/** Prompt text for a review note: a `path:line` quote of the line, then the note. */
export function formatNote(path: string, line: DiffLine, note: string): string {
  const no = lineNumber(line);
  const where = no === undefined ? path : `${path}:${String(no)}`;
  const removed = line.kind === 'del' ? ' (removed line)' : '';
  const prefix = line.kind === 'add' ? '+' : line.kind === 'del' ? '-' : ' ';
  return `Review note on ${where}${removed}\n> ${prefix}${line.text}\n\n${note.trim()}`;
}

export const KIND_CLASS: Record<DiffLine['kind'], string> = {
  context: '',
  add: 'bg-diff-add/10 text-diff-add',
  del: 'bg-diff-del/10 text-diff-del',
  noNewline: 'text-faint italic',
};
export const KIND_MARK: Record<DiffLine['kind'], string> = {
  context: ' ',
  add: '+',
  del: '-',
  noNewline: '\\',
};
