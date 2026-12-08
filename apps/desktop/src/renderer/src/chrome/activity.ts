import type { AgentInfo } from '@forge/protocol';
import { worktreePathOf, type WorkspaceKey } from '../layout/workspaces';

/** Worktree path an agent belongs to (canonical `AgentInfo.workspace`). */
export function agentWorkspacePath(info: AgentInfo): string | null {
  return info.workspace ?? null;
}

export interface ActivitySummary {
  readonly working: number;
  readonly waiting: number;
  readonly total: number;
}

/** Agents of the active workspace by state; the `shells` workspace has no agents. */
export function summarizeActivity(
  agents: Readonly<Record<string, AgentInfo>>,
  workspace: WorkspaceKey,
): ActivitySummary {
  const path = worktreePathOf(workspace);
  let working = 0;
  let waiting = 0;
  let total = 0;
  if (path !== null) {
    for (const a of Object.values(agents)) {
      if (agentWorkspacePath(a) !== path) continue;
      total += 1;
      if (a.status === 'working' || a.status === 'starting') working += 1;
      else if (a.status === 'waitingApproval' || a.status === 'waitingInput') waiting += 1;
    }
  }
  return { working, waiting, total };
}
