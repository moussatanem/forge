import type { Event as DaemonEvent, SessionInfo } from '@forge/protocol';
import { create } from 'zustand';
import type { ConnectionState } from '../../../shared/bridge';

/** Why the daemon detached a pane's channel (generated `DetachReason`). */
export type DetachReason = Extract<DaemonEvent, { kind: 'sessionDetached' }>['reason'];

/** What a pane's terminal is doing, for overlays and the status bar. */
export type PaneStatus =
  | { readonly kind: 'starting' }
  | { readonly kind: 'running' }
  | { readonly kind: 'detached'; readonly reason: DetachReason }
  | { readonly kind: 'exited'; readonly code?: number; readonly signal?: string }
  /** `op`: what failed; a failed `reattach` is retried automatically, a failed `start` is not. */
  | { readonly kind: 'error'; readonly op: 'start' | 'reattach'; readonly message: string };

interface AppStore {
  readonly connection: ConnectionState;
  /** Daemon sessions by id, mirrored from `session.list` and session events. */
  readonly sessions: Readonly<Record<string, SessionInfo>>;
  readonly paneStatus: Readonly<Record<string, PaneStatus>>;
  /** Transient per-pane notices (e.g. "reattached after falling behind"). */
  readonly paneNotice: Readonly<Record<string, string>>;
  /** App-level problem shown in the status bar until it is resolved (e.g. layout not saved). */
  readonly notice: string | null;
  readonly paletteOpen: boolean;
  /** Inbox slide-over (from the right) is open. */
  readonly inboxOpen: boolean;
  /** Control room overlay is open. */
  readonly controlRoomOpen: boolean;
  setConnection(c: ConnectionState): void;
  setSessions(list: readonly SessionInfo[]): void;
  applyEvent(e: DaemonEvent): void;
  setPaneStatus(paneId: string, status: PaneStatus | null): void;
  setPaneNotice(paneId: string, text: string | null): void;
  setNotice(text: string | null): void;
  setPaletteOpen(open: boolean): void;
  setInboxOpen(open: boolean): void;
  setControlRoomOpen(open: boolean): void;
}

export const useApp = create<AppStore>()((set) => ({
  connection: { status: 'connecting', epoch: 0 },
  sessions: {},
  paneStatus: {},
  paneNotice: {},
  notice: null,
  paletteOpen: false,
  inboxOpen: false,
  controlRoomOpen: false,
  setConnection: (connection) => {
    set({ connection });
  },
  setSessions: (list) => {
    set({ sessions: Object.fromEntries(list.map((s) => [s.id, s])) });
  },
  applyEvent: (e) => {
    set((s) => ({ sessions: applySessionEvent(s.sessions, e) }));
  },
  setPaneStatus: (paneId, status) => {
    set((s) => {
      if (status === null) {
        return {
          paneStatus: Object.fromEntries(
            Object.entries(s.paneStatus).filter(([k]) => k !== paneId),
          ),
        };
      }
      return { paneStatus: { ...s.paneStatus, [paneId]: status } };
    });
  },
  setPaneNotice: (paneId, text) => {
    set((s) => ({
      paneNotice:
        text === null
          ? Object.fromEntries(Object.entries(s.paneNotice).filter(([k]) => k !== paneId))
          : { ...s.paneNotice, [paneId]: text },
    }));
  },
  setNotice: (notice) => {
    set({ notice });
  },
  setPaletteOpen: (paletteOpen) => {
    set({ paletteOpen });
  },
  setInboxOpen: (inboxOpen) => {
    set({ inboxOpen });
  },
  setControlRoomOpen: (controlRoomOpen) => {
    set({ controlRoomOpen });
  },
}));

/** Folds one daemon event into the session map. */
export function applySessionEvent(
  sessions: Readonly<Record<string, SessionInfo>>,
  e: DaemonEvent,
): Readonly<Record<string, SessionInfo>> {
  switch (e.kind) {
    case 'sessionCreated':
      return { ...sessions, [e.info.id]: e.info };
    case 'sessionDetached':
      // About one channel of this client, not the session itself.
      return sessions;
    case 'sessionClosed':
      return Object.fromEntries(Object.entries(sessions).filter(([k]) => k !== e.id));
    case 'sessionExited':
    case 'sessionTitleChanged':
    case 'sessionCwdChanged': {
      const info = sessions[e.id];
      if (info === undefined) return sessions;
      if (e.kind === 'sessionTitleChanged')
        return { ...sessions, [e.id]: { ...info, title: e.title } };
      if (e.kind === 'sessionCwdChanged') return { ...sessions, [e.id]: { ...info, cwd: e.cwd } };
      const state =
        e.code !== undefined
          ? { kind: 'exited' as const, code: e.code }
          : e.signal !== undefined
            ? { kind: 'exited' as const, signal: e.signal }
            : { kind: 'exited' as const };
      const rest = Object.fromEntries(Object.entries(info).filter(([k]) => k !== 'pid')) as Omit<
        SessionInfo,
        'pid'
      >;
      return { ...sessions, [e.id]: { ...rest, state } };
    }
    case 'agentCreated':
    case 'agentStatusChanged':
    case 'agentUpdate':
    case 'agentRemoved':
    case 'inboxItemAdded':
    case 'inboxItemResolved':
      // Folded by store/agents.ts.
      return sessions;
    case 'projectAdded':
    case 'projectRemoved':
    case 'worktreeAdded':
    case 'worktreeRemoved':
    case 'worktreeUpdated':
    case 'recorderRunChanged':
    case 'recorderStepAdded':
    case 'recorderStepUpdated':
      // Folded by the workspace store (sidebar).
      return sessions;
    case 'resync':
      // Reloaded with `session.list` by sync.ts.
      return sessions;
  }
}

/**
 * The user's own terminals. Sessions owned by an agent (its live terminal, D-040) only show
 * inside that agent's pane: never as plain panes, never restored into the layout.
 */
export function isUserSession(s: SessionInfo): boolean {
  return s.owner === undefined;
}

/** Ids of the sessions a plain terminal pane may show (restore / reattach). */
export function userSessionIds(list: Iterable<SessionInfo>): Set<string> {
  const out = new Set<string>();
  for (const s of list) if (isUserSession(s)) out.add(s.id);
  return out;
}
