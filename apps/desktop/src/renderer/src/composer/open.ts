import { worktreePathOf } from '../layout/workspaces';
import { useAgents } from '../store/agents';
import { useLayout } from '../store/layout';
import { useWorkspace } from '../store/workspace';

/** Opens the composer; `project` preselects a project (default: the active worktree's). */
export function openComposer(project?: string): void {
  const ws = useWorkspace.getState();
  const active = worktreePathOf(useLayout.getState().workspaces.active);
  const fromActive = active === null ? undefined : ws.worktrees[active]?.project;
  const chosen = project ?? fromActive;
  ws.setComposerTarget(chosen === undefined ? {} : { project: chosen });
  useAgents.getState().setNewAgentOpen(true);
}
