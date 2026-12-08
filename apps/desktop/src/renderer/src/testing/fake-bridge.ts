// Test/preview-only ForgeBridge (the renderer-side counterpart of main's FakeTransport, D-024).
// Answers RPCs through a handler and lets the caller push events and connection states. Never
// imported by the app entry, so never bundled into the app.
import {
  ErrorCode,
  type Event as DaemonEvent,
  type MethodName,
  type MethodParams,
  type RpcError,
} from '@forge/protocol';
import type { ConnectionState, DesktopNote, ForgeBridge, RpcOutcome } from '../../../shared/bridge';

export interface FakeCall {
  readonly method: MethodName;
  readonly params: unknown;
}

/** Result for a call, a thrown `RpcError`-shaped object, or undefined for "method not found". */
export type FakeHandler = (method: MethodName, params: unknown) => unknown;

/** Thrown by a handler to answer with a JSON-RPC error. */
export class FakeRpcError extends Error {
  constructor(readonly error: RpcError) {
    super(error.message);
  }
}

export class FakeBridge implements ForgeBridge {
  readonly versions = { electron: '0', chrome: '0', node: '0' };
  readonly calls: FakeCall[] = [];
  readonly notes: DesktopNote[] = [];
  private readonly events = new Set<(e: DaemonEvent) => void>();
  private readonly conns = new Set<(s: ConnectionState) => void>();
  private conn: ConnectionState | null = null;

  constructor(private readonly handler: FakeHandler) {}

  rpc<M extends MethodName>(method: M, params: MethodParams<M>): Promise<RpcOutcome<M>> {
    this.calls.push({ method, params });
    try {
      const result = this.handler(method, params);
      if (result === undefined) {
        return Promise.resolve({
          ok: false,
          error: { code: ErrorCode.MethodNotFound, message: `no fake for ${method}` },
        });
      }
      return Promise.resolve({ ok: true, result } as RpcOutcome<M>);
    } catch (err) {
      if (err instanceof FakeRpcError) return Promise.resolve({ ok: false, error: err.error });
      throw err;
    }
  }

  onEvent(cb: (e: DaemonEvent) => void): () => void {
    this.events.add(cb);
    return () => {
      this.events.delete(cb);
    };
  }

  write(): void {
    // No PTY in agent tests.
  }

  onOutput(): () => void {
    return () => undefined;
  }

  onConnection(cb: (s: ConnectionState) => void): () => void {
    this.conns.add(cb);
    if (this.conn !== null) cb(this.conn);
    return () => {
      this.conns.delete(cb);
    };
  }

  toggleDevTools(): void {
    // Not in tests.
  }

  pickDirectory(): Promise<string | null> {
    return Promise.resolve(null);
  }

  createScratchDir(): Promise<string> {
    return Promise.resolve('/tmp/forge-demo-scratch');
  }

  notify(note: DesktopNote): void {
    this.notes.push(note);
  }

  /** Pushes a daemon event to every listener. */
  emit(e: DaemonEvent): void {
    for (const cb of this.events) cb(e);
  }

  setConnection(s: ConnectionState): void {
    this.conn = s;
    for (const cb of this.conns) cb(s);
  }

  callsOf(method: MethodName): unknown[] {
    return this.calls.filter((c) => c.method === method).map((c) => c.params);
  }
}

/** Lets pending promise chains settle. */
export async function flushPromises(rounds = 10): Promise<void> {
  for (let i = 0; i < rounds; i++) await Promise.resolve();
}

// --- workspace.diff fake (diff view tests/preview) ---------------------------------------------
import type { DiffFile, WorktreeDiff } from '@forge/protocol';

/**
 * Handler answering `workspace.diff` from fixed full files: `summaryOnly` strips hunks, `paths`
 * filters. Compose it into a `FakeHandler`.
 */
export function fakeWorkspaceDiff(
  files: readonly DiffFile[],
  base = 'main',
): (params: unknown) => WorktreeDiff {
  return (params) => {
    const p = params as { worktree: string; paths?: string[]; summaryOnly?: boolean };
    const picked = files.filter((f) => p.paths === undefined || p.paths.includes(f.path));
    return {
      worktree: p.worktree,
      base,
      mergeBase: '0123456789abcdef',
      files: picked.map((f) => {
        if (p.summaryOnly !== true) return f;
        const rest: DiffFile = { ...f };
        delete rest.hunks;
        return rest;
      }),
    };
  };
}

// ---------------------------------------------------------------------------------------------
// In-memory workspace daemon (projects, worktrees): answers `workspace.*` calls and pushes the
// matching events through the bridge, so sidebar and composer flows run without forged.

import type {
  Project,
  WorkspaceDetectParams,
  WorktreeCreateParams,
  WorktreeEntry,
  WorktreeListParams,
  WorktreeRemoveParams,
} from '@forge/protocol';

export class FakeWorkspace {
  projects: Project[] = [];
  worktrees: WorktreeEntry[] = [];
  /** Directories `workspace.detect` reports as repositories (root -> branch). */
  readonly repos = new Map<string, string>();
  /** Change counts reported with `status: true`. */
  readonly changed = new Map<string, number>();
  /** Paths whose removal needs `force` because of live agents (WorktreeBusy). */
  readonly busy = new Set<string>();
  /** Paths whose removal needs `force` because of uncommitted files (GitError with `dirty`). */
  readonly dirty = new Map<string, string[]>();
  /** Reject the next `worktrees.create` synchronously with this message. */
  rejectCreate: string | null = null;
  private seq = 0;

  constructor(private readonly bridge: FakeBridge) {}

  /** Answers a `workspace.*` call; undefined for any other method. */
  handle(method: MethodName, params: unknown): unknown {
    switch (method) {
      case 'workspace.detect': {
        const { path } = params as WorkspaceDetectParams;
        const root = [...this.repos.keys()].find((r) => path === r || path.startsWith(`${r}/`));
        return root === undefined
          ? { path, isRepo: false }
          : {
              path,
              isRepo: true,
              root,
              mainWorktree: root,
              branch: this.repos.get(root),
              ...(this.projects.some((p) => p.path === root) ? { project: root } : {}),
            };
      }
      case 'workspace.projects.list':
        return this.projects;
      case 'workspace.projects.add':
        return this.addProject((params as { path: string }).path);
      case 'workspace.projects.remove': {
        const { path } = params as { path: string };
        this.projects = this.projects.filter((p) => p.path !== path);
        this.worktrees = this.worktrees.filter((w) => w.project !== path);
        this.bridge.emit({ kind: 'projectRemoved', path });
        return null;
      }
      case 'workspace.worktrees.list': {
        const p = params as WorktreeListParams;
        return this.worktrees
          .filter((w) => p.project === undefined || w.project === p.project)
          .map((w) => {
            const n = p.status === true ? this.changed.get(w.path) : undefined;
            return n === undefined ? w : { ...w, changedFiles: n };
          });
      }
      case 'workspace.worktrees.create':
        return this.create(params as WorktreeCreateParams);
      case 'workspace.worktrees.remove':
        return this.remove(params as WorktreeRemoveParams);
      default:
        return undefined;
    }
  }

  private addProject(path: string): Project {
    const existing = this.projects.find((p) => p.path === path);
    if (existing !== undefined) return existing;
    const project: Project = { path, name: path.split('/').at(-1) ?? path, addedAt: 1 };
    this.projects.push(project);
    this.worktrees.push({
      project: path,
      path,
      branch: this.repos.get(path) ?? 'main',
      isMain: true,
      managed: false,
      state: 'ready',
    });
    this.bridge.emit({ kind: 'projectAdded', project });
    return project;
  }

  private create(p: WorktreeCreateParams): WorktreeEntry {
    if (this.rejectCreate !== null) {
      const message = this.rejectCreate;
      this.rejectCreate = null;
      throw new FakeRpcError({ code: ErrorCode.InvalidParams, message });
    }
    if (!this.projects.some((x) => x.path === p.project)) {
      throw new FakeRpcError({ code: ErrorCode.ProjectNotFound, message: 'unknown project' });
    }
    const n = String(++this.seq);
    const entry: WorktreeEntry = {
      project: p.project,
      path: `/data/worktrees/h/${p.name ?? 'wt'}-${n}`,
      branch: p.branch ?? `forge/${p.name ?? 'wt'}-${n}`,
      isMain: false,
      managed: true,
      state: 'creating',
      opId: `op-${n}`,
      ...(p.base !== undefined ? { baseRef: p.base } : {}),
    };
    this.worktrees.push(entry);
    this.bridge.emit({ kind: 'worktreeAdded', worktree: entry });
    return entry;
  }

  /** Finishes a creating worktree: `ready`, or `failed` with `error`. */
  settle(path: string, error?: string): WorktreeEntry {
    const w = this.worktrees.find((x) => x.path === path);
    if (w === undefined) throw new Error(`no worktree ${path}`);
    const next: WorktreeEntry =
      error === undefined ? { ...w, state: 'ready' } : { ...w, state: 'failed', error };
    delete next.opId;
    this.worktrees = this.worktrees.map((x) => (x.path === path ? next : x));
    this.bridge.emit({ kind: 'worktreeUpdated', worktree: next });
    return next;
  }

  private remove(p: WorktreeRemoveParams): null {
    const w = this.worktrees.find((x) => x.path === p.path);
    if (w === undefined) {
      throw new FakeRpcError({ code: ErrorCode.WorktreeNotFound, message: 'unknown worktree' });
    }
    if (w.isMain) {
      throw new FakeRpcError({
        code: ErrorCode.InvalidParams,
        message: 'cannot remove the main worktree',
      });
    }
    if (p.force !== true) {
      if (this.busy.has(p.path)) {
        throw new FakeRpcError({
          code: ErrorCode.WorktreeBusy,
          message: 'worktree has live agents',
        });
      }
      const dirty = this.dirty.get(p.path);
      if (dirty !== undefined) {
        throw new FakeRpcError({
          code: ErrorCode.GitError,
          message: 'worktree has uncommitted changes',
          data: { dirty },
        });
      }
    }
    this.worktrees = this.worktrees.filter((x) => x.path !== p.path);
    this.bridge.emit({ kind: 'worktreeRemoved', project: w.project, path: p.path });
    return null;
  }
}

// ---------------------------------------------------------------------------------------------
// In-memory recorder daemon (runs, steps, rewind tokens, fork): answers `recorder.*` calls.

import type {
  BlameResult,
  RecorderBlameParams,
  RecorderRewindConfirmParams,
  RecorderStepsParams,
  RunInfo,
  StepInfo,
} from '@forge/protocol';

export class FakeRecorder {
  runs: RunInfo[] = [];
  readonly steps = new Map<string, StepInfo[]>();
  readonly blames = new Map<string, BlameResult>();
  /** Token the next `recorder.rewindPreview` hands out; `recorder.rewind` accepts only it. */
  token = 'tok-1';
  /** Fail the next `recorder.rewind` with RewindConflict (and rotate the token). */
  conflictOnce = false;
  /** Agent reported as blocking the rewind. */
  blockedBy: string | undefined;
  /** Files the preview lists. */
  previewFiles = [
    { path: 'a.txt', status: 'modified', binary: false, additions: 1, deletions: 2 },
  ] as const;
  /** Result of `recorder.fork`; set by the test. */
  forkResult: unknown;

  /** Answers a `recorder.*` call; undefined for any other method. */
  handle(method: MethodName, params: unknown): unknown {
    switch (method) {
      case 'recorder.runs':
        return this.runs;
      case 'recorder.steps': {
        const p = params as RecorderStepsParams;
        const all = (this.steps.get(p.runId) ?? []).filter(
          (s) => s.seq > (p.since ?? 0) && (p.kinds === undefined || p.kinds.includes(s.kind)),
        );
        const limit = p.limit ?? 200;
        return { steps: all.slice(0, limit), more: all.length > limit };
      }
      case 'recorder.rewindPreview': {
        return {
          confirmToken: this.token,
          files: this.previewFiles,
          ...(this.blockedBy !== undefined ? { blockedBy: this.blockedBy } : {}),
        };
      }
      case 'recorder.rewind': {
        const p = params as RecorderRewindConfirmParams;
        if (this.conflictOnce || p.confirmToken !== this.token) {
          this.conflictOnce = false;
          this.token = `${this.token}+`;
          throw new FakeRpcError({ code: ErrorCode.RewindConflict, message: 'tree changed' });
        }
        return { rewindSeq: 99, safetyCommit: 'abcdef0123456789' };
      }
      case 'recorder.fork': {
        return this.forkResult;
      }
      case 'recorder.blame': {
        const p = params as RecorderBlameParams;
        return this.blames.get(p.path) ?? { path: p.path, origins: [], ranges: [] };
      }
      case 'recorder.export':
        return { path: '/tmp/run.forge-run.jsonl', bytes: 10 };
      default:
        return undefined;
    }
  }
}
