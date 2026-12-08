import { ChevronIcon, PlusIcon } from '../agents/icons';
import { ROW } from './WorktreeRow';
import type { ProjectNode } from './sidebar-model';

export function ProjectRow({
  p,
  onToggle,
  onNewWorktree,
  onMenu,
}: {
  p: ProjectNode;
  onToggle: () => void;
  onNewWorktree: () => void;
  onMenu: (e: React.MouseEvent) => void;
}): React.JSX.Element {
  return (
    <div className="flex items-center" data-testid="sidebar-project" data-path={p.path}>
      <button
        type="button"
        data-sidebar-row
        aria-expanded={p.expanded}
        className={`${ROW} flex-1 font-medium text-fg/90 hover:bg-white/[0.04] ${
          p.unread && !p.expanded ? 'text-fg' : ''
        }`}
        title={p.path}
        onClick={onToggle}
        onContextMenu={onMenu}
      >
        <ChevronIcon open={p.expanded} className="h-3 w-3 shrink-0 text-faint" />
        <span className="truncate">{p.name}</span>
        {!p.expanded && p.unread && <span className="h-1.5 w-1.5 rounded-full bg-accent" />}
        {!p.expanded && p.agentCount > 0 && (
          <span className="ml-auto rounded border border-line px-1 text-[10px] font-normal text-muted tabular-nums">
            {p.agentCount}
          </span>
        )}
      </button>
      <button
        type="button"
        aria-label={`New worktree in ${p.name}`}
        title="New worktree"
        data-testid="project-new-worktree"
        className="ml-0.5 flex h-6 w-6 shrink-0 items-center justify-center rounded text-faint hover:bg-white/[0.06] hover:text-fg"
        onClick={onNewWorktree}
      >
        <PlusIcon className="h-3 w-3" />
      </button>
    </div>
  );
}
