import { closeTabById, runCommand } from '../commands';
import { formatKeys, KEYMAP } from '../keymap';
import { PLATFORM } from '../platform';
import { useApp } from '../store/app';
import { useLayout } from '../store/layout';
import { findPane, type TabState } from './tree';

function keysFor(id: string): string {
  const spec = KEYMAP.find((c) => c.id === id)?.keys[PLATFORM] ?? '';
  return formatKeys(spec, PLATFORM).join(PLATFORM === 'mac' ? '' : '+');
}

function useTabTitle(tab: TabState): string {
  return useApp((s) => {
    const pane = findPane(tab.root, tab.focusedPaneId);
    const info = pane?.sessionId !== undefined ? s.sessions[pane.sessionId] : undefined;
    return info?.title ?? 'Terminal';
  });
}

function CloseIcon(): React.JSX.Element {
  return (
    <svg viewBox="0 0 12 12" className="h-3 w-3" aria-hidden="true">
      <path d="M3 3l6 6M9 3l-6 6" stroke="currentColor" strokeWidth="1.3" strokeLinecap="round" />
    </svg>
  );
}

function Tab({
  tab,
  active,
  index,
}: {
  tab: TabState;
  active: boolean;
  index: number;
}): React.JSX.Element {
  const title = useTabTitle(tab);
  return (
    <div
      role="tab"
      aria-selected={active}
      data-testid="tab"
      onMouseDown={(e) => {
        if (e.button === 1) {
          e.preventDefault();
          closeTabById(tab.id);
          return;
        }
        useLayout
          .getState()
          .update((l) => (l.activeTabId === tab.id ? l : { ...l, activeTabId: tab.id }));
      }}
      className={`group flex h-full min-w-0 max-w-56 flex-1 basis-40 cursor-default items-center gap-2 border-r border-line px-3 text-xs select-none ${
        active ? 'bg-term text-fg' : 'text-muted hover:bg-white/[0.03] hover:text-fg'
      }`}
    >
      <span className="w-3 shrink-0 font-mono text-[10px] text-faint tabular-nums">
        {index + 1}
      </span>
      <span className="truncate">{title}</span>
      <button
        type="button"
        title={`Close tab (${keysFor('tab.close')})`}
        aria-label="Close tab"
        onMouseDown={(e) => {
          e.stopPropagation();
        }}
        onClick={() => {
          closeTabById(tab.id);
        }}
        className={`ml-auto flex h-5 w-5 shrink-0 items-center justify-center rounded text-faint hover:bg-white/10 hover:text-fg ${
          active ? 'visible' : 'invisible group-hover:visible'
        }`}
      >
        <CloseIcon />
      </button>
    </div>
  );
}

export function TabBar(): React.JSX.Element {
  const tabs = useLayout((s) => s.layout.tabs);
  const activeTabId = useLayout((s) => s.layout.activeTabId);
  return (
    <div role="tablist" className="flex h-9 shrink-0 items-stretch border-b border-line bg-chrome">
      <div className="flex min-w-0 flex-1 items-stretch overflow-hidden">
        {tabs.map((t, i) => (
          <Tab key={t.id} tab={t} index={i} active={t.id === activeTabId} />
        ))}
        <button
          type="button"
          title={`New tab (${keysFor('tab.new')})`}
          aria-label="New tab"
          onClick={() => {
            runCommand('tab.new');
          }}
          className="flex w-9 shrink-0 items-center justify-center text-muted hover:bg-white/[0.03] hover:text-fg"
        >
          <svg viewBox="0 0 12 12" className="h-3 w-3" aria-hidden="true">
            <path d="M6 2v8M2 6h8" stroke="currentColor" strokeWidth="1.3" strokeLinecap="round" />
          </svg>
        </button>
      </div>
      <button
        type="button"
        onClick={() => {
          runCommand('palette.toggle');
        }}
        className="mx-2 my-1.5 flex items-center gap-2 rounded border border-line px-2 text-[11px] text-muted hover:border-white/15 hover:text-fg"
      >
        Commands
        <kbd className="kbd">{keysFor('palette.toggle')}</kbd>
      </button>
    </div>
  );
}
