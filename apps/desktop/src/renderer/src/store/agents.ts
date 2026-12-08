// Agents, transcripts and the inbox, mirrored from the daemon (D-043). The daemon owns all of
// it; this store only folds `agent.list` / `agent.get` / `inbox.list` results and live events
// into render-friendly shapes. Pure reducers are exported for tests; the zustand store wraps
// them and `agents/controller.ts` performs the RPC side effects they ask for.
import type {
  AgentGetResult,
  AgentId,
  AgentInfo,
  AgentUpdateRecord,
  Event as DaemonEvent,
  HarnessInfo,
  InboxItem,
  InboxOutcome,
  InboxResolvedBy,
  PlanEntry,
  ToolCall,
  ToolCallUpdate,
  Usage,
} from '@forge/protocol';
import { TRANSCRIPT_MAX_UPDATES } from '@forge/protocol';
import { create } from 'zustand';
import type { AgentView } from '../agents/format';

// ---------------------------------------------------------------------------------------------
// Transcript

/** A text row; `truncated` when the daemon cut any of its content (`UPDATE_MAX_TEXT_BYTES`). */
interface TextEntry {
  readonly key: string;
  readonly at: number;
  readonly text: string;
  readonly truncated?: true;
}

/** One row of the conversation stream. Consecutive chunks of the same kind are merged. */
export type TranscriptEntry =
  | (TextEntry & { readonly kind: 'user' })
  | (TextEntry & { readonly kind: 'message' })
  | (TextEntry & { readonly kind: 'thought' })
  | {
      readonly kind: 'tool';
      readonly key: string;
      readonly at: number;
      readonly toolCallId: string;
    }
  /** Updates the daemon no longer retains (bounded ring) or that were lost. */
  | { readonly kind: 'gap'; readonly key: string; readonly from: number; readonly to: number };

export interface Transcript {
  /** Highest applied `seq`; 0 before any update. */
  readonly lastSeq: number;
  readonly entries: readonly TranscriptEntry[];
  readonly toolCalls: Readonly<Record<string, ToolCall>>;
  /** Tool calls whose content the daemon cut (`truncated` on one of their updates). */
  readonly truncatedCalls: Readonly<Record<string, true>>;
  /** Latest plan (each plan update replaces the previous one). */
  readonly plan: readonly PlanEntry[] | null;
  /** Latest files-changed snapshot. */
  readonly files: readonly string[];
  readonly usage: Usage | null;
  /** Tail of the harness's stderr. */
  readonly stderr: string;
  readonly lastAt: number | null;
}

/** Stderr kept per agent in the UI (the daemon keeps the full transcript). */
export const STDERR_MAX_CHARS = 64 * 1024;

export const EMPTY_TRANSCRIPT: Transcript = {
  lastSeq: 0,
  entries: [],
  toolCalls: {},
  truncatedCalls: {},
  plan: null,
  files: [],
  usage: null,
  stderr: '',
  lastAt: null,
};

function withLast(
  entries: readonly TranscriptEntry[],
  kind: 'message' | 'thought',
  key: string,
  at: number,
  text: string,
  truncated: boolean,
): readonly TranscriptEntry[] {
  const cut = truncated ? { truncated: true as const } : {};
  const last = entries[entries.length - 1];
  if ((last?.kind === 'message' || last?.kind === 'thought') && last.kind === kind) {
    return [...entries.slice(0, -1), { ...last, text: last.text + text, ...cut }];
  }
  return [...entries, { kind, key, at, text, ...cut }];
}

function mergeToolCall(prev: ToolCall | undefined, u: ToolCallUpdate): ToolCall {
  const base: ToolCall = prev ?? {
    toolCallId: u.toolCallId,
    title: u.title ?? 'Tool call',
    toolKind: 'other',
    status: 'pending',
    locations: [],
    content: [],
  };
  // Present fields replace previous values; lists are replaced, not appended.
  return {
    ...base,
    ...(u.title !== undefined ? { title: u.title } : {}),
    ...(u.toolKind !== undefined ? { toolKind: u.toolKind } : {}),
    ...(u.status !== undefined ? { status: u.status } : {}),
    ...(u.locations !== undefined ? { locations: u.locations } : {}),
    ...(u.content !== undefined ? { content: u.content } : {}),
  };
}

function stripKind<T extends { kind: string }>(u: T): Omit<T, 'kind'> {
  const rest: Partial<T> = { ...u };
  delete rest.kind;
  return rest as Omit<T, 'kind'>;
}

/** Applies one update, without any sequence check. */
export function applyUpdate(t: Transcript, rec: AgentUpdateRecord): Transcript {
  const key = String(rec.seq);
  const u = rec.update;
  const cut = rec.truncated === true;
  const next: Transcript = { ...t, lastSeq: Math.max(t.lastSeq, rec.seq), lastAt: rec.at };
  const markCall = (id: string): Readonly<Record<string, true>> =>
    cut ? { ...t.truncatedCalls, [id]: true } : t.truncatedCalls;
  switch (u.kind) {
    case 'userMessage':
      return {
        ...next,
        entries: [
          ...t.entries,
          { kind: 'user', key, at: rec.at, text: u.text, ...(cut ? { truncated: true } : {}) },
        ],
      };
    case 'agentMessageChunk':
      return { ...next, entries: withLast(t.entries, 'message', key, rec.at, u.text, cut) };
    case 'thoughtChunk':
      return { ...next, entries: withLast(t.entries, 'thought', key, rec.at, u.text, cut) };
    case 'toolCall': {
      const call = stripKind(u);
      const known = t.toolCalls[call.toolCallId] !== undefined;
      return {
        ...next,
        toolCalls: { ...t.toolCalls, [call.toolCallId]: call },
        truncatedCalls: markCall(call.toolCallId),
        entries: known
          ? t.entries
          : [...t.entries, { kind: 'tool', key, at: rec.at, toolCallId: call.toolCallId }],
      };
    }
    case 'toolCallUpdate': {
      const upd = stripKind(u);
      const prev = t.toolCalls[upd.toolCallId];
      return {
        ...next,
        toolCalls: { ...t.toolCalls, [upd.toolCallId]: mergeToolCall(prev, upd) },
        truncatedCalls: markCall(upd.toolCallId),
        // An update for a call we never saw (e.g. dropped by the ring) still gets a card.
        entries:
          prev !== undefined
            ? t.entries
            : [...t.entries, { kind: 'tool', key, at: rec.at, toolCallId: upd.toolCallId }],
      };
    }
    case 'plan':
      return { ...next, plan: u.entries };
    case 'filesChanged':
      return { ...next, files: u.paths };
    case 'usage': {
      const usage = stripKind(u);
      return { ...next, usage: { ...(t.usage ?? {}), ...usage } };
    }
    case 'stderr': {
      const all = t.stderr + u.text;
      return {
        ...next,
        stderr: all.length > STDERR_MAX_CHARS ? all.slice(all.length - STDERR_MAX_CHARS) : all,
      };
    }
  }
}

/**
 * Appends records in seq order, skipping ones already applied. A jump in seq (updates no longer
 * retained by the daemon) leaves a `gap` marker.
 */
export function appendRecords(t: Transcript, recs: readonly AgentUpdateRecord[]): Transcript {
  let out = t;
  for (const rec of [...recs].sort((a, b) => a.seq - b.seq)) {
    if (rec.seq <= out.lastSeq) continue;
    if (rec.seq > out.lastSeq + 1) {
      const gap: TranscriptEntry = {
        kind: 'gap',
        key: `gap-${String(out.lastSeq + 1)}`,
        from: out.lastSeq + 1,
        to: rec.seq - 1,
      };
      out = { ...out, entries: [...out.entries, gap] };
    }
    out = applyUpdate(out, rec);
  }
  return out;
}

// ---------------------------------------------------------------------------------------------
// Transcript slots (per opened agent)

export interface TranscriptSlot {
  /** `loading`: first `agent.get` in flight. `missing`: the agent no longer exists. */
  readonly status: 'loading' | 'ready' | 'error' | 'missing';
  readonly t: Transcript;
  /** Live updates received while loading or refetching, applied once the history arrives. */
  readonly pending: readonly AgentUpdateRecord[];
  /** A catch-up `agent.get` is in flight. */
  readonly refetching: boolean;
  readonly error?: string;
}

const NEW_SLOT: TranscriptSlot = {
  status: 'loading',
  t: EMPTY_TRANSCRIPT,
  pending: [],
  refetching: false,
};

// ---------------------------------------------------------------------------------------------
// Whole state

/** An inbox item resolved by a rule or a cancelled turn, shown briefly before it disappears. */
export interface ResolvedNote {
  readonly item: InboxItem;
  readonly outcome: InboxOutcome;
  readonly by: Exclude<InboxResolvedBy, 'user'>;
  readonly at: number;
}

export const RESOLVED_NOTE_MS = 4000;

export interface AgentsData {
  readonly agents: Readonly<Record<AgentId, AgentInfo>>;
  /** `agent.list` answered at least once (until then no agent is known to be missing). */
  readonly listLoaded: boolean;
  /** Last time each agent reported anything (status change or update), ms since epoch. */
  readonly lastSeen: Readonly<Record<AgentId, number>>;
  readonly transcripts: Readonly<Record<AgentId, TranscriptSlot>>;
  /** Pending items, oldest first. */
  readonly inbox: readonly InboxItem[];
  readonly inboxLoaded: boolean;
  readonly resolved: readonly ResolvedNote[];
}

export const EMPTY_AGENTS: AgentsData = {
  agents: {},
  listLoaded: false,
  lastSeen: {},
  transcripts: {},
  inbox: [],
  inboxLoaded: false,
  resolved: [],
};

/** Side effects a reducer asks the controller to perform. */
export interface Effects {
  /** Agents whose transcript needs a catch-up `agent.get` (gap in seq). */
  readonly refetch: readonly AgentId[];
  /** A new inbox item arrived (for a desktop notification). */
  readonly added: readonly InboxItem[];
  /** Resolved notes to expire later. */
  readonly expire: boolean;
}

export const NO_EFFECTS: Effects = { refetch: [], added: [], expire: false };

function omit<T>(rec: Readonly<Record<string, T>>, key: string): Record<string, T> {
  const out: Record<string, T> = {};
  for (const [k, v] of Object.entries(rec)) if (k !== key) out[k] = v;
  return out;
}

function byBlockedSince(a: InboxItem, b: InboxItem): number {
  return a.blockedSince - b.blockedSince || (a.id < b.id ? -1 : a.id > b.id ? 1 : 0);
}

export function sortInbox(items: readonly InboxItem[]): InboxItem[] {
  return [...items].sort(byBlockedSince);
}

/** Agents in creation order (oldest first). */
export function agentOrder(agents: Readonly<Record<AgentId, AgentInfo>>): AgentInfo[] {
  return Object.values(agents).sort(
    (a, b) => a.createdAt - b.createdAt || (a.id < b.id ? -1 : a.id > b.id ? 1 : 0),
  );
}

/** Replaces the agent list (first load or after a reconnect). */
export function loadAgentList(d: AgentsData, list: readonly AgentInfo[], now: number): AgentsData {
  const agents = Object.fromEntries(list.map((a) => [a.id, a]));
  const lastSeen: Record<AgentId, number> = {};
  for (const a of list) lastSeen[a.id] = d.lastSeen[a.id] ?? Math.min(a.createdAt, now);
  const transcripts: Record<AgentId, TranscriptSlot> = {};
  for (const [id, slot] of Object.entries(d.transcripts)) {
    transcripts[id] = agents[id] === undefined ? { ...slot, status: 'missing' } : slot;
  }
  return { ...d, agents, lastSeen, transcripts, listLoaded: true };
}

/** Replaces the inbox (first load or after a reconnect). */
export function loadInbox(d: AgentsData, items: readonly InboxItem[]): AgentsData {
  return { ...d, inbox: sortInbox(items), inboxLoaded: true };
}

/** Marks a transcript as loading (first open). No-op if it is already tracked. */
export function beginTranscript(d: AgentsData, id: AgentId): AgentsData {
  const slot = d.transcripts[id];
  if (slot !== undefined && slot.status !== 'error') return d;
  return { ...d, transcripts: { ...d.transcripts, [id]: NEW_SLOT } };
}

/** Marks a catch-up fetch as started. */
export function beginRefetch(d: AgentsData, id: AgentId): AgentsData {
  const slot = d.transcripts[id];
  if (slot === undefined || slot.refetching) return d;
  return { ...d, transcripts: { ...d.transcripts, [id]: { ...slot, refetching: true } } };
}

/**
 * Folds an `agent.get` result (full history or `sinceSeq` catch-up) and the buffered updates.
 * The info in the result is only used for an agent not known yet: status events may have been
 * applied after the daemon took that snapshot, and they are newer.
 */
export function loadHistory(d: AgentsData, id: AgentId, res: AgentGetResult): AgentsData {
  const slot = d.transcripts[id] ?? NEW_SLOT;
  const t = appendRecords(appendRecords(slot.t, res.updates), slot.pending);
  return {
    ...d,
    agents: { ...d.agents, [id]: d.agents[id] ?? res.info },
    transcripts: {
      ...d.transcripts,
      [id]: { status: 'ready', t, pending: [], refetching: false },
    },
  };
}

/** Records a failed `agent.get`; `missing` when the agent does not exist. */
export function failHistory(
  d: AgentsData,
  id: AgentId,
  missing: boolean,
  message: string,
): AgentsData {
  const slot = d.transcripts[id] ?? NEW_SLOT;
  const status = missing ? 'missing' : slot.status === 'ready' ? 'ready' : 'error';
  return {
    ...d,
    agents: missing ? omit(d.agents, id) : d.agents,
    transcripts: {
      ...d.transcripts,
      [id]: { ...slot, status, refetching: false, error: message },
    },
  };
}

/** Drops resolved notes older than `RESOLVED_NOTE_MS`. */
export function expireResolved(d: AgentsData, now: number): AgentsData {
  const resolved = d.resolved.filter((n) => now - n.at < RESOLVED_NOTE_MS);
  return resolved.length === d.resolved.length ? d : { ...d, resolved };
}

function applyLiveUpdate(
  d: AgentsData,
  e: Extract<DaemonEvent, { kind: 'agentUpdate' }>,
): [AgentsData, AgentId | null] {
  const seen = { ...d.lastSeen, [e.id]: Math.max(d.lastSeen[e.id] ?? 0, e.at) };
  const slot = d.transcripts[e.id];
  // Transcripts are only kept for agents whose detail was opened.
  if (slot === undefined || slot.status === 'missing') return [{ ...d, lastSeen: seen }, null];
  const rec: AgentUpdateRecord = {
    seq: e.seq,
    at: e.at,
    update: e.update,
    ...(e.truncated === true ? { truncated: true } : {}),
  };
  const put = (s: TranscriptSlot): AgentsData => ({
    ...d,
    lastSeen: seen,
    transcripts: { ...d.transcripts, [e.id]: s },
  });
  const buffer = (s: TranscriptSlot): TranscriptSlot => ({
    ...s,
    // Bounded like the daemon's ring; the catch-up fetch restores anything dropped here.
    pending: [...s.pending, rec].slice(-TRANSCRIPT_MAX_UPDATES),
  });
  if (slot.status !== 'ready' || slot.refetching) {
    if (rec.seq <= slot.t.lastSeq) return [{ ...d, lastSeen: seen }, null];
    return [put(buffer(slot)), null];
  }
  if (rec.seq <= slot.t.lastSeq) return [{ ...d, lastSeen: seen }, null]; // duplicate / stale
  if (rec.seq === slot.t.lastSeq + 1) return [put({ ...slot, t: applyUpdate(slot.t, rec) }), null];
  // Gap: hold the update and fetch what is missing.
  return [put({ ...buffer(slot), refetching: true }), e.id];
}

/** Folds one daemon event. Session events are ignored (see store/app.ts). */
export function reduceEvent(d: AgentsData, e: DaemonEvent, now: number): [AgentsData, Effects] {
  switch (e.kind) {
    case 'agentCreated':
      // Already known from the `agent.create` reply, possibly with newer status events applied.
      if (d.agents[e.info.id] !== undefined) return [d, NO_EFFECTS];
      return [
        {
          ...d,
          agents: { ...d.agents, [e.info.id]: e.info },
          lastSeen: { ...d.lastSeen, [e.info.id]: now },
        },
        NO_EFFECTS,
      ];
    case 'agentStatusChanged': {
      const info = d.agents[e.id];
      if (info === undefined) return [d, NO_EFFECTS];
      const next: AgentInfo = { ...info, status: e.status };
      if (e.activity !== undefined) next.activity = e.activity;
      else delete next.activity;
      // The event carries the agent's current lastError; absent means it has none.
      if (e.lastError !== undefined) next.lastError = e.lastError;
      else delete next.lastError;
      return [
        {
          ...d,
          agents: { ...d.agents, [e.id]: next },
          lastSeen: { ...d.lastSeen, [e.id]: now },
        },
        NO_EFFECTS,
      ];
    }
    case 'agentUpdate': {
      const [next, refetch] = applyLiveUpdate(d, e);
      return [next, refetch === null ? NO_EFFECTS : { ...NO_EFFECTS, refetch: [refetch] }];
    }
    case 'agentRemoved': {
      const slot = d.transcripts[e.id];
      return [
        {
          ...d,
          agents: omit(d.agents, e.id),
          lastSeen: omit(d.lastSeen, e.id),
          transcripts:
            slot === undefined
              ? d.transcripts
              : { ...d.transcripts, [e.id]: { ...slot, status: 'missing' } },
          inbox: d.inbox.filter((i) => i.agentId !== e.id),
        },
        NO_EFFECTS,
      ];
    }
    case 'inboxItemAdded': {
      if (d.inbox.some((i) => i.id === e.item.id)) return [d, NO_EFFECTS];
      return [
        { ...d, inbox: sortInbox([...d.inbox, e.item]) },
        { ...NO_EFFECTS, added: [e.item] },
      ];
    }
    case 'inboxItemResolved': {
      const item = d.inbox.find((i) => i.id === e.itemId);
      if (item === undefined) return [d, NO_EFFECTS];
      const inbox = d.inbox.filter((i) => i.id !== e.itemId);
      if (e.by === 'user') return [{ ...d, inbox }, NO_EFFECTS];
      const note: ResolvedNote = { item, outcome: e.outcome, by: e.by, at: now };
      return [
        { ...d, inbox, resolved: [...d.resolved, note] },
        { ...NO_EFFECTS, expire: true },
      ];
    }
    case 'sessionCreated':
    case 'sessionExited':
    case 'sessionClosed':
    case 'sessionTitleChanged':
    case 'sessionCwdChanged':
    case 'sessionDetached':
      return [d, NO_EFFECTS];
    case 'projectAdded':
    case 'projectRemoved':
    case 'worktreeAdded':
    case 'worktreeRemoved':
    case 'worktreeUpdated':
    case 'recorderRunChanged':
    case 'recorderStepAdded':
    case 'recorderStepUpdated':
      // Folded by the workspace store (sidebar).
      return [d, NO_EFFECTS];
    case 'resync':
      // Reloading is a side effect: agents/controller.ts handles it (`resyncTopics`).
      return [d, NO_EFFECTS];
  }
}

// ---------------------------------------------------------------------------------------------
// Store

interface AgentsStore extends AgentsData {
  readonly harnesses: readonly HarnessInfo[] | null;
  readonly newAgentOpen: boolean;
  /** Inbox item the inbox shortcuts act on (defaults to the oldest). */
  readonly inboxSelected: string | null;
  /** Items with an `inbox.respond` in flight, and the last error per item. */
  readonly responding: Readonly<Record<string, true>>;
  readonly respondError: Readonly<Record<string, string>>;
  /** View chosen per agent pane (by agent id; one pane per agent). */
  readonly agentView: Readonly<Record<string, AgentView>>;
  /** Agent whose Remove dialog is open. */
  readonly removeTarget: string | null;
  /** Applies a pure reducer to the data part. */
  apply(fn: (d: AgentsData) => AgentsData): void;
  /** Folds an event and returns the effects the controller must perform. */
  applyEvent(e: DaemonEvent, now: number): Effects;
  setHarnesses(list: readonly HarnessInfo[] | null): void;
  setNewAgentOpen(open: boolean): void;
  selectInbox(id: string | null): void;
  setResponding(id: string, on: boolean, error?: string): void;
  setAgentView(agentId: string, view: AgentView): void;
  setRemoveTarget(agentId: string | null): void;
}

function dataOf(s: AgentsStore): AgentsData {
  return {
    agents: s.agents,
    listLoaded: s.listLoaded,
    lastSeen: s.lastSeen,
    transcripts: s.transcripts,
    inbox: s.inbox,
    inboxLoaded: s.inboxLoaded,
    resolved: s.resolved,
  };
}

export const useAgents = create<AgentsStore>()((set, get) => ({
  ...EMPTY_AGENTS,
  harnesses: null,
  newAgentOpen: false,
  inboxSelected: null,
  responding: {},
  respondError: {},
  agentView: {},
  removeTarget: null,
  apply: (fn) => {
    set((s) => fn(dataOf(s)));
  },
  applyEvent: (e, now) => {
    const [next, effects] = reduceEvent(dataOf(get()), e, now);
    set(next);
    return effects;
  },
  setHarnesses: (harnesses) => {
    set({ harnesses });
  },
  setNewAgentOpen: (newAgentOpen) => {
    set({ newAgentOpen });
  },
  selectInbox: (inboxSelected) => {
    set({ inboxSelected });
  },
  setAgentView: (agentId, view) => {
    set((s) => ({ agentView: { ...s.agentView, [agentId]: view } }));
  },
  setRemoveTarget: (removeTarget) => {
    set({ removeTarget });
  },
  setResponding: (id, on, error) => {
    set((s) => ({
      responding: on ? { ...s.responding, [id]: true } : omit(s.responding, id),
      respondError:
        error !== undefined ? { ...s.respondError, [id]: error } : omit(s.respondError, id),
    }));
  },
}));

/** The inbox item the inbox shortcuts act on: the selected one if still pending, else the oldest. */
export function selectedInboxItem(s: {
  readonly inbox: readonly InboxItem[];
  readonly inboxSelected: string | null;
}): InboxItem | null {
  return s.inbox.find((i) => i.id === s.inboxSelected) ?? s.inbox[0] ?? null;
}
