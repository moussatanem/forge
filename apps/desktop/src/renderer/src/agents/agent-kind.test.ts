import { ErrorCode } from '@forge/protocol';
import { describe, expect, it } from 'vitest';
import { DaemonError } from '../daemon';
import { DEMO_AGENT, HARNESSES, PTY_AGENT } from '../testing/fixtures';
import { gitErrorOf, harnessUnavailableOf, installHintOf } from './errors';
import {
  agentPaneView,
  availableAlternative,
  canPromptAgent,
  isStatusEstimated,
  isTerminalAgent,
  lastLines,
} from './format';

describe('terminal agents', () => {
  it('open on the terminal view; ACP agents only have the conversation', () => {
    expect(isTerminalAgent(PTY_AGENT)).toBe(true);
    expect(agentPaneView(PTY_AGENT, undefined)).toBe('terminal');
    expect(agentPaneView(PTY_AGENT, 'activity')).toBe('activity');
    expect(isTerminalAgent(DEMO_AGENT)).toBe(false);
    expect(agentPaneView(DEMO_AGENT, 'terminal')).toBe('activity');
    // Live terminal announced but no session (yet): nothing to show in a terminal view.
    const noSession = { ...PTY_AGENT };
    delete noSession.sessionId;
    expect(agentPaneView(noSession, undefined)).toBe('activity');
  });

  it('have an estimated status and accept prompts until they end', () => {
    expect(isStatusEstimated(PTY_AGENT)).toBe(true);
    expect(isStatusEstimated(DEMO_AGENT)).toBe(false);
    expect(canPromptAgent({ ...PTY_AGENT, status: 'working' })).toBe(true);
    expect(canPromptAgent({ ...PTY_AGENT, status: 'done' })).toBe(false);
    expect(canPromptAgent({ ...DEMO_AGENT, status: 'working' })).toBe(false);
    expect(canPromptAgent({ ...DEMO_AGENT, status: 'idle' })).toBe(true);
  });
});

describe('lastLines', () => {
  it('keeps the last lines without trailing blanks', () => {
    expect(lastLines('a\nb\nc\nd\n\n  \n', 2)).toBe('c\nd');
    expect(lastLines('one', 5)).toBe('one');
  });
});

describe('error data', () => {
  it('reads HarnessUnavailable data defensively', () => {
    const err = new DaemonError(ErrorCode.HarnessUnavailable, 'not found', {
      harnessId: 'claude-acp',
      reason: 'not found',
      installHint: 'npm i -g x',
    });
    expect(harnessUnavailableOf(err)).toEqual({
      harnessId: 'claude-acp',
      reason: 'not found',
      installHint: 'npm i -g x',
    });
    expect(installHintOf(err)).toBe('npm i -g x');
    const alt = new DaemonError(ErrorCode.HarnessUnavailable, 'gone', {
      harnessId: 'x-acp',
      reason: 'missing',
      alternative: 'x-cli',
      installHint: 7,
    });
    expect(harnessUnavailableOf(alt)).toEqual({
      harnessId: 'x-acp',
      reason: 'missing',
      alternative: 'x-cli',
    });
    expect(harnessUnavailableOf(new DaemonError(ErrorCode.HarnessUnavailable, 'x'))).toEqual({
      harnessId: '',
      reason: 'x',
    });
    expect(harnessUnavailableOf(new DaemonError(ErrorCode.GitError, 'x'))).toBeNull();
    expect(installHintOf(new Error('x'))).toBeNull();
  });

  it('reads GitError data, dropping malformed entries', () => {
    const err = new DaemonError(ErrorCode.GitError, 'dirty', {
      dirty: ['/wt/a', 3, '/wt/b'],
      stderr: '',
    });
    expect(gitErrorOf(err)).toEqual({ dirty: ['/wt/a', '/wt/b'] });
    expect(gitErrorOf(new DaemonError(ErrorCode.GitError, 'x', 'text'))).toEqual({});
    expect(gitErrorOf(new DaemonError(ErrorCode.AgentNotFound, 'x'))).toBeNull();
  });
});

describe('availableAlternative', () => {
  it('suggests only a listed, available harness named by the daemon', () => {
    expect(availableAlternative(HARNESSES, 'demo')?.id).toBe('demo');
    // Listed but not available, unknown, or nothing named: no suggestion.
    expect(availableAlternative(HARNESSES, 'aider')).toBeNull();
    expect(availableAlternative(HARNESSES, 'nope')).toBeNull();
    expect(availableAlternative(HARNESSES, undefined)).toBeNull();
    expect(availableAlternative(null, 'demo')).toBeNull();
  });
});
