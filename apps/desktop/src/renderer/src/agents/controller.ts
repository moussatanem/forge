// Side effects for the agents store: daemon calls (agent.*, inbox.*), event routing, catch-up
// fetches and desktop notifications. All state transitions stay in the pure reducers of
// store/agents.ts.
import {
  AGENT_GET_MAX_LIMIT,
  ErrorCode,
  type AgentCreateParams,
  type AgentGetResult,
  type AgentId,
  type AgentRemoveParams,
  type Event as DaemonEvent,
  type InboxDecision,
  type InboxItem,
  type Topic,
} from '@forge/protocol';
import type { ForgeBridge } from '../../../shared/bridge';
import { call, DaemonError } from '../daemon';
import type { SplitDirection } from '../layout/tree';
import { openAgentTab } from '../sidebar/controller';
import { errorText, gitErrorOf } from './errors';
import type { AgentView } from './format';
import {
  beginRefetch,
  beginTranscript,
  expireResolved,
  failHistory,
  loadAgentList,
  loadHistory,
  loadInbox,
  NO_EFFECTS,
  RESOLVED_NOTE_MS,
  selectedInboxItem,
  useAgents,
  type Effects,
} from '../store/agents';
import { useApp } from '../store/app';

export interface AgentDeps {
  readonly bridge: ForgeBridge;
  readonly now: () => number;
  /** True when the app window has focus (no notification then). */
  readonly isFocused: () => boolean;
}

let deps: AgentDeps | null = null;

/** Sets the bridge and clocks used by the controller (the app at startup, tests directly). */
export function configureAgents(d: AgentDeps): void {
  deps = d;
}

function need(): AgentDeps {
  if (deps === null) throw new Error('agents controller not configured');
  return deps;
}

/** Upper bound on `agent.get` pages per fetch (the daemon retains at most a few pages). */
export const MAX_GET_PAGES = 64;

/**
 * Reads every retained update after `since` (all of them when undefined), one `agent.get` page
 * (`limit`) at a time until `more` is false, and returns them as one result with the last page's
 * info. Pages are folded at once, so a half-loaded transcript is never shown as ready.
 */
export async function fetchAllUpdates(
  id: AgentId,
  since: number | undefined,
  bridge: ForgeBridge,
): Promise<AgentGetResult> {
  const updates: AgentGetResult['updates'] = [];
  let sinceSeq = since !== undefined && since > 0 ? since : undefined;
  for (let page = 0; ; page++) {
    const res = await call(
      'agent.get',
      sinceSeq !== undefined
        ? { id, sinceSeq, limit: AGENT_GET_MAX_LIMIT }
        : { id, limit: AGENT_GET_MAX_LIMIT },
      bridge,
    );
    updates.push(...res.updates);
    // Stop on the last page, and never loop on a cursor that does not move.
    if (!res.more || res.nextSeq <= (sinceSeq ?? 0) || page + 1 >= MAX_GET_PAGES) {
      return { ...res, updates, more: false };
    }
    sinceSeq = res.nextSeq;
  }
}

/** Fetches what is missing from a transcript (or all of it on first open). */
async function fetchTranscript(id: AgentId): Promise<void> {
  const { bridge } = need();
  const slot = useAgents.getState().transcripts[id];
  const since = slot?.status === 'ready' ? slot.t.lastSeq : undefined;
  try {
    const res = await fetchAllUpdates(id, since, bridge);
    useAgents.getState().apply((d) => loadHistory(d, id, res));
  } catch (err) {
    const missing = err instanceof DaemonError && err.code === ErrorCode.AgentNotFound;
    useAgents.getState().apply((d) => failHistory(d, id, missing, errorText(err)));
  }
}

/** Loads an agent's transcript if not loaded yet (detail pane mounted). */
export function openTranscript(id: AgentId): Promise<void> {
  const before = useAgents.getState().transcripts[id];
  if (before !== undefined && before.status !== 'error') return Promise.resolve();
  useAgents.getState().apply((d) => beginTranscript(d, id));
  return fetchTranscript(id);
}

/** Catch-up fetch after a gap or a reconnect. */
export function refetchTranscript(id: AgentId): Promise<void> {
  const slot = useAgents.getState().transcripts[id];
  if (slot === undefined || slot.status === 'missing') return Promise.resolve();
  useAgents.getState().apply((d) => beginRefetch(d, id));
  return fetchTranscript(id);
}

/** Reloads the agent list, then catches up every open transcript (paged `agent.get`). */
async function reloadAgents(): Promise<void> {
  const { bridge, now } = need();
  const list = await call('agent.list', {}, bridge);
  useAgents.getState().apply((d) => loadAgentList(d, list, now()));
  const open = Object.entries(useAgents.getState().transcripts)
    .filter(([, slot]) => slot.status !== 'missing')
    .map(([id]) => id);
  await Promise.all(
    open.map((id) => {
      const slot = useAgents.getState().transcripts[id];
      return slot?.status === 'ready' ? refetchTranscript(id) : fetchTranscript(id);
    }),
  );
}

/**
 * Reloads the inbox. With `notify`, items that were not known before (their `inboxItemAdded`
 * was lost) get the usual delayed desktop notification.
 */
async function reloadInbox(notify: boolean): Promise<void> {
  const items = await call('inbox.list', {}, need().bridge);
  const known = new Set(useAgents.getState().inbox.map((i) => i.id));
  useAgents.getState().apply((d) => loadInbox(d, items));
  if (notify) perform({ ...NO_EFFECTS, added: items.filter((i) => !known.has(i.id)) });
}

/**
 * After every handshake (first connect and reconnects): reload agents and the inbox, then catch
 * up every open transcript. Events missed while disconnected are recovered this way.
 */
export async function refreshAgents(): Promise<void> {
  await Promise.all([reloadAgents(), reloadInbox(false)]);
}

/**
 * The daemon dropped events of `topics` for this connection (`resync` event): reload them.
 * `sessions` is reloaded by the caller (sync.ts) since it belongs to the terminal side.
 */
export async function resyncAgentTopics(topics: readonly Topic[]): Promise<void> {
  const jobs: Promise<void>[] = [];
  if (topics.includes('agents')) jobs.push(reloadAgents());
  if (topics.includes('inbox')) jobs.push(reloadInbox(true));
  await Promise.all(jobs);
}

/**
 * Grace period before notifying: an item an always-allow rule answers arrives as added then
 * resolved right away, and must not notify.
 */
export const NOTIFY_DELAY_MS = 300;

function notifyItem(item: InboxItem): void {
  const { bridge, isFocused } = need();
  if (isFocused()) return;
  if (!useAgents.getState().inbox.some((i) => i.id === item.id)) return;
  const agent = useAgents.getState().agents[item.agentId];
  bridge.notify({
    title: item.kind === 'permission' ? 'Approval needed' : 'Agent needs attention',
    body: `${agent?.name ?? 'Agent'}: ${item.title}`,
  });
}

function perform(effects: Effects): void {
  for (const id of effects.refetch) void refetchTranscript(id);
  for (const item of effects.added) {
    setTimeout(() => {
      notifyItem(item);
    }, NOTIFY_DELAY_MS);
  }
  if (effects.expire) {
    setTimeout(() => {
      const t = need().now();
      useAgents.getState().apply((d) => expireResolved(d, t));
    }, RESOLVED_NOTE_MS + 50);
  }
}

/** Folds a daemon event into the agents store and runs its effects. */
export function handleAgentEvent(e: DaemonEvent): void {
  perform(useAgents.getState().applyEvent(e, need().now()));
}

// ---------------------------------------------------------------------------------------------
// User actions

/** Increases per `agent.harnesses` call; only the newest call's reply is applied. */
let harnessesCall = 0;

/**
 * Detects harnesses. Replies may come back in any order (the daemon handles requests
 * concurrently), so a reply older than the latest request is dropped instead of overwriting it.
 */
export function listHarnesses(refresh = false): Promise<void> {
  const mine = ++harnessesCall;
  return call('agent.harnesses', refresh ? { refresh } : {}, need().bridge).then((list) => {
    if (mine === harnessesCall) useAgents.getState().setHarnesses(list);
  });
}

export async function createAgent(params: AgentCreateParams): Promise<AgentId> {
  const info = await call('agent.create', params, need().bridge);
  // The agentCreated event may arrive after the reply; the reply is authoritative.
  useAgents.getState().apply((d) =>
    d.agents[info.id] !== undefined
      ? d
      : {
          ...d,
          agents: { ...d.agents, [info.id]: info },
          lastSeen: { ...d.lastSeen, [info.id]: need().now() },
        },
  );
  return info.id;
}

export async function promptAgent(id: AgentId, text: string): Promise<void> {
  await call('agent.prompt', { id, text }, need().bridge);
}

export async function cancelAgent(id: AgentId): Promise<void> {
  await call('agent.cancel', { id }, need().bridge);
}

export async function stopAgent(id: AgentId, force = false): Promise<void> {
  await call('agent.stop', force ? { id, force } : { id }, need().bridge);
}

export interface RemoveOptions {
  /** Also remove the agent's worktree (its branch is kept). */
  readonly removeWorktree?: boolean;
  /** With `removeWorktree`: discard uncommitted changes. */
  readonly force?: boolean;
}

/** `agent.remove` parameters; `force` only means something with `removeWorktree`. */
export function removeParams(id: AgentId, opts: RemoveOptions = {}): AgentRemoveParams {
  if (opts.removeWorktree !== true) return { id };
  return opts.force === true
    ? { id, removeWorktree: true, force: true }
    : { id, removeWorktree: true };
}

/**
 * Outcome of a removal: done, or refused because the worktree has uncommitted changes (the
 * agent stays; retry with `force` to discard `dirty`).
 */
export type RemoveResult =
  { readonly kind: 'removed' } | { readonly kind: 'dirty'; readonly files: readonly string[] };

export async function removeAgent(id: AgentId, opts: RemoveOptions = {}): Promise<RemoveResult> {
  try {
    await call('agent.remove', removeParams(id, opts), need().bridge);
    return { kind: 'removed' };
  } catch (err) {
    const dirty = gitErrorOf(err)?.dirty;
    if (opts.removeWorktree === true && opts.force !== true && dirty !== undefined) {
      return { kind: 'dirty', files: dirty };
    }
    throw err;
  }
}

/** Answers an inbox item. The item disappears when the daemon reports it resolved. */
export async function respondInbox(itemId: string, decision: InboxDecision): Promise<void> {
  const store = useAgents.getState();
  if (store.responding[itemId] === true) return;
  store.setResponding(itemId, true);
  try {
    await call('inbox.respond', { itemId, decision }, need().bridge);
    useAgents.getState().setResponding(itemId, false);
  } catch (err) {
    useAgents.getState().setResponding(itemId, false, errorText(err));
  }
}

/**
 * Opens (or focuses) an agent's tab in its workspace (D-047), switching to that workspace, and
 * shows the terminals area; `view` picks the pane's view (terminal agents only have a terminal
 * view).
 */
export function showAgent(
  agentId: AgentId,
  where: 'tab' | SplitDirection = 'tab',
  view?: AgentView,
): void {
  if (view !== undefined) useAgents.getState().setAgentView(agentId, view);
  openAgentTab(agentId, { where });
  // Overlays would hide the pane that was just opened.
  useApp.getState().setControlRoomOpen(false);
  useApp.getState().setInboxOpen(false);
}

/** Inbox shortcut target: the selected (or oldest) pending item, only while the slide-over shows. */
export function inboxTarget(): InboxItem | null {
  if (!useApp.getState().inboxOpen) return null;
  return selectedInboxItem(useAgents.getState());
}
