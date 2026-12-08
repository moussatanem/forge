import {
  AGENT_GET_MAX_LIMIT,
  ErrorCode,
  type AgentGetResult,
  type AgentUpdateRecord,
  type MethodName,
} from '@forge/protocol';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { findAgentPane, EMPTY_LAYOUT } from '../layout/tree';
import { EMPTY_AGENTS, useAgents } from '../store/agents';
import { useApp } from '../store/app';
import { useLayout } from '../store/layout';
import { FakeBridge, FakeRpcError, flushPromises } from '../testing/fake-bridge';
import { must } from '../testing/must';
import {
  AGENTS,
  DEMO_AGENT,
  DEMO_GET,
  HARNESSES,
  INBOX,
  WORKTREE_AGENT,
} from '../testing/fixtures';
import { errorText } from './errors';
import {
  configureAgents,
  createAgent,
  handleAgentEvent,
  inboxTarget,
  NOTIFY_DELAY_MS,
  openTranscript,
  listHarnesses,
  MAX_GET_PAGES,
  refreshAgents,
  removeAgent,
  resyncAgentTopics,
  respondInbox,
  showAgent,
} from './controller';

const ID = DEMO_AGENT.id;
/** Page size of the fake `agent.get`, small so paging is exercised. */
const PAGE = 6;
const LIMIT = AGENT_GET_MAX_LIMIT;

/** Answers `agent.get` like the daemon: `sinceSeq` cursor, pages of at most `PAGE` updates. */
function pagedGet(all: readonly AgentUpdateRecord[], params: unknown): AgentGetResult {
  const p = params as { sinceSeq?: number; limit?: number };
  const since = p.sinceSeq ?? 0;
  const after = all.filter((u) => u.seq > since);
  const updates = after.slice(0, Math.min(PAGE, p.limit ?? LIMIT));
  return {
    info: DEMO_AGENT,
    updates,
    more: after.length > updates.length,
    nextSeq: updates.at(-1)?.seq ?? since,
  };
}

let focused = true;
let handler: (method: MethodName, params: unknown) => unknown;
let bridge: FakeBridge;

function defaultHandler(method: MethodName, params: unknown): unknown {
  switch (method) {
    case 'agent.list':
      return AGENTS;
    case 'inbox.list':
      return INBOX;
    case 'agent.get':
      return pagedGet(DEMO_GET.updates, params);
    case 'inbox.respond':
    case 'agent.prompt':
      return null;
    case 'agent.create':
      return { ...DEMO_AGENT, id: 'new-agent' };
    default:
      return undefined;
  }
}

beforeEach(() => {
  useAgents.setState({ ...EMPTY_AGENTS, responding: {}, respondError: {}, inboxSelected: null });
  useLayout.setState({ layout: EMPTY_LAYOUT, restored: true });
  useApp.setState({ controlRoomOpen: false, inboxOpen: false });
  focused = true;
  handler = defaultHandler;
  bridge = new FakeBridge((m, p) => handler(m, p));
  configureAgents({ bridge, now: () => 50_000, isFocused: () => focused });
});

describe('agents controller', () => {
  it('loads agents and the inbox on connect', async () => {
    await refreshAgents();
    const s = useAgents.getState();
    expect(Object.keys(s.agents)).toHaveLength(AGENTS.length);
    expect(s.listLoaded && s.inboxLoaded).toBe(true);
    expect(s.inbox.map((i) => i.id)).toEqual(
      [...INBOX].sort((a, b) => a.blockedSince - b.blockedSince).map((i) => i.id),
    );
  });

  it('loads a transcript once, then catches up with sinceSeq after a reconnect', async () => {
    await refreshAgents();
    await openTranscript(ID);
    await openTranscript(ID);
    // 15 updates in pages of 6: three calls, folded at once.
    expect(bridge.callsOf('agent.get')).toEqual([
      { id: ID, limit: LIMIT },
      { id: ID, sinceSeq: 6, limit: LIMIT },
      { id: ID, sinceSeq: 12, limit: LIMIT },
    ]);
    expect(useAgents.getState().transcripts[ID]?.t.lastSeq).toBe(15);
    expect(useAgents.getState().transcripts[ID]?.t.entries.some((e) => e.kind === 'gap')).toBe(
      false,
    );

    // Reconnect: list and inbox are fetched again and open transcripts catch up.
    bridge.calls.length = 0;
    await refreshAgents();
    expect(bridge.calls.map((c) => c.method).sort()).toEqual([
      'agent.get',
      'agent.list',
      'inbox.list',
    ]);
    expect(bridge.callsOf('agent.get')).toEqual([{ id: ID, sinceSeq: 15, limit: LIMIT }]);
  });

  it('stops paging when the cursor does not move or after MAX_GET_PAGES', async () => {
    await refreshAgents();
    handler = (m, p) =>
      m === 'agent.get'
        ? { info: DEMO_AGENT, updates: [], more: true, nextSeq: 0 }
        : defaultHandler(m, p);
    await openTranscript(ID);
    expect(bridge.callsOf('agent.get')).toHaveLength(1);
    expect(useAgents.getState().transcripts[ID]?.status).toBe('ready');

    let n = 0;
    handler = (m, p) => {
      if (m !== 'agent.get') return defaultHandler(m, p);
      n += 1;
      const rec = { seq: n, at: n, update: { kind: 'agentMessageChunk', text: 'x' } };
      return { info: DEMO_AGENT, updates: [rec], more: true, nextSeq: n };
    };
    useAgents.setState({ transcripts: {} });
    bridge.calls.length = 0;
    await openTranscript(ID);
    expect(bridge.callsOf('agent.get')).toHaveLength(MAX_GET_PAGES);
    expect(useAgents.getState().transcripts[ID]?.t.lastSeq).toBe(MAX_GET_PAGES);
  });

  it('refetches after a gap in live updates', async () => {
    await refreshAgents();
    await openTranscript(ID);
    handler = (m, p) =>
      m === 'agent.get'
        ? pagedGet(
            [16, 17].map((seq) => ({
              seq,
              at: seq,
              update: { kind: 'agentMessageChunk', text: String(seq) },
            })),
            p,
          )
        : defaultHandler(m, p);
    handleAgentEvent({
      kind: 'agentUpdate',
      id: ID,
      seq: 18,
      at: 18,
      update: { kind: 'agentMessageChunk', text: '18' },
    });
    await flushPromises();
    expect(bridge.callsOf('agent.get').at(-1)).toEqual({ id: ID, sinceSeq: 15, limit: LIMIT });
    const t = useAgents.getState().transcripts[ID]?.t;
    expect(t?.lastSeq).toBe(18);
    expect(t?.entries.at(-1)).toMatchObject({ kind: 'message', text: '161718' });
  });

  it('marks the transcript missing when the agent is gone', async () => {
    handler = (m, p) => {
      if (m === 'agent.get') {
        throw new FakeRpcError({ code: ErrorCode.AgentNotFound, message: 'agent not found' });
      }
      return defaultHandler(m, p);
    };
    await openTranscript('ghost');
    expect(useAgents.getState().transcripts['ghost']?.status).toBe('missing');
  });

  it('marks open transcripts missing when the daemon restarted without them', async () => {
    await refreshAgents();
    await openTranscript(ID);
    handler = (m, p) =>
      m === 'agent.list' ? [WORKTREE_AGENT] : m === 'inbox.list' ? [] : defaultHandler(m, p);
    await refreshAgents();
    expect(useAgents.getState().transcripts[ID]?.status).toBe('missing');
    // Only the first open's three pages: nothing is fetched for a missing agent.
    expect(bridge.callsOf('agent.get')).toHaveLength(3);
  });

  it('notifies about new inbox items only while unfocused and still pending', async () => {
    await refreshAgents();
    vi.useFakeTimers();
    try {
      const item = { ...must(INBOX[0]), id: 'fresh' };
      handleAgentEvent({ kind: 'inboxItemAdded', item });
      vi.advanceTimersByTime(NOTIFY_DELAY_MS);
      expect(bridge.notes).toEqual([]);
      focused = false;
      handleAgentEvent({ kind: 'inboxItemAdded', item: { ...item, id: 'fresh-2' } });
      // Answered by an always-allow rule right away: no notification.
      handleAgentEvent({ kind: 'inboxItemAdded', item: { ...item, id: 'ruled' } });
      handleAgentEvent({
        kind: 'inboxItemResolved',
        itemId: 'ruled',
        outcome: { kind: 'decision', decision: 'allowOnce' },
        by: 'rule',
      });
      expect(bridge.notes).toEqual([]);
      vi.advanceTimersByTime(NOTIFY_DELAY_MS);
      expect(bridge.notes).toEqual([
        { title: 'Approval needed', body: 'Demo agent: Run make test' },
      ]);
    } finally {
      vi.useRealTimers();
    }
  });

  it('responds to inbox items once at a time and keeps errors per item', async () => {
    await refreshAgents();
    const id = must(INBOX[0]).id;
    await Promise.all([respondInbox(id, 'allowOnce'), respondInbox(id, 'allowOnce')]);
    expect(bridge.callsOf('inbox.respond')).toEqual([{ itemId: id, decision: 'allowOnce' }]);
    expect(useAgents.getState().responding).toEqual({});

    handler = (m, p) => {
      if (m === 'inbox.respond') {
        throw new FakeRpcError({ code: ErrorCode.InvalidParams, message: 'already resolved' });
      }
      return defaultHandler(m, p);
    };
    await respondInbox(id, 'reject');
    expect(useAgents.getState().respondError[id]).toBe('already resolved');
  });

  it('inbox shortcuts only target items while the inbox shows', async () => {
    await refreshAgents();
    expect(inboxTarget()).toBeNull();
    useApp.setState({ inboxOpen: true });
    expect(inboxTarget()?.agentId).toBe(WORKTREE_AGENT.id);
  });

  it('creates an agent and opens its pane', async () => {
    const id = await createAgent({
      harnessId: 'demo',
      location: { kind: 'dir', path: '/tmp/x' },
      prompt: 'demo',
    });
    expect(useAgents.getState().agents[id]?.name).toBe('Demo agent');
    showAgent(id);
    expect(useApp.getState().inboxOpen).toBe(false);
    expect(findAgentPane(useLayout.getState().layout, id)).not.toBeNull();
    // Opening again focuses the same pane instead of adding a tab.
    showAgent(id);
    expect(useLayout.getState().layout.tabs).toHaveLength(1);
  });

  it('reports a dirty worktree, then removes it with force', async () => {
    const dirty = ['/wt/src/a.rs', '/wt/notes.txt'];
    handler = (method, params) => {
      if (method !== 'agent.remove') return defaultHandler(method, params);
      const p = params as { force?: boolean };
      if (p.force === true) return null;
      throw new FakeRpcError({
        code: ErrorCode.GitError,
        message: 'worktree has uncommitted changes',
        data: { dirty },
      });
    };
    expect(await removeAgent(WORKTREE_AGENT.id, { removeWorktree: true })).toEqual({
      kind: 'dirty',
      files: dirty,
    });
    expect(await removeAgent(WORKTREE_AGENT.id, { removeWorktree: true, force: true })).toEqual({
      kind: 'removed',
    });
    expect(bridge.callsOf('agent.remove')).toEqual([
      { id: WORKTREE_AGENT.id, removeWorktree: true },
      { id: WORKTREE_AGENT.id, removeWorktree: true, force: true },
    ]);
    // Without removeWorktree, force is never sent; other errors are thrown.
    handler = (method, params) => {
      if (method !== 'agent.remove') return defaultHandler(method, params);
      throw new FakeRpcError({ code: ErrorCode.AgentNotFound, message: 'agent not found' });
    };
    await expect(removeAgent(WORKTREE_AGENT.id, { force: true })).rejects.toThrow(
      'agent not found',
    );
    expect(bridge.callsOf('agent.remove').at(-1)).toEqual({ id: WORKTREE_AGENT.id });
  });

  it('resync reloads only the listed topics and notifies inbox items it missed', async () => {
    await refreshAgents();
    await openTranscript(ID);
    bridge.calls.length = 0;
    await resyncAgentTopics(['sessions']);
    expect(bridge.calls).toEqual([]);

    const missed = { ...must(INBOX[0]), id: 'missed' };
    handler = (m, p) => (m === 'inbox.list' ? [...INBOX, missed] : defaultHandler(m, p));
    focused = false;
    vi.useFakeTimers();
    try {
      await resyncAgentTopics(['inbox']);
      expect(bridge.calls.map((c) => c.method)).toEqual(['inbox.list']);
      expect(useAgents.getState().inbox.some((i) => i.id === 'missed')).toBe(true);
      vi.advanceTimersByTime(NOTIFY_DELAY_MS);
      // Only the item that was not known before.
      expect(bridge.notes).toHaveLength(1);
    } finally {
      vi.useRealTimers();
    }

    bridge.calls.length = 0;
    await resyncAgentTopics(['agents', 'inbox']);
    expect(bridge.calls.map((c) => c.method).sort()).toEqual([
      'agent.get',
      'agent.list',
      'inbox.list',
    ]);
    expect(bridge.callsOf('agent.get')).toEqual([{ id: ID, sinceSeq: 15, limit: LIMIT }]);
  });

  it('applies only the newest agent.harnesses reply, whatever the reply order', async () => {
    const waiting: ((v: unknown) => void)[] = [];
    bridge.rpc = (method: MethodName) => {
      bridge.calls.push({ method, params: {} });
      return new Promise((resolve) => {
        waiting.push((result) => {
          resolve({ ok: true, result } as never);
        });
      });
    };
    const first = listHarnesses();
    const second = listHarnesses(true);
    must(waiting[1])([HARNESSES[0]]);
    await second;
    must(waiting[0])(HARNESSES);
    await first;
    expect(useAgents.getState().harnesses?.map((h) => h.id)).toEqual([must(HARNESSES[0]).id]);
  });

  it('keeps an agent whatever order its create reply and agentCreated event arrive in', async () => {
    const info = { ...DEMO_AGENT, id: 'new-agent' };
    handleAgentEvent({ kind: 'agentCreated', info });
    handleAgentEvent({ kind: 'agentStatusChanged', id: 'new-agent', status: 'working' });
    await createAgent({ harnessId: 'demo', location: { kind: 'dir', path: '/tmp/x' } });
    // The reply (older status) does not overwrite what the events already said.
    expect(useAgents.getState().agents['new-agent']?.status).toBe('working');
  });

  it('shows a LimitExceeded reply as an error', async () => {
    handler = (m, p) => {
      if (m === 'agent.create') {
        throw new FakeRpcError({ code: ErrorCode.LimitExceeded, message: 'too many agents' });
      }
      return defaultHandler(m, p);
    };
    const err: unknown = await createAgent({
      harnessId: 'demo',
      location: { kind: 'dir', path: '/tmp/x' },
    }).catch((e: unknown) => e);
    expect(errorText(err)).toBe('Limit reached: too many agents');
  });

  it('go to agent from the inbox asks for the terminal view', () => {
    showAgent('pty-agent', 'tab', 'terminal');
    expect(useAgents.getState().agentView['pty-agent']).toBe('terminal');
    expect(findAgentPane(useLayout.getState().layout, 'pty-agent')).not.toBeNull();
    expect(useApp.getState().inboxOpen).toBe(false);
  });
});
