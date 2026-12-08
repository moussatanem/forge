import { Command } from 'cmdk';
import { useEffect, useMemo, useRef, useState } from 'react';
import { focusActivePane } from '../commands';
import { openAgentTab, openWorkspace } from '../sidebar/controller';
import { useAgents } from '../store/agents';
import { useApp } from '../store/app';
import { useLayout } from '../store/layout';
import { useWorkspace } from '../store/workspace';
import {
  buildJumpItems,
  rankJumpItems,
  selectJump,
  type JumpActions,
  type JumpKind,
} from './jump-model';
import { useJump } from './jump-state';

const KIND_LABEL: Record<JumpKind, string> = {
  project: 'Project',
  worktree: 'Worktree',
  agent: 'Agent',
  tab: 'Tab',
};

const ACTIONS: JumpActions = {
  openWorkspace,
  openAgentTab: (id) => {
    openAgentTab(id);
  },
  activateTab: (workspace, tabId) => {
    const layout = useLayout.getState();
    layout.switchWorkspace(workspace);
    layout.updateWorkspace(workspace, (l) =>
      l.tabs.some((t) => t.id === tabId) ? { ...l, activeTabId: tabId } : l,
    );
  },
};

/** Cmd+J / Ctrl+Shift+J: fuzzy jump to any project, worktree, agent or tab. */
export function JumpPalette(): React.JSX.Element | null {
  const open = useJump((s) => s.open);
  return open ? <JumpDialog /> : null;
}

// Mounted only while open, so the query always starts empty.
function JumpDialog(): React.JSX.Element {
  const inputRef = useRef<HTMLInputElement>(null);
  const [query, setQuery] = useState('');
  const projects = useWorkspace((s) => s.projects);
  const worktrees = useWorkspace((s) => s.worktrees);
  const agents = useAgents((s) => s.agents);
  const sessions = useApp((s) => s.sessions);
  const workspaces = useLayout((s) => s.workspaces);

  const items = useMemo(
    () => buildJumpItems({ projects, worktrees, agents, sessions, workspaces }),
    [projects, worktrees, agents, sessions, workspaces],
  );
  const ranked = useMemo(() => rankJumpItems(items, query), [items, query]);

  useEffect(() => {
    inputRef.current?.focus();
  }, []);

  const close = (): void => {
    useJump.getState().setOpen(false);
    // After the palette unmounts, hand the keyboard back to the pane.
    requestAnimationFrame(focusActivePane);
  };

  return (
    <div
      className="fixed inset-0 z-50 flex justify-center bg-black/40 pt-[12vh]"
      data-testid="jump-palette"
      onMouseDown={close}
    >
      <Command
        label="Jump to"
        loop
        shouldFilter={false}
        className="h-fit w-[min(560px,90vw)] overflow-hidden rounded-lg border border-white/10 bg-panel shadow-2xl shadow-black/50"
        onMouseDown={(e) => {
          e.stopPropagation();
        }}
        onKeyDown={(e) => {
          if (e.key === 'Escape') {
            e.preventDefault();
            close();
          }
        }}
      >
        <Command.Input
          ref={inputRef}
          value={query}
          onValueChange={setQuery}
          placeholder="Jump to a project, worktree, agent or tab"
          className="w-full border-b border-line bg-transparent px-4 py-3 text-sm text-fg outline-none placeholder:text-faint"
        />
        <Command.List className="max-h-80 overflow-y-auto p-1.5">
          <Command.Empty className="px-3 py-6 text-center text-xs text-muted">
            Nothing matches
          </Command.Empty>
          {ranked.map((item) => (
            <Command.Item
              key={item.id}
              value={item.id}
              onSelect={() => {
                useJump.getState().setOpen(false);
                selectJump(item, ACTIONS);
                requestAnimationFrame(focusActivePane);
              }}
              className="flex cursor-default items-center gap-2 rounded px-3 py-2 text-[13px] text-fg/90 data-[selected=true]:bg-white/[0.07] data-[selected=true]:text-fg"
            >
              <span className="w-[4.5rem] shrink-0 text-[10px] text-faint">
                {KIND_LABEL[item.kind]}
              </span>
              <span className="truncate">{item.title}</span>
              <span className="ml-auto truncate text-xs text-muted">{item.subtitle}</span>
            </Command.Item>
          ))}
        </Command.List>
      </Command>
    </div>
  );
}
