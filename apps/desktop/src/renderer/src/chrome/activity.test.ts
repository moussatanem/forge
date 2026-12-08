import type { AgentInfo } from '@forge/protocol';
import { describe, expect, it } from 'vitest';
import { summarizeActivity } from './activity';

function agent(id: string, status: AgentInfo['status'], path?: string): AgentInfo {
  return {
    id,
    name: id,
    harnessId: 'demo',
    status,
    cwd: path ?? '/x',
    ...(path === undefined ? {} : { workspace: path }),
  } as unknown as AgentInfo;
}

describe('summarizeActivity', () => {
  const agents = {
    a: agent('a', 'working', '/wt/1'),
    b: agent('b', 'waitingApproval', '/wt/1'),
    c: agent('c', 'idle', '/wt/1'),
    d: agent('d', 'working', '/wt/2'),
    e: agent('e', 'working'),
  };
  it('counts only agents of the active worktree', () => {
    expect(summarizeActivity(agents, 'wt:/wt/1')).toEqual({ working: 1, waiting: 1, total: 3 });
    expect(summarizeActivity(agents, 'wt:/wt/2')).toEqual({ working: 1, waiting: 0, total: 1 });
  });
  it('shells has no agents', () => {
    expect(summarizeActivity(agents, 'shells')).toEqual({ working: 0, waiting: 0, total: 0 });
  });
});
