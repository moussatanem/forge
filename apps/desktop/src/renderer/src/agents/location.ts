// Builds `agent.create`'s location from the New agent dialog fields. Client-side checks only
// catch obvious mistakes; the daemon (and git) stay authoritative.
import type { AgentLocation, RepoDetection } from '@forge/protocol';
import type { ForgeBridge } from '../../../shared/bridge';
import { call } from '../daemon';

export type RunIn = 'dir' | 'worktree';

export type LocationResult =
  | { readonly ok: true; readonly location: AgentLocation }
  | { readonly ok: false; readonly error: string };

/**
 * Obvious problems with a branch name (a subset of `git check-ref-format`), or null when it
 * looks fine. An empty name is fine: the daemon then picks `forge/<slug>-<short>`.
 */
export function branchProblem(name: string): string | null {
  if (name === '') return null;
  // eslint-disable-next-line no-control-regex -- control characters are exactly what git refuses
  if (/[\x00-\x20\x7f]/.test(name)) return 'Branch names cannot contain spaces';
  if (/[~^:?*[\\]/.test(name)) return 'Branch names cannot contain ~ ^ : ? * [ or \\';
  if (name.startsWith('-')) return 'Branch names cannot start with -';
  if (name.startsWith('/') || name.endsWith('/')) return 'Branch names cannot start or end with /';
  if (name.includes('//')) return 'Branch names cannot contain //';
  if (name.includes('..')) return 'Branch names cannot contain ..';
  if (name.includes('@{') || name === '@') return 'Branch names cannot contain @{ or be @';
  if (name.endsWith('.') || name.endsWith('.lock'))
    return 'Branch names cannot end with . or .lock';
  if (name.split('/').some((part) => part.startsWith('.')))
    return 'No part of a branch name can start with .';
  return null;
}

/** Location for `agent.create`, or why the fields are not usable yet. */
export function buildLocation(runIn: RunIn, dir: string, branch: string): LocationResult {
  const path = dir.trim();
  if (path === '') {
    return { ok: false, error: runIn === 'worktree' ? 'Choose a repository' : 'Choose a folder' };
  }
  if (!path.startsWith('/')) return { ok: false, error: 'Use an absolute path' };
  if (runIn === 'dir') return { ok: true, location: { kind: 'dir', path } };
  const b = branch.trim();
  const problem = branchProblem(b);
  if (problem !== null) return { ok: false, error: problem };
  return {
    ok: true,
    location:
      b === '' ? { kind: 'worktree', repo: path } : { kind: 'worktree', repo: path, branch: b },
  };
}

/** One line about what a folder is, from `workspace.detect` (shown under the folder field). */
export function describeDetection(d: RepoDetection): string {
  if (!d.isRepo) return 'A plain folder. The agent works directly in it.';
  const where = d.root ?? d.path;
  const branch = d.branch !== undefined ? ` on ${d.branch}` : '';
  return d.project !== undefined
    ? `Inside the project ${d.project}${branch}. A new worktree keeps the agent's changes apart.`
    : `Inside the git repository ${where}${branch}, which is not a project yet.`;
}

/** Asks the daemon what `path` is; null when it cannot say (not an absolute path, an error). */
export async function detectFolder(
  path: string,
  bridge?: ForgeBridge,
): Promise<RepoDetection | null> {
  const p = path.trim();
  if (!p.startsWith('/')) return null;
  try {
    return await call('workspace.detect', { path: p }, bridge);
  } catch {
    return null;
  }
}
