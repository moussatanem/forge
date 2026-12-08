import type { AgentUpdate, AgentUpdateRecord, Event as DaemonEvent } from '@forge/protocol';
import { describe, expect, it } from 'vitest';
import {
  AGENTS,
  DEMO_AGENT,
  DEMO_GET,
  DEMO_HISTORY,
  getResult,
  IDLE_AGENT,
  INBOX,
  WORKTREE_AGENT,
} from '../testing/fixtures';
import {
  agentOrder,
  appendRecords,
  applyUpdate,
  beginRefetch,
  beginTranscript,
  EMPTY_AGENTS,
  EMPTY_TRANSCRIPT,
  expireResolved,
  failHistory,
  loadAgentList,
  loadHistory,
  loadInbox,
  NO_EFFECTS,
  reduceEvent,
  RESOLVED_NOTE_MS,
  selectedInboxItem,
  STDERR_MAX_CHARS,
  type AgentsData,
  type Transcript,
  type TranscriptSlot,
} from './agents';
import { must } from '../testing/must';

const ID = DEMO_AGENT.id;

function r(seq: number, update: AgentUpdate): AgentUpdateRecord {
  return { seq, at: 1000 + seq, update };
}

function live(seq: number, update: AgentUpdate, id = ID): DaemonEvent {
  return { kind: 'agentUpdate', id, seq, at: 1000 + seq, update };
}

function chunk(text: string): AgentUpdate {
  return { kind: 'agentMessageChunk', text };
}

function fold(t: Transcript, recs: AgentUpdateRecord[]): Transcript {
  return recs.reduce(applyUpdate, t);
}

/** State with the demo agent listed and its transcript loaded up to `upTo`. */
function loaded(upTo = 3): AgentsData {
  let d = loadAgentList(EMPTY_AGENTS, AGENTS, 5000);
  d = beginTranscript(d, ID);
  return loadHistory(
    d,
    ID,
    getResult(
      DEMO_AGENT,
      [1, 2, 3].filter((s) => s <= upTo).map((s) => r(s, chunk(String(s)))),
    ),
  );
}

function slot(d: AgentsData, id = ID): TranscriptSlot {
  const s = d.transcripts[id];
  if (s === undefined) throw new Error('no slot');
  return s;
}

describe('transcript updates', () => {
  it('merges consecutive message and thought chunks, but not across kinds', () => {
    const t = fold(EMPTY_TRANSCRIPT, [
      r(1, { kind: 'userMessage', text: 'hi' }),
      r(2, { kind: 'thoughtChunk', text: 'a' }),
      r(3, { kind: 'thoughtChunk', text: 'b' }),
      r(4, chunk('Hello ')),
      r(5, chunk('world')),
      r(6, { kind: 'thoughtChunk', text: 'c' }),
      r(7, chunk('!')),
    ]);
    expect(t.entries.map((e) => [e.kind, 'text' in e ? e.text : ''])).toEqual([
      ['user', 'hi'],
      ['thought', 'ab'],
      ['message', 'Hello world'],
      ['thought', 'c'],
      ['message', '!'],
    ]);
    expect(t.lastSeq).toBe(7);
    // Merged entries keep the key of their first chunk (stable React keys).
    expect(t.entries[2]?.key).toBe('4');
  });

  it('merges tool call updates field by field and replaces lists', () => {
    const t = fold(EMPTY_TRANSCRIPT, [
      r(1, {
        kind: 'toolCall',
        toolCallId: 'c1',
        title: 'Edit a',
        toolKind: 'edit',
        status: 'pending',
        locations: [{ path: '/w/a' }],
        content: [{ kind: 'text', text: 'one' }],
      }),
      r(2, { kind: 'toolCallUpdate', toolCallId: 'c1', status: 'inProgress' }),
      r(3, {
        kind: 'toolCallUpdate',
        toolCallId: 'c1',
        content: [{ kind: 'diff', path: '/w/a', newText: 'x\n' }],
      }),
    ]);
    expect(t.toolCalls['c1']).toEqual({
      toolCallId: 'c1',
      title: 'Edit a',
      toolKind: 'edit',
      status: 'inProgress',
      locations: [{ path: '/w/a' }],
      content: [{ kind: 'diff', path: '/w/a', newText: 'x\n' }],
    });
    // One card for the call, not one per update.
    expect(t.entries.filter((e) => e.kind === 'tool')).toHaveLength(1);
  });

  it('creates a card for an update about an unknown tool call', () => {
    const t = applyUpdate(
      EMPTY_TRANSCRIPT,
      r(1, { kind: 'toolCallUpdate', toolCallId: 'c9', title: 'Late', status: 'completed' }),
    );
    expect(t.toolCalls['c9']).toMatchObject({
      title: 'Late',
      status: 'completed',
      toolKind: 'other',
    });
    expect(t.entries).toEqual([{ kind: 'tool', key: '1', at: 1001, toolCallId: 'c9' }]);
  });

  it('does not duplicate the card when a tool call is re-announced', () => {
    const call: AgentUpdate = {
      kind: 'toolCall',
      toolCallId: 'c1',
      title: 'A',
      toolKind: 'read',
      status: 'pending',
      locations: [],
      content: [],
    };
    const t = fold(EMPTY_TRANSCRIPT, [r(1, call), r(2, { ...call, title: 'B' })]);
    expect(t.entries).toHaveLength(1);
    expect(t.toolCalls['c1']?.title).toBe('B');
  });

  it('replaces the plan and files, merges usage and caps stderr', () => {
    const t = fold(EMPTY_TRANSCRIPT, [
      r(1, { kind: 'plan', entries: [{ content: 'a', priority: 'low', status: 'pending' }] }),
      r(2, { kind: 'plan', entries: [{ content: 'b', priority: 'high', status: 'completed' }] }),
      r(3, { kind: 'filesChanged', paths: ['/w/a', '/w/b'] }),
      r(4, { kind: 'filesChanged', paths: ['/w/b'] }),
      r(5, { kind: 'usage', used: 10, size: 100 }),
      r(6, { kind: 'usage', used: 20 }),
      r(7, { kind: 'stderr', text: 'x'.repeat(STDERR_MAX_CHARS) }),
      r(8, { kind: 'stderr', text: 'tail' }),
    ]);
    expect(t.plan).toEqual([{ content: 'b', priority: 'high', status: 'completed' }]);
    expect(t.files).toEqual(['/w/b']);
    expect(t.usage).toEqual({ used: 20, size: 100 });
    expect(t.stderr).toHaveLength(STDERR_MAX_CHARS);
    expect(t.stderr.endsWith('tail')).toBe(true);
    // None of these add conversation rows.
    expect(t.entries).toEqual([]);
  });

  it('folds the fixture history into a readable conversation', () => {
    const t = appendRecords(EMPTY_TRANSCRIPT, DEMO_HISTORY);
    expect(t.lastSeq).toBe(15);
    expect(t.entries.map((e) => e.kind)).toEqual([
      'user',
      'thought',
      'message',
      'tool',
      'tool',
      'tool',
      'message',
      'tool',
    ]);
    expect(t.toolCalls['call-2']?.status).toBe('completed');
  });

  it('flags truncated text and tool calls, from history and live updates', () => {
    let t = fold(EMPTY_TRANSCRIPT, [
      { ...r(1, chunk('a')), truncated: true },
      r(2, chunk('b')),
      r(3, { kind: 'userMessage', text: 'hi' }),
      {
        ...r(4, {
          kind: 'toolCall',
          toolCallId: 'c1',
          title: 'Read',
          toolKind: 'read',
          status: 'pending',
          locations: [],
          content: [],
        }),
        truncated: true,
      },
    ]);
    expect(t.entries[0]).toMatchObject({ kind: 'message', text: 'ab', truncated: true });
    expect(t.entries[1]).not.toHaveProperty('truncated');
    expect(t.truncatedCalls).toEqual({ c1: true });

    let d = loaded();
    [d] = reduceEvent(
      d,
      { kind: 'agentUpdate', id: ID, seq: 4, at: 4, update: chunk('x'), truncated: true },
      0,
    );
    t = slot(d).t;
    expect(t.entries.at(-1)).toMatchObject({ kind: 'message', truncated: true });
  });

  it('appendRecords skips applied seqs and marks gaps', () => {
    let t = appendRecords(EMPTY_TRANSCRIPT, [r(3, chunk('c')), r(4, chunk('d'))]);
    expect(t.entries[0]).toEqual({ kind: 'gap', key: 'gap-1', from: 1, to: 2 });
    t = appendRecords(t, [r(4, chunk('dup')), r(6, chunk('f')), r(5, chunk('e'))]);
    expect(t.entries.map((e) => ('text' in e ? e.text : e.kind))).toEqual(['gap', 'cdef']);
    expect(t.lastSeq).toBe(6);
  });
});

describe('live updates by seq', () => {
  it('applies the next seq and ignores duplicates and stale ones', () => {
    let [d, fx] = reduceEvent(loaded(), live(4, chunk('4')), 0);
    expect(fx.refetch).toEqual([]);
    expect(slot(d).t.lastSeq).toBe(4);
    const before = slot(d).t;
    [d, fx] = reduceEvent(d, live(4, chunk('again')), 0);
    expect(fx.refetch).toEqual([]);
    [d, fx] = reduceEvent(d, live(2, chunk('old')), 0);
    expect(slot(d).t).toBe(before);
    expect(fx.refetch).toEqual([]);
  });

  it('holds updates after a gap, asks for a refetch once, then catches up', () => {
    let [d, fx] = reduceEvent(loaded(), live(6, chunk('6')), 0);
    expect(fx.refetch).toEqual([ID]);
    expect(slot(d).refetching).toBe(true);
    expect(slot(d).t.lastSeq).toBe(3);
    // While refetching, further updates are buffered without another refetch.
    [d, fx] = reduceEvent(d, live(7, chunk('7')), 0);
    expect(fx.refetch).toEqual([]);
    expect(slot(d).pending.map((p) => p.seq)).toEqual([6, 7]);
    // The catch-up returns 4..6; the buffered 7 is applied after it.
    d = loadHistory(
      d,
      ID,
      getResult(DEMO_AGENT, [r(4, chunk('4')), r(5, chunk('5')), r(6, chunk('6'))]),
    );
    const s = slot(d);
    expect(s.status).toBe('ready');
    expect(s.refetching).toBe(false);
    expect(s.pending).toEqual([]);
    expect(s.t.lastSeq).toBe(7);
    expect(s.t.entries).toEqual([{ kind: 'message', key: '1', at: 1001, text: '1234567' }]);
  });

  it('buffers updates that arrive before the first history load', () => {
    const d0 = beginTranscript(loadAgentList(EMPTY_AGENTS, AGENTS, 0), ID);
    const [d1, fx] = reduceEvent(d0, live(16, chunk(' more')), 0);
    expect(fx.refetch).toEqual([]);
    const d = loadHistory(d1, ID, DEMO_GET);
    expect(slot(d).t.lastSeq).toBe(16);
    expect(slot(d).t.entries.at(-1)).toMatchObject({ kind: 'message', text: ' more' });
    expect(slot(d).t.entries.at(-2)).toMatchObject({ kind: 'tool', toolCallId: 'call-4' });
  });

  it('does not keep transcripts for agents whose detail was never opened', () => {
    const d0 = loadAgentList(EMPTY_AGENTS, AGENTS, 0);
    const [d] = reduceEvent(d0, live(1, chunk('x'), WORKTREE_AGENT.id), 0);
    expect(d.transcripts).toEqual({});
    expect(d.lastSeen[WORKTREE_AGENT.id]).toBe(1001);
  });

  it('keeps newer status from events over an older agent.get snapshot', () => {
    let d = beginTranscript(loadAgentList(EMPTY_AGENTS, AGENTS, 0), ID);
    [d] = reduceEvent(d, { kind: 'agentStatusChanged', id: ID, status: 'idle' }, 1);
    d = loadHistory(d, ID, getResult({ ...DEMO_AGENT, status: 'working' }, []));
    expect(d.agents[ID]?.status).toBe('idle');
    // A late agentCreated does not reset it either.
    [d] = reduceEvent(d, { kind: 'agentCreated', info: { ...DEMO_AGENT, status: 'starting' } }, 2);
    expect(d.agents[ID]?.status).toBe('idle');
  });

  it('beginRefetch is idempotent', () => {
    const d = beginRefetch(loaded(), ID);
    expect(beginRefetch(d, ID)).toBe(d);
  });
});

describe('agent lifecycle', () => {
  it('lists agents in creation order and tracks status and activity', () => {
    let d = loadAgentList(EMPTY_AGENTS, [...AGENTS].reverse(), 9000);
    expect(agentOrder(d.agents).map((a) => a.id)).toEqual(AGENTS.map((a) => a.id));
    [d] = reduceEvent(
      d,
      { kind: 'agentStatusChanged', id: ID, status: 'working', activity: 'Reading' },
      9500,
    );
    expect(d.agents[ID]).toMatchObject({ status: 'working', activity: 'Reading' });
    expect(d.lastSeen[ID]).toBe(9500);
    [d] = reduceEvent(d, { kind: 'agentStatusChanged', id: ID, status: 'idle' }, 9600);
    expect(d.agents[ID]?.status).toBe('idle');
    expect(d.agents[ID]?.activity).toBeUndefined();
  });

  it('takes lastError from status events, and clears it when absent', () => {
    let d = loadAgentList(EMPTY_AGENTS, AGENTS, 0);
    [d] = reduceEvent(
      d,
      { kind: 'agentStatusChanged', id: ID, status: 'error', lastError: 'harness crashed' },
      1,
    );
    expect(d.agents[ID]).toMatchObject({ status: 'error', lastError: 'harness crashed' });
    [d] = reduceEvent(d, { kind: 'agentStatusChanged', id: ID, status: 'idle' }, 2);
    expect(d.agents[ID]?.lastError).toBeUndefined();
  });

  it('a resync event changes nothing by itself (the controller reloads)', () => {
    const d = loaded();
    const [next, fx] = reduceEvent(d, { kind: 'resync', topics: ['agents', 'inbox'] }, 1);
    expect(next).toBe(d);
    expect(fx).toEqual(NO_EFFECTS);
  });

  it('adds created agents and marks removed ones missing', () => {
    let d = beginTranscript(EMPTY_AGENTS, ID);
    [d] = reduceEvent(d, { kind: 'agentCreated', info: DEMO_AGENT }, 1);
    d = loadInbox(d, INBOX);
    expect(d.agents[ID]).toEqual(DEMO_AGENT);
    [d] = reduceEvent(d, { kind: 'agentRemoved', id: ID }, 2);
    expect(d.agents[ID]).toBeUndefined();
    expect(slot(d).status).toBe('missing');
    expect(d.inbox.some((i) => i.agentId === ID)).toBe(false);
  });

  it('marks open transcripts missing when a reloaded list lacks their agent', () => {
    let d = loaded();
    d = loadAgentList(d, [WORKTREE_AGENT], 0);
    expect(slot(d).status).toBe('missing');
    expect(d.listLoaded).toBe(true);
  });

  it('records a failed history load as missing or error', () => {
    const d = beginTranscript(loadAgentList(EMPTY_AGENTS, AGENTS, 0), ID);
    expect(slot(failHistory(d, ID, true, 'gone')).status).toBe('missing');
    expect(failHistory(d, ID, true, 'gone').agents[ID]).toBeUndefined();
    expect(slot(failHistory(d, ID, false, 'boom'))).toMatchObject({
      status: 'error',
      error: 'boom',
    });
    // A failed catch-up keeps the transcript already shown.
    expect(slot(failHistory(beginRefetch(loaded(), ID), ID, false, 'x')).status).toBe('ready');
  });
});

describe('inbox', () => {
  it('keeps items oldest first and ignores duplicates', () => {
    let d = loadInbox(EMPTY_AGENTS, INBOX);
    expect(d.inbox.map((i) => i.blockedSince)).toEqual(
      [...INBOX].map((i) => i.blockedSince).sort((a, b) => a - b),
    );
    const newest = { ...must(INBOX[0]), id: 'n', blockedSince: 1 };
    let fx;
    [d, fx] = reduceEvent(d, { kind: 'inboxItemAdded', item: newest }, 0);
    expect(d.inbox[0]?.id).toBe('n');
    expect(fx.added).toEqual([newest]);
    const same = d;
    [d, fx] = reduceEvent(d, { kind: 'inboxItemAdded', item: newest }, 0);
    expect(d).toBe(same);
    expect(fx.added).toEqual([]);
  });

  it('drops items resolved by the user at once', () => {
    let d = loadInbox(EMPTY_AGENTS, INBOX);
    const id = must(INBOX[0]).id;
    [d] = reduceEvent(
      d,
      {
        kind: 'inboxItemResolved',
        itemId: id,
        outcome: { kind: 'decision', decision: 'allowOnce' },
        by: 'user',
      },
      0,
    );
    expect(d.inbox.some((i) => i.id === id)).toBe(false);
    expect(d.resolved).toEqual([]);
  });

  it('shows items resolved by a rule or a cancel briefly', () => {
    const [d, fx] = reduceEvent(
      loadInbox(EMPTY_AGENTS, INBOX),
      {
        kind: 'inboxItemResolved',
        itemId: must(INBOX[1]).id,
        outcome: { kind: 'cancelled' },
        by: 'cancel',
      },
      100,
    );
    expect(fx.expire).toBe(true);
    expect(d.inbox).toHaveLength(2);
    expect(d.resolved).toMatchObject([{ by: 'cancel', at: 100, item: { id: must(INBOX[1]).id } }]);
    expect(expireResolved(d, 100 + RESOLVED_NOTE_MS - 1)).toBe(d);
    expect(expireResolved(d, 100 + RESOLVED_NOTE_MS).resolved).toEqual([]);
  });

  it('ignores resolutions of unknown items', () => {
    const d = loadInbox(EMPTY_AGENTS, INBOX);
    const [next] = reduceEvent(
      d,
      { kind: 'inboxItemResolved', itemId: 'nope', outcome: { kind: 'cancelled' }, by: 'cancel' },
      0,
    );
    expect(next).toBe(d);
  });

  it('selects the chosen item while pending, else the oldest', () => {
    const inbox = loadInbox(EMPTY_AGENTS, INBOX).inbox;
    expect(selectedInboxItem({ inbox, inboxSelected: null })?.agentId).toBe(WORKTREE_AGENT.id);
    expect(selectedInboxItem({ inbox, inboxSelected: must(INBOX[2]).id })?.agentId).toBe(
      IDLE_AGENT.id,
    );
    expect(selectedInboxItem({ inbox, inboxSelected: 'gone' })?.agentId).toBe(WORKTREE_AGENT.id);
    expect(selectedInboxItem({ inbox: [], inboxSelected: null })).toBeNull();
  });
});
