import { describe, expect, it } from 'vitest';
import {
  blockedFor,
  canPrompt,
  isBusy,
  isEnded,
  planProgress,
  relPath,
  shortDuration,
  shortPath,
} from './format';

describe('agent formatting', () => {
  it('formats elapsed time', () => {
    expect(shortDuration(1000)).toBe('now');
    expect(shortDuration(42_000)).toBe('42s');
    expect(shortDuration(5 * 60_000)).toBe('5m');
    expect(shortDuration(3 * 3600_000)).toBe('3h');
    expect(shortDuration(3 * 86400_000)).toBe('3d');
    expect(shortDuration(-5)).toBe('now');
    expect(blockedFor(9_000)).toBe('9s');
    expect(blockedFor(185_000)).toBe('3m 05s');
    expect(blockedFor(3_720_000)).toBe('1h 02m');
  });

  it('shows paths relative to the agent folder', () => {
    expect(relPath('/w/a/b.ts', '/w')).toBe('a/b.ts');
    expect(relPath('/w/a/b.ts', '/w/')).toBe('a/b.ts');
    expect(relPath('/w', '/w')).toBe('/w');
    expect(relPath('/wx/a', '/w')).toBe('/wx/a');
    expect(relPath('/w/a', undefined)).toBe('/w/a');
    expect(shortPath('/a/b/c/d/e', 3)).toBe('…/c/d/e');
    expect(shortPath('/a/b', 3)).toBe('/a/b');
  });

  it('derives what the controls allow from the status', () => {
    expect(canPrompt('idle') && canPrompt('waitingInput')).toBe(true);
    expect(canPrompt('working') || canPrompt('done') || canPrompt('starting')).toBe(false);
    expect(isBusy('working') && isBusy('waitingApproval')).toBe(true);
    expect(isBusy('idle')).toBe(false);
    expect(isEnded('done') && isEnded('error')).toBe(true);
    expect(
      planProgress([
        { content: 'a', priority: 'low', status: 'completed' },
        { content: 'b', priority: 'low', status: 'pending' },
      ]),
    ).toBe('1/2');
  });
});
