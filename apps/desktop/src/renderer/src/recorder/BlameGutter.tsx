import type { BlameResult, DiffFile, DiffLine } from '@forge/protocol';
import { useCallback, useEffect, useRef, useState } from 'react';
import { call } from '../daemon';
import { openAgentTab } from '../sidebar/controller';
import { useRecorder } from '../store/recorder';
import { lineOrigin, originLabel, originTitle } from './flows';

type Entry = BlameResult | 'loading' | 'error';
const EMPTY: Readonly<Record<string, Entry>> = {};

const CHIP_WIDTH = 'w-28';
/** Bar colors cycled by origin index, so neighbouring ranges differ. */
const BARS = ['bg-accent/60', 'bg-st-done/60', 'bg-warn/60', 'bg-diff-add/60', 'bg-muted/60'];

export interface BlameGutterApi {
  readonly enabled: boolean;
  readonly toggle: () => void;
  /** Per-line gutter for `WorktreeDiffView`; undefined while blame is off. */
  readonly gutter: ((file: DiffFile, line: DiffLine) => React.ReactNode) | undefined;
}

/**
 * Blame state of a diff view: fetches `recorder.blame` for the open files while enabled and
 * renders a chip at the first line of each range. A click opens the agent's tab with its
 * timeline at the step.
 */
export function useBlameGutter(
  worktreePath: string,
  openPaths: ReadonlySet<string>,
  generation: string,
): BlameGutterApi {
  const [enabled, setEnabled] = useState(false);
  // Results are keyed by the diff's identity: a refreshed diff may change the files, and its
  // old blame is then simply not found.
  const key = `${worktreePath}\0${generation}`;
  const [store, setStore] = useState<{ key: string; data: Readonly<Record<string, Entry>> }>({
    key,
    data: {},
  });
  const blame = store.key === key ? store.data : EMPTY;
  const requested = useRef(new Set<string>());

  useEffect(() => {
    if (!enabled) return;
    for (const path of openPaths) {
      const id = `${key}\0${path}`;
      if (requested.current.has(id)) continue;
      requested.current.add(id);
      const put = (entry: Entry): void => {
        setStore((s) => ({ key, data: { ...(s.key === key ? s.data : {}), [path]: entry } }));
      };
      put('loading');
      call('recorder.blame', { dir: worktreePath, path })
        .then(put)
        .catch(() => {
          put('error');
        });
    }
  }, [enabled, openPaths, worktreePath, key]);

  const gutter = useCallback(
    (file: DiffFile, line: DiffLine): React.ReactNode => {
      const entry = blame[file.path];
      const blank = <span className={`${CHIP_WIDTH} shrink-0`} aria-hidden />;
      if (line.newNo === undefined) return blank;
      if (entry === undefined || entry === 'loading') return blank;
      if (entry === 'error') {
        return line.newNo === 1 ? (
          <span className={`${CHIP_WIDTH} shrink-0 truncate text-[10px] text-faint`}>no blame</span>
        ) : (
          blank
        );
      }
      const hit = lineOrigin(entry, line.newNo);
      if (hit === null) return blank;
      const bar = BARS[hit.index % BARS.length] ?? '';
      const o = hit.origin;
      return (
        <span className={`flex ${CHIP_WIDTH} shrink-0 items-center gap-1 pr-1`}>
          <span className={`h-full w-0.5 self-stretch ${bar}`} aria-hidden />
          {hit.first && (
            <button
              type="button"
              data-testid="blame-chip"
              title={originTitle(o)}
              disabled={o.type !== 'step'}
              className="min-w-0 truncate rounded border border-line px-1 text-[10px] leading-4 text-muted hover:border-accent/50 hover:text-fg disabled:hover:border-line disabled:hover:text-muted"
              onClick={() => {
                if (o.type !== 'step') return;
                useRecorder.getState().setFocus({ runId: o.runId, seq: o.seq });
                openAgentTab(o.agentId);
              }}
            >
              {originLabel(o)}
            </button>
          )}
        </span>
      );
    },
    [blame],
  );

  return {
    enabled,
    toggle: () => {
      setEnabled((e) => !e);
    },
    gutter: enabled ? gutter : undefined,
  };
}
