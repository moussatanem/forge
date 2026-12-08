import type { AgentInfo, Usage } from '@forge/protocol';
import { useEffect, useRef, useState } from 'react';
import { closePaneById } from '../commands';
import { focusPane } from '../layout/tree';
import { keysFor } from '../keys';
import { useAgents, type Transcript } from '../store/agents';
import { useApp } from '../store/app';
import { useLayout } from '../store/layout';
import { useWorkspace } from '../store/workspace';
import { findAgentTerminal } from '../terminal/registry';
import { AgentActions } from './AgentActions';
import { AgentTerminal } from './AgentTerminal';
import { openTranscript } from './controller';
import { Conversation } from './Conversation';
import {
  agentPaneView,
  isStatusEstimated,
  isTerminalAgent,
  planProgress,
  relPath,
  shortPath,
  type AgentView,
} from './format';
import { ChevronIcon } from './icons';
import { PlanList } from './PlanList';
import { RightPanel, TimelineSlot, type RightPanelSection } from './right-panel';
import { PromptBox } from './PromptBox';
import { StatusChip } from './StatusChip';

interface Props {
  readonly paneId: string;
  readonly agentId: string;
  readonly focused: boolean;
  readonly showFocus: boolean;
}

function Centered({ children }: { children: React.ReactNode }): React.JSX.Element {
  return (
    <div className="flex h-full items-center justify-center px-6 text-center text-xs text-muted">
      <div>{children}</div>
    </div>
  );
}

function formatTokens(n: number): string {
  return n >= 1000 ? `${(n / 1000).toFixed(n >= 100_000 ? 0 : 1)}k` : String(n);
}

function UsageLine({ usage }: { usage: Usage }): React.JSX.Element | null {
  const parts: string[] = [];
  if (usage.used !== undefined) {
    parts.push(
      usage.size !== undefined
        ? `${formatTokens(usage.used)} / ${formatTokens(usage.size)} tokens`
        : `${formatTokens(usage.used)} tokens`,
    );
  }
  if (usage.cost !== undefined) {
    parts.push(`${usage.cost.amount.toFixed(2)} ${usage.cost.currency}`);
  }
  if (parts.length === 0) return null;
  return <div className="text-[11px] text-muted tabular-nums">{parts.join(' · ')}</div>;
}

function FilesList({ files, cwd }: { files: readonly string[]; cwd: string }): React.JSX.Element {
  return (
    <ul className="space-y-0.5 font-mono text-[11px] text-fg/80" data-testid="files-changed">
      {files.map((f) => (
        <li key={f} className="truncate" title={f}>
          {relPath(f, cwd)}
        </li>
      ))}
    </ul>
  );
}

/** Sections of the right panel: plan, files changed, usage. */
function panelSections(t: Transcript, info: AgentInfo): RightPanelSection[] {
  const sections: RightPanelSection[] = [
    {
      id: 'plan',
      title: 'Plan',
      aside: t.plan !== null ? planProgress(t.plan) : undefined,
      body:
        t.plan === null || t.plan.length === 0 ? (
          <p className="text-[11px] text-faint">No plan reported</p>
        ) : (
          <PlanList entries={t.plan} />
        ),
    },
    {
      id: 'files',
      title: 'Files changed',
      aside: t.files.length > 0 ? String(t.files.length) : undefined,
      body:
        t.files.length === 0 ? (
          <p className="text-[11px] text-faint">None yet</p>
        ) : (
          <FilesList files={t.files} cwd={info.cwd} />
        ),
    },
  ];
  if (t.usage !== null) {
    sections.push({ id: 'usage', title: 'Usage', body: <UsageLine usage={t.usage} /> });
  }
  return sections;
}

/** Plan and files on top of the conversation in narrow panes. */
function NarrowSummary({ t, info }: { t: Transcript; info: AgentInfo }): React.JSX.Element | null {
  const [open, setOpen] = useState(false);
  if ((t.plan === null || t.plan.length === 0) && t.files.length === 0) return null;
  return (
    <div className="sticky top-0 z-10 border-b border-line bg-term/95 px-4 py-1.5 @3xl:hidden">
      <button
        type="button"
        className="flex w-full items-center gap-2 text-left text-[11px] text-muted hover:text-fg"
        aria-expanded={open}
        onClick={() => {
          setOpen((o) => !o);
        }}
      >
        <ChevronIcon open={open} />
        {t.plan !== null && t.plan.length > 0 && <span>Plan {planProgress(t.plan)}</span>}
        {t.files.length > 0 && <span>{t.files.length} files changed</span>}
      </button>
      {open && (
        <div className="space-y-3 pt-2 pb-1">
          {t.plan !== null && t.plan.length > 0 && <PlanList entries={t.plan} />}
          {t.files.length > 0 && <FilesList files={t.files} cwd={info.cwd} />}
        </div>
      )}
    </div>
  );
}

function LogDrawer({ text, onClose }: { text: string; onClose: () => void }): React.JSX.Element {
  const ref = useRef<HTMLPreElement>(null);
  useEffect(() => {
    const el = ref.current;
    if (el !== null) el.scrollTop = el.scrollHeight;
  }, [text]);
  return (
    <div className="flex max-h-[40%] min-h-24 shrink-0 flex-col border-t border-line bg-chrome">
      <div className="flex items-center px-3 py-1 text-[11px] text-muted">
        Agent log (stderr)
        <button type="button" className="ml-auto hover:text-fg" onClick={onClose}>
          Close
        </button>
      </div>
      <pre
        ref={ref}
        className="scroll-quiet min-h-0 flex-1 overflow-auto px-3 pb-2 font-mono text-[11px] leading-relaxed whitespace-pre-wrap text-fg/70"
        data-testid="agent-log"
      >
        {text === '' ? 'Nothing logged' : text}
      </pre>
    </div>
  );
}

const VIEW_LABEL: Readonly<Record<AgentView, string>> = {
  terminal: 'Terminal',
  activity: 'Activity',
};

/** Terminal | Activity switch of a terminal agent's pane. */
function ViewTabs({ info, view }: { info: AgentInfo; view: AgentView }): React.JSX.Element {
  return (
    <div
      role="tablist"
      aria-label="Agent view"
      className="flex h-6 shrink-0 items-center rounded border border-line p-0.5"
      title={`Switch view (${keysFor('agent.toggleView')})`}
    >
      {(['terminal', 'activity'] as const).map((v) => (
        <button
          key={v}
          type="button"
          role="tab"
          aria-selected={view === v}
          data-testid="agent-view-tab"
          data-view={v}
          className={`h-full rounded-sm px-2 text-[11px] ${
            view === v ? 'bg-white/[0.08] text-fg' : 'text-muted hover:text-fg'
          }`}
          onClick={() => {
            useAgents.getState().setAgentView(info.id, v);
          }}
        >
          {VIEW_LABEL[v]}
        </button>
      ))}
    </div>
  );
}

function Header({
  info,
  view,
  logOpen,
  onToggleLog,
  hasLog,
  panelOpen,
}: {
  info: AgentInfo;
  view: AgentView;
  logOpen: boolean;
  onToggleLog: () => void;
  hasLog: boolean;
  panelOpen: boolean;
}): React.JSX.Element {
  const [error, setError] = useState<string | null>(null);
  return (
    <header className="shrink-0 border-b border-line bg-chrome px-3 py-2">
      <div className="flex items-center gap-2.5">
        <h2 className="truncate text-[13px] font-medium text-fg" data-testid="agent-name">
          {info.name}
        </h2>
        <StatusChip status={info.status} />
        <span className="hidden truncate text-[11px] text-faint @lg:inline">{info.harnessId}</span>
        {isTerminalAgent(info) && <ViewTabs info={info} view={view} />}
        <div className="ml-auto flex items-center gap-1.5">
          <button
            type="button"
            className={`btn ${logOpen ? 'bg-white/[0.06]' : ''}`}
            aria-pressed={logOpen}
            onClick={onToggleLog}
          >
            Log
            {hasLog && !logOpen && <span className="h-1 w-1 rounded-full bg-muted" />}
          </button>
          <button
            type="button"
            className={`btn hidden @3xl:inline-flex ${panelOpen ? 'bg-white/[0.06]' : ''}`}
            aria-pressed={panelOpen}
            title="Plan, files and usage"
            data-testid="toggle-right-panel"
            onClick={() => {
              useWorkspace.getState().setRightPanelOpen(!panelOpen);
            }}
          >
            Panel
          </button>
          <AgentActions info={info} onError={setError} />
        </div>
      </div>
      <div className="mt-1 flex min-w-0 items-center gap-3 text-[11px] text-muted">
        <span className="truncate font-mono" title={info.cwd}>
          {shortPath(info.cwd, 4)}
        </span>
        {info.worktree !== undefined && (
          <span className="shrink-0 font-mono text-faint" title={info.worktree.repo}>
            {info.worktree.branch}
          </span>
        )}
        {isStatusEstimated(info) && (
          <span
            className="shrink-0 text-faint"
            data-testid="status-estimated"
            title="Terminal agents do not report their state; Forge infers it from the output (quiet, busy, or a question on screen)."
          >
            Status is estimated from terminal output
          </span>
        )}
        {info.activity !== undefined && (
          <span className="ml-auto truncate text-fg/70">{info.activity}</span>
        )}
      </div>
      {(error !== null || info.lastError !== undefined) && (
        <div
          className="mt-1 truncate text-[11px] text-danger"
          role="alert"
          title={error ?? info.lastError}
        >
          {error ?? info.lastError}
        </div>
      )}
    </header>
  );
}

/** Agent detail pane (a leaf of the tab/split tree, D-043). */
export function AgentPane({ paneId, agentId, focused, showFocus }: Props): React.JSX.Element {
  const info = useAgents((s) => s.agents[agentId]);
  const listLoaded = useAgents((s) => s.listLoaded);
  const slot = useAgents((s) => s.transcripts[agentId]);
  const active = useApp((s) => !s.controlRoomOpen && !s.inboxOpen && !s.paletteOpen);
  const dialogOpen = useAgents((s) => s.newAgentOpen || s.removeTarget !== null);
  const promptRef = useRef<HTMLTextAreaElement>(null);
  const rootRef = useRef<HTMLDivElement>(null);
  const [logOpen, setLogOpen] = useState(false);
  const requestedView = useAgents((s) => s.agentView[agentId]);
  const view = info === undefined ? 'activity' : agentPaneView(info, requestedView);
  // The panel follows the view until the user decides: open in Activity, closed in Terminal.
  const panelOpen = useWorkspace((s) => s.rightPanelOpen) ?? view === 'activity';

  useEffect(() => {
    void openTranscript(agentId);
  }, [agentId]);

  // Keyboard focus follows the focused pane, like terminals do: the live terminal in the
  // terminal view, else the prompt box.
  useEffect(() => {
    if (!focused || !active || dialogOpen) return;
    if (view === 'terminal') {
      findAgentTerminal(paneId)?.focus();
      return;
    }
    if (rootRef.current?.contains(document.activeElement) === true) return;
    if (promptRef.current !== null && !promptRef.current.disabled) promptRef.current.focus();
    else rootRef.current?.focus();
  }, [focused, active, dialogOpen, info?.status, view, paneId]);

  const missing = slot?.status === 'missing' || (listLoaded && info === undefined);
  let body: React.JSX.Element;
  if (missing) {
    body = (
      <Centered>
        <p className="text-fg">This agent no longer exists.</p>
        <p className="mt-1">It was removed, or the daemon restarted (agents are kept in memory).</p>
        <button
          type="button"
          className="btn mt-3"
          onClick={() => {
            closePaneById(paneId);
          }}
        >
          Close pane
        </button>
      </Centered>
    );
  } else if (info === undefined || slot === undefined || slot.status === 'loading') {
    body = <Centered>Loading agent</Centered>;
  } else if (slot.status === 'error') {
    body = (
      <Centered>
        <p className="text-danger">Cannot load this agent: {slot.error}</p>
        <button
          type="button"
          className="btn mt-3"
          onClick={() => {
            void openTranscript(agentId);
          }}
        >
          Retry
        </button>
      </Centered>
    );
  } else {
    const t = slot.t;
    body = (
      <>
        <Header
          info={info}
          view={view}
          logOpen={logOpen}
          hasLog={t.stderr !== ''}
          panelOpen={panelOpen}
          onToggleLog={() => {
            setLogOpen((o) => !o);
          }}
        />
        <div className="flex min-h-0 flex-1">
          {view === 'terminal' && info.sessionId !== undefined ? (
            <AgentTerminal
              paneId={paneId}
              sessionId={info.sessionId}
              dimmed={showFocus && !focused}
            />
          ) : (
            <Conversation
              entries={t.entries}
              toolCalls={t.toolCalls}
              truncatedCalls={t.truncatedCalls}
              cwd={info.cwd}
              header={<NarrowSummary t={t} info={info} />}
              empty={
                <p className="py-8 text-center text-xs text-faint">
                  {isTerminalAgent(info)
                    ? 'Terminal agents report no conversation. Prompts you send and files they change show here; the rest is in the Terminal view.'
                    : 'No messages yet. Send a prompt below.'}
                </p>
              }
            />
          )}
          {panelOpen && (
            <RightPanel
              sections={panelSections(t, info)}
              timeline={<TimelineSlot agentId={agentId} />}
            />
          )}
        </div>
        {logOpen && (
          <LogDrawer
            text={t.stderr}
            onClose={() => {
              setLogOpen(false);
            }}
          />
        )}
        <PromptBox info={info} inputRef={promptRef} />
      </>
    );
  }

  return (
    <div
      ref={rootRef}
      tabIndex={-1}
      className="@container relative flex h-full w-full flex-col overflow-hidden bg-term outline-none"
      data-pane-id={paneId}
      data-agent-pane={agentId}
      data-view={view}
      onMouseDown={() => {
        useLayout.getState().updateAll((l) => focusPane(l, paneId));
      }}
    >
      {showFocus && (
        <div
          className={`pointer-events-none absolute inset-x-0 top-0 z-20 h-px ${
            focused ? 'bg-accent' : 'bg-transparent'
          }`}
        />
      )}
      {body}
    </div>
  );
}
