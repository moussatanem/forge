import { useMemo, useRef, useState } from 'react';
import { PlusIcon, TerminalIcon } from '../agents/icons';
import { openComposer } from '../composer/open';
import { useAgents } from '../store/agents';
import { useLayout } from '../store/layout';
import { useWorkspace } from '../store/workspace';
import { focusActivePane } from '../commands';
import { ContextMenu, type MenuState } from './ContextMenu';
import {
  addProjectFlow,
  openDiffTab,
  openShells,
  openWorktree,
  requestRemoveProject,
  requestRemoveWorktree,
} from './controller';
import { ProjectRow } from './ProjectRow';
import { buildSidebarModel, type WorktreeNode } from './sidebar-model';
import { AgentRow, ROW, WorktreeRow } from './WorktreeRow';

function copyText(text: string): void {
  navigator.clipboard.writeText(text).catch(() => undefined);
}

function worktreeMenu(w: WorktreeNode): MenuState['items'] {
  return [
    {
      id: 'open-diff',
      label: 'Open diff',
      disabled: w.state !== 'ready',
      run: () => {
        openDiffTab(w.path);
      },
    },
    {
      id: 'copy-path',
      label: 'Copy path',
      run: () => {
        copyText(w.path);
      },
    },
    {
      id: 'remove',
      label: w.state === 'failed' ? 'Dismiss' : 'Remove worktree',
      danger: true,
      disabled: w.isMain || !(w.managed || w.state === 'failed') || w.state === 'creating',
      run: () => {
        void requestRemoveWorktree(w.path);
      },
    },
  ];
}

/**
 * Left column: projects, their worktrees and agents, then Shells (D-044, D-047). Rows are plain
 * buttons: Up/Down walk them, Enter opens, Escape returns to the terminal.
 */
export function Sidebar(): React.JSX.Element {
  const projects = useWorkspace((s) => s.projects);
  const worktrees = useWorkspace((s) => s.worktrees);
  const unread = useWorkspace((s) => s.unread);
  const collapsed = useWorkspace((s) => s.collapsed);
  const filter = useWorkspace((s) => s.filter);
  const error = useWorkspace((s) => s.sidebarError);
  const loaded = useWorkspace((s) => s.loaded);
  const agents = useAgents((s) => s.agents);
  const active = useLayout((s) => s.workspaces.active);
  const [menu, setMenu] = useState<MenuState | null>(null);
  const rootRef = useRef<HTMLElement>(null);

  const model = useMemo(
    () => buildSidebarModel({ projects, worktrees, agents, unread, collapsed, filter, active }),
    [projects, worktrees, agents, unread, collapsed, filter, active],
  );

  const walk = (e: React.KeyboardEvent): void => {
    if (e.key === 'Escape') {
      e.preventDefault();
      if (filter !== '') useWorkspace.getState().setFilter('');
      else focusActivePane();
      return;
    }
    if (e.key !== 'ArrowDown' && e.key !== 'ArrowUp') return;
    const rows = [...(rootRef.current?.querySelectorAll<HTMLElement>('[data-sidebar-row]') ?? [])];
    const i = rows.findIndex((r) => r === document.activeElement);
    const next = e.key === 'ArrowDown' ? rows[i + 1] : rows[i - 1];
    if (next === undefined && i >= 0) return;
    e.preventDefault();
    (next ?? rows[0])?.focus();
  };

  return (
    <aside
      ref={rootRef}
      aria-label="Projects and worktrees"
      data-testid="sidebar"
      className="flex h-full w-60 shrink-0 flex-col border-r border-line bg-chrome"
      onKeyDown={walk}
    >
      <div className="flex h-9 shrink-0 items-center gap-1 border-b border-line px-2">
        <input
          data-sidebar-focus
          className="min-w-0 flex-1 rounded border border-line bg-term px-2 py-1 text-xs text-fg outline-none placeholder:text-faint focus:border-accent/50"
          placeholder="Filter"
          aria-label="Filter projects, worktrees and agents"
          value={filter}
          spellCheck={false}
          onChange={(e) => {
            useWorkspace.getState().setFilter(e.target.value);
          }}
        />
        <button
          type="button"
          className="flex h-6 w-6 shrink-0 items-center justify-center rounded text-muted hover:bg-white/[0.06] hover:text-fg"
          title="Add project"
          aria-label="Add project"
          data-testid="add-project"
          onClick={() => {
            void addProjectFlow();
          }}
        >
          <PlusIcon className="h-3.5 w-3.5" />
        </button>
      </div>
      {error !== null && (
        <div
          className="flex items-start gap-2 border-b border-line px-2.5 py-1.5 text-[11px] text-danger"
          role="alert"
          data-testid="sidebar-error"
        >
          <span className="min-w-0 flex-1 break-words">{error}</span>
          <button
            type="button"
            className="shrink-0 text-faint hover:text-fg"
            onClick={() => {
              useWorkspace.getState().setSidebarError(null);
            }}
          >
            Close
          </button>
        </div>
      )}
      <div className="scroll-quiet min-h-0 flex-1 overflow-y-auto p-1.5">
        {model.projects.length === 0 && (
          <p
            className="px-2 py-3 text-[11px] leading-relaxed text-faint"
            data-testid="sidebar-empty"
          >
            {!loaded
              ? 'Loading projects'
              : model.filtering
                ? 'Nothing matches the filter.'
                : 'No projects yet. Add a git repository to work in worktrees.'}
          </p>
        )}
        {model.projects.map((p) => (
          <div key={p.path} className="mb-1">
            <ProjectRow
              p={p}
              onToggle={() => {
                useWorkspace.getState().toggleCollapsed(p.path);
              }}
              onNewWorktree={() => {
                openComposer(p.path);
              }}
              onMenu={(e) => {
                e.preventDefault();
                setMenu({
                  x: e.clientX,
                  y: e.clientY,
                  items: [
                    {
                      id: 'new-worktree',
                      label: 'New worktree',
                      run: () => {
                        openComposer(p.path);
                      },
                    },
                    {
                      id: 'copy-path',
                      label: 'Copy path',
                      run: () => {
                        copyText(p.path);
                      },
                    },
                    {
                      id: 'remove',
                      label: 'Forget project',
                      danger: true,
                      run: () => {
                        requestRemoveProject(p.path);
                      },
                    },
                  ],
                });
              }}
            />
            {p.expanded &&
              p.worktrees.map((w) => (
                <WorktreeRow
                  key={w.path}
                  w={w}
                  onOpen={() => {
                    openWorktree(w.path);
                    focusActivePane();
                  }}
                  onMenu={(e) => {
                    e.preventDefault();
                    setMenu({ x: e.clientX, y: e.clientY, items: worktreeMenu(w) });
                  }}
                  onDismiss={() => {
                    void requestRemoveWorktree(w.path);
                  }}
                />
              ))}
          </div>
        ))}

        <div className="mt-2 border-t border-line pt-2">
          <button
            type="button"
            data-sidebar-row
            data-testid="sidebar-shells"
            aria-current={model.shellsActive ? 'true' : undefined}
            className={`${ROW} ${
              model.shellsActive
                ? 'bg-white/[0.07] text-fg'
                : 'text-muted hover:bg-white/[0.04] hover:text-fg'
            }`}
            onClick={() => {
              openShells();
              focusActivePane();
            }}
          >
            <TerminalIcon className="h-3 w-3 shrink-0" />
            Shells
          </button>
          {model.other.length > 0 && (
            <div data-testid="sidebar-other">
              <div className="px-1.5 pt-1.5 pb-0.5 pl-5 text-[10px] text-faint">Other</div>
              {model.other.map((a) => (
                <AgentRow key={a.id} agent={a} indent="pl-5" />
              ))}
            </div>
          )}
        </div>
      </div>
      {menu !== null && (
        <ContextMenu
          menu={menu}
          onClose={() => {
            setMenu(null);
          }}
        />
      )}
    </aside>
  );
}
