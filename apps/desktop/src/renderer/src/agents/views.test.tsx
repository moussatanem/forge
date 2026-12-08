// Component render tests: the views rendered to static HTML from fixture state, loaded through
// the controller and a FakeBridge (no DOM needed).
import { renderToStaticMarkup } from 'react-dom/server';
import type * as Zustand from 'zustand';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { EMPTY_AGENTS, useAgents } from '../store/agents';
import { useApp } from '../store/app';
import { FakeBridge } from '../testing/fake-bridge';
import { must } from '../testing/must';
import {
  AGENTS,
  DEMO_AGENT,
  DEMO_GET,
  HARNESSES,
  INBOX,
  PTY_AGENT,
  PTY_ATTENTION,
  WORKTREE_AGENT,
} from '../testing/fixtures';

// Server rendering makes zustand read each store's initial state; read the live state instead.
vi.mock('zustand', async (importOriginal) => {
  const z: typeof Zustand = await importOriginal();
  const { useSyncExternalStore } = await import('react');
  type Init = Zustand.StateCreator<unknown>;
  const createLive = (init: Init): unknown => {
    const api = z.createStore(init);
    const useLive = (sel: (s: unknown) => unknown = (s) => s): unknown =>
      useSyncExternalStore(
        api.subscribe,
        () => sel(api.getState()),
        () => sel(api.getState()),
      );
    return Object.assign(useLive, api);
  };
  // Supports both `create(init)` and the curried `create<T>()(init)`.
  return {
    ...z,
    create: (init?: Init) => (init !== undefined ? createLive(init) : createLive),
  };
});

// Agent panes import commands.ts, which reaches the terminal registry (xterm needs a DOM).
vi.mock('../terminal/registry', () => ({
  disposePaneTerminal: () => undefined,
  findPaneTerminal: () => undefined,
  findAgentTerminal: () => undefined,
  getAgentTerminal: () => undefined,
  agentTerminalKey: (paneId: string) => `agent:${paneId}`,
}));

const { configureAgents, openTranscript, refreshAgents } = await import('./controller');
const { ControlRoom } = await import('./ControlRoom');
const { AgentPane } = await import('./AgentPane');
const { InboxView } = await import('../inbox/InboxView');
const { StatusBar } = await import('../chrome/StatusBar');
const { RemoveAgentForm } = await import('./RemoveAgentDialog');

function count(html: string, needle: string): number {
  return html.split(needle).length - 1;
}

beforeEach(async () => {
  useAgents.setState({ ...EMPTY_AGENTS, harnesses: HARNESSES });
  useApp.setState({
    controlRoomOpen: false,
    inboxOpen: false,
    connection: { status: 'ready', epoch: 1 },
  });
  const bridge = new FakeBridge((method) => {
    if (method === 'agent.list') return AGENTS;
    if (method === 'inbox.list') return INBOX;
    if (method === 'agent.get') return DEMO_GET;
    return undefined;
  });
  configureAgents({ bridge, now: () => DEMO_AGENT.createdAt + 60_000, isFocused: () => true });
  await refreshAgents();
});

describe('views', () => {
  it('control room shows a card per agent with status, activity and location', () => {
    const html = renderToStaticMarkup(<ControlRoom />);
    expect(count(html, 'data-testid="agent-card"')).toBe(AGENTS.length);
    expect(html).toContain('Needs approval');
    expect(html).toContain('Run make test');
    expect(html).toContain('forge/refactor-parser-01938b00');
    expect(html).toContain('agent exited with code 1');
    expect(html).toContain('1 waiting in the inbox');
    // Each status gets its own color token.
    for (const a of AGENTS) expect(html).toContain(`data-status="${a.status}"`);
  });

  it('agent pane renders conversation, tool calls, diff, plan and files', async () => {
    await openTranscript(DEMO_AGENT.id);
    const html = renderToStaticMarkup(
      <AgentPane paneId="p1" agentId={DEMO_AGENT.id} focused showFocus={false} />,
    );
    expect(html).toContain('data-testid="agent-name"');
    expect(html).toContain('I will read the README first, then add a short DEMO.md.');
    expect(count(html, 'data-testid="tool-call"')).toBe(4);
    expect(html).toContain('data-diff="add"');
    expect(html).toContain('data-diff="del"');
    expect(html).toContain('Run the tests');
    expect(html).toContain('DEMO.md');
    expect(html).toContain('5.1k / 200k tokens');
    // Waiting for approval: the prompt box is disabled and Interrupt is offered.
    expect(html).toMatch(/<textarea[^>]*disabled=""/);
    expect(html).toContain('Waiting for your approval in the Inbox');
  });

  it('agent pane says when the agent no longer exists', () => {
    const html = renderToStaticMarkup(
      <AgentPane paneId="p1" agentId="gone" focused={false} showFocus={false} />,
    );
    expect(html).toContain('This agent no longer exists.');
  });

  it('inbox lists items oldest first with the right actions', () => {
    const html = renderToStaticMarkup(<InboxView />);
    const order = [...html.matchAll(/data-item-id="([^"]+)"/g)].map((m) => m[1]);
    expect(order).toEqual(
      [...INBOX].sort((a, b) => a.blockedSince - b.blockedSince).map((i) => i.id),
    );
    // Two permission items with three decisions each; the attention item only links to the agent.
    expect(count(html, 'data-decision=')).toBe(6);
    expect(count(html, 'Go to agent')).toBeGreaterThanOrEqual(3);
    expect(html).toContain('make test');
    expect(html).toContain(WORKTREE_AGENT.name);
    expect(html).toContain('src/parser/lexer.rs');
  });

  it('status bar shows the pending inbox count', () => {
    const html = renderToStaticMarkup(<StatusBar />);
    expect(html).toMatch(/data-testid="inbox-button"[^>]*>Inbox (?:<!-- -->)?3</);
  });

  it('a terminal agent pane opens on its live terminal, with the estimated-status hint', async () => {
    useAgents
      .getState()
      .apply((d) => ({ ...d, agents: { ...d.agents, [PTY_AGENT.id]: PTY_AGENT } }));
    await openTranscript(PTY_AGENT.id);
    let html = renderToStaticMarkup(
      <AgentPane paneId="p9" agentId={PTY_AGENT.id} focused showFocus={false} />,
    );
    expect(html).toContain('data-view="terminal"');
    expect(html).toContain(
      `data-testid="agent-terminal" data-session-id="${PTY_AGENT.sessionId ?? ''}"`,
    );
    expect(html).toMatch(/role="tab" aria-selected="true"[^>]*data-view="terminal"/);
    expect(html).toContain('Status is estimated from terminal output');
    // The prompt box still types into the agent, even while its (estimated) status is busy.
    expect(html).not.toMatch(/<textarea[^>]*disabled=""/);
    expect(html).not.toContain('data-testid="tool-call"');

    useAgents.getState().setAgentView(PTY_AGENT.id, 'activity');
    html = renderToStaticMarkup(
      <AgentPane paneId="p9" agentId={PTY_AGENT.id} focused showFocus={false} />,
    );
    expect(html).toContain('data-view="activity"');
    expect(html).not.toContain('data-testid="agent-terminal"');
  });

  it('an ACP agent pane has no terminal view', async () => {
    await openTranscript(DEMO_AGENT.id);
    useAgents.getState().setAgentView(DEMO_AGENT.id, 'terminal');
    const html = renderToStaticMarkup(
      <AgentPane paneId="p1" agentId={DEMO_AGENT.id} focused showFocus={false} />,
    );
    expect(html).not.toContain('data-testid="agent-view-tab"');
    expect(html).not.toContain('data-testid="agent-terminal"');
    expect(html).not.toContain('Status is estimated');
  });

  it('cards mark terminal agents and show the worktree branch', () => {
    useAgents
      .getState()
      .apply((d) => ({ ...d, agents: { ...d.agents, [PTY_AGENT.id]: PTY_AGENT } }));
    const html = renderToStaticMarkup(<ControlRoom />);
    expect(count(html, 'data-testid="terminal-marker"')).toBe(1);
    expect(count(html, 'data-testid="worktree-badge"')).toBe(2);
    expect(html).toContain(`data-worktree-path="${PTY_AGENT.worktree?.path ?? ''}"`);
    expect(html).toContain('forge/fix-flaky-test-9c0d');
  });

  it('attention items show the terminal excerpt and no decisions', () => {
    useAgents.getState().apply((d) => ({
      ...d,
      agents: { ...d.agents, [PTY_AGENT.id]: PTY_AGENT },
      inbox: [PTY_ATTENTION],
    }));
    const html = renderToStaticMarkup(<InboxView />);
    expect(html).toContain('data-testid="inbox-excerpt"');
    expect(html).toContain('❯ 1. Yes');
    expect(html).toContain('Do you want to proceed?');
    expect(html).not.toContain('data-decision=');
    expect(html).toContain('Forge never answers for you');
    expect(html).toContain('data-testid="inbox-go-to-agent"');
  });

  it('remove dialog offers the worktree, then lists dirty files before forcing', () => {
    let html = renderToStaticMarkup(<RemoveAgentForm info={PTY_AGENT} onClose={() => undefined} />);
    expect(html).toContain('data-testid="remove-worktree"');
    expect(html).toContain('forge/fix-flaky-test-9c0d');
    expect(html).toContain('data-testid="remove-confirm"');

    const files = [`${PTY_AGENT.cwd}/src/lib.rs`, `${PTY_AGENT.cwd}/notes.txt`];
    html = renderToStaticMarkup(
      <RemoveAgentForm
        info={PTY_AGENT}
        onClose={() => undefined}
        initial={{ kind: 'dirty', files, confirming: false }}
      />,
    );
    expect(count(html, 'data-testid="dirty-file"')).toBe(2);
    expect(html).toContain('src/lib.rs');
    expect(html).toContain('data-testid="remove-anyway"');
    expect(html).not.toContain('data-testid="remove-confirm-force"');

    html = renderToStaticMarkup(
      <RemoveAgentForm
        info={PTY_AGENT}
        onClose={() => undefined}
        initial={{ kind: 'dirty', files, confirming: true }}
      />,
    );
    expect(html).toContain('data-testid="remove-confirm-force"');
    expect(html).toContain('Discard 2 changes and remove');
  });

  it('shows lastError on the card and truncated notes on transcript and inbox', async () => {
    useAgents.getState().apply((d) => ({
      ...d,
      agents: { ...d.agents, [DEMO_AGENT.id]: { ...DEMO_AGENT, lastError: 'prompt rejected' } },
      inbox: [{ ...must(INBOX[0]), truncated: true }],
    }));
    let html = renderToStaticMarkup(<ControlRoom />);
    expect(html).toContain('data-testid="agent-last-error"');
    expect(html).toContain('prompt rejected');

    html = renderToStaticMarkup(<InboxView />);
    expect(count(html, 'data-testid="truncated-note"')).toBe(1);

    await openTranscript(DEMO_AGENT.id);
    useAgents.getState().applyEvent(
      {
        kind: 'agentUpdate',
        id: DEMO_AGENT.id,
        seq: 16,
        at: DEMO_AGENT.createdAt + 16,
        update: { kind: 'userMessage', text: 'long prompt' },
        truncated: true,
      },
      0,
    );
    html = renderToStaticMarkup(
      <AgentPane paneId="p1" agentId={DEMO_AGENT.id} focused showFocus={false} />,
    );
    expect(count(html, 'data-testid="truncated-note"')).toBe(1);
    expect(html).toContain('prompt rejected');
  });

  it('a "Prompt not sent" attention item keeps its explanation and quoted prompt', () => {
    const screen = Array.from({ length: 10 }, (_, i) => `line ${String(i)}`).join('\n');
    useAgents.getState().apply((d) => ({
      ...d,
      agents: { ...d.agents, [PTY_AGENT.id]: PTY_AGENT },
      inbox: [
        {
          ...PTY_ATTENTION,
          title: 'Prompt not sent: Do you trust this folder?',
          excerpt: `Forge did not type this prompt because a dialog is open; type it in the terminal when it is ready:\nfix the build\n\n${screen}`,
        },
      ],
    }));
    const html = renderToStaticMarkup(<InboxView />);
    expect(html).toContain('Prompt not sent: Do you trust this folder?');
    expect(html).toContain('Forge did not type this prompt');
    expect(html).toContain('fix the build');
    expect(html).toContain('line 9');
    expect(html).not.toContain('data-decision=');
  });

  it('remove dialog warns that ignored files go with the worktree', () => {
    const html = renderToStaticMarkup(
      <RemoveAgentForm info={PTY_AGENT} onClose={() => undefined} />,
    );
    expect(html).toContain('data-testid="ignored-note"');
  });

  it('agent without a worktree gets no worktree option', () => {
    const html = renderToStaticMarkup(
      <RemoveAgentForm info={DEMO_AGENT} onClose={() => undefined} />,
    );
    expect(html).not.toContain('data-testid="remove-worktree"');
  });
});
