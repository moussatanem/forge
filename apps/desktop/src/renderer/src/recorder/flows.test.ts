import type { BlameResult } from '@forge/protocol';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { EMPTY_AGENTS, useAgents } from '../store/agents';
import { FakeBridge, FakeRecorder, FakeRpcError } from '../testing/fake-bridge';
import { DEMO_AGENT } from '../testing/fixtures';

vi.mock('../terminal/registry', () => ({
  disposePaneTerminal: () => undefined,
  findPaneTerminal: () => undefined,
  findAgentTerminal: () => undefined,
  getAgentTerminal: () => undefined,
  agentTerminalKey: (paneId: string) => `agent:${paneId}`,
}));

const {
  CONFLICT_NOTICE,
  confirmRewind,
  forkParams,
  lineOrigin,
  loadRewindPreview,
  originLabel,
  rewindBlocked,
  sensitivePaths,
  submitFork,
} = await import('./flows');

function setup(): { bridge: FakeBridge; rec: FakeRecorder } {
  const rec = new FakeRecorder();
  const bridge = new FakeBridge((m, p) => rec.handle(m, p));
  return { bridge, rec };
}

beforeEach(() => {
  useAgents.getState().apply(() => EMPTY_AGENTS);
});

describe('rewind flow', () => {
  it('previews, then confirms with the preview token', async () => {
    const { bridge, rec } = setup();
    const s = await loadRewindPreview('r', 8, bridge);
    expect(s.kind).toBe('preview');
    if (s.kind !== 'preview') return;
    expect(s.preview.confirmToken).toBe(rec.token);
    const done = await confirmRewind('r', 8, s.preview, bridge);
    expect(done.kind).toBe('done');
    expect(bridge.callsOf('recorder.rewind')[0]).toEqual({
      runId: 'r',
      seq: 8,
      confirmToken: 'tok-1',
    });
  });

  it('refreshes the preview on RewindConflict instead of retrying the stale token', async () => {
    const { bridge, rec } = setup();
    const s = await loadRewindPreview('r', 8, bridge);
    if (s.kind !== 'preview') throw new Error('preview');
    rec.conflictOnce = true;
    const after = await confirmRewind('r', 8, s.preview, bridge);
    expect(after.kind).toBe('preview');
    if (after.kind !== 'preview') return;
    expect(after.notice).toBe(CONFLICT_NOTICE);
    expect(after.preview.confirmToken).toBe('tok-1+');
    expect(bridge.callsOf('recorder.rewind')).toHaveLength(1);
    // Confirming the refreshed preview succeeds.
    expect((await confirmRewind('r', 8, after.preview, bridge)).kind).toBe('done');
  });

  it('reports a busy agent and flags blocked previews', async () => {
    const { bridge, rec } = setup();
    rec.blockedBy = 'agent-1';
    const s = await loadRewindPreview('r', 8, bridge);
    if (s.kind !== 'preview') throw new Error('preview');
    expect(rewindBlocked(s.preview)).toBe(true);
    const busy = new FakeBridge(() => {
      throw new FakeRpcError({ code: -32012, message: 'agent is working' });
    });
    const r = await confirmRewind('r', 8, s.preview, busy);
    expect(r.kind).toBe('error');
    if (r.kind === 'error') expect(r.message).toContain('Stop it');
  });
});

describe('fork', () => {
  it('builds params from the form, dropping empty fields', () => {
    expect(
      forkParams({
        runId: 'r',
        seq: 8,
        harnessId: 'demo-alt',
        name: ' ',
        instruction: ' do x ',
        allowNpx: false,
      }),
    ).toEqual({ runId: 'r', seq: 8, harnessId: 'demo-alt', prompt: 'do x' });
  });

  it('submits, registers the agent and returns the result', async () => {
    const { bridge, rec } = setup();
    rec.forkResult = {
      agent: { ...DEMO_AGENT, id: 'fork-1' },
      runId: 'r2',
      primerPath: '/w/forge-fork-context.md',
    };
    const res = await submitFork(
      { runId: 'r', seq: 8, harnessId: 'demo-alt', name: 'F', instruction: '', allowNpx: false },
      bridge,
    );
    expect(res.primerPath).toBe('/w/forge-fork-context.md');
    expect(bridge.callsOf('recorder.fork')[0]).toEqual({
      runId: 'r',
      seq: 8,
      harnessId: 'demo-alt',
      name: 'F',
    });
    expect(useAgents.getState().agents['fork-1']).toBeDefined();
  });
});

describe('export warning', () => {
  it('flags env files and key-like names only', () => {
    expect(
      sensitivePaths([
        'src/a.ts',
        '.env',
        'cfg/.env.local',
        'deploy/id_rsa',
        'x/server.pem',
        'README.md',
      ]),
    ).toEqual(['.env', 'cfg/.env.local', 'deploy/id_rsa', 'x/server.pem']);
  });
});

describe('blame gutter mapping', () => {
  const blame: BlameResult = {
    path: 'log.md',
    origins: [
      { type: 'base' },
      {
        type: 'step',
        runId: 'r',
        seq: 3,
        kind: 'toolCall',
        title: 'Edit',
        agentId: 'a',
        agentName: 'Demo',
        harnessId: 'demo',
        at: 1,
      },
    ],
    ranges: [
      { start: 1, end: 2, origin: 0 },
      { start: 3, end: 8, origin: 1 },
    ],
  };

  it('maps lines to ranges and marks the first line of each', () => {
    expect(lineOrigin(blame, 1)).toMatchObject({ index: 0, first: true });
    expect(lineOrigin(blame, 2)).toMatchObject({ index: 0, first: false });
    expect(lineOrigin(blame, 3)).toMatchObject({ index: 1, first: true });
    expect(lineOrigin(blame, 8)?.index).toBe(1);
    expect(lineOrigin(blame, 9)).toBeNull();
    expect(lineOrigin(blame, 0)).toBeNull();
  });

  it('labels origins', () => {
    expect(originLabel({ type: 'base' })).toBe('base');
    expect(originLabel(blame.origins[1] ?? { type: 'base' })).toBe('Demo #3');
  });
});
