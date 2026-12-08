import { useEffect } from 'react';
import type { ConnectionState } from '../../shared/bridge';
import { ControlRoomOverlay } from './agents/ControlRoomOverlay';
import { Composer } from './composer/Composer';
import { RemoveAgentDialog } from './agents/RemoveAgentDialog';
import { StatusBar } from './chrome/StatusBar';
import { InboxSlideOver } from './inbox/InboxSlideOver';
import { ConfirmDialog } from './sidebar/ConfirmDialog';
import { Sidebar } from './sidebar/Sidebar';
import { useWorkspace } from './store/workspace';
import { SplitView } from './layout/SplitView';
import { TabBar } from './layout/TabBar';
import { activeTab, panesOf } from './layout/tree';
import { CommandPalette } from './palette/CommandPalette';
import { JumpPalette } from './palette/JumpPalette';
import { useAgents } from './store/agents';
import { useApp } from './store/app';
import { useLayout } from './store/layout';
import { findPaneTerminal } from './terminal/registry';

function ConnectionNotice({
  conn,
  restored,
}: {
  conn: ConnectionState;
  restored: boolean;
}): React.JSX.Element | null {
  if (conn.status === 'failed' || conn.status === 'incompatible') {
    return (
      <div className="absolute inset-0 z-20 flex items-center justify-center bg-term">
        <div className="max-w-lg px-6">
          <h2 className="text-sm font-medium text-fg">
            {conn.status === 'failed'
              ? 'The Forge daemon is not running'
              : 'The running daemon speaks a different protocol'}
          </h2>
          {conn.detail !== undefined && (
            <p className="mt-2 font-mono text-xs leading-relaxed break-words text-muted">
              {conn.detail}
            </p>
          )}
          <p className="mt-4 text-xs text-faint">
            {conn.status === 'failed'
              ? 'Forge keeps retrying and connects as soon as the daemon is available.'
              : 'Stop the old daemon (it is shared by every Forge window) and restart Forge.'}
          </p>
        </div>
      </div>
    );
  }
  if (!restored) {
    return (
      <div className="absolute inset-0 z-20 flex items-center justify-center bg-term text-xs text-muted">
        {conn.status === 'lost' ? 'Waiting for the daemon' : 'Connecting to the daemon'}
      </div>
    );
  }
  if (conn.status === 'lost' || conn.status === 'connecting') {
    return (
      <div className="absolute inset-x-0 top-0 z-20 border-b border-line bg-chrome px-3 py-1.5 text-xs text-warn">
        Connection to the daemon lost; reconnecting. Sessions keep running.
      </div>
    );
  }
  return null;
}

export function App(): React.JSX.Element {
  const restored = useLayout((s) => s.restored);
  const tab = useLayout((s) => activeTab(s.layout));
  // Only the active workspace's tree renders; other workspaces' terminals stay registered (and
  // attached) in terminal/registry, just detached from the DOM.
  const workspace = useLayout((s) => s.workspaces.active);
  const conn = useApp((s) => s.connection);
  const paletteOpen = useApp((s) => s.paletteOpen);
  const overlayOpen = useApp((s) => s.inboxOpen || s.controlRoomOpen);
  const confirming = useWorkspace((s) => s.confirmation !== null);
  const dialogOpen = useAgents((s) => s.newAgentOpen || s.removeTarget !== null) || confirming;
  const sidebarOpen = useWorkspace((s) => s.sidebarOpen);
  const focusedPaneId = tab?.focusedPaneId;

  // Keyboard focus follows the focused pane (after commands, tab switches, palette close).
  // Agent panes focus their own prompt box.
  useEffect(() => {
    if (paletteOpen || dialogOpen || overlayOpen || focusedPaneId === undefined) return;
    findPaneTerminal(focusedPaneId)?.focus();
  }, [focusedPaneId, tab?.id, workspace, paletteOpen, dialogOpen, overlayOpen]);

  return (
    <div className="flex h-full flex-col bg-term text-fg">
      <div className="flex min-h-0 flex-1">
        {sidebarOpen && <Sidebar />}
        <div className="relative min-w-0 flex-1">
          <section className="absolute inset-0 flex flex-col">
            <TabBar />
            <main className="relative min-h-0 flex-1">
              {restored && tab !== null && (
                <SplitView
                  key={`${workspace}:${tab.id}`}
                  tabId={tab.id}
                  node={tab.root}
                  focusedPaneId={tab.focusedPaneId}
                  multi={panesOf(tab.root).length > 1}
                />
              )}
            </main>
          </section>
          <InboxSlideOver />
          <ControlRoomOverlay />
          <ConnectionNotice conn={conn} restored={restored} />
        </div>
      </div>
      <StatusBar />
      <CommandPalette />
      <JumpPalette />
      <Composer />
      <ConfirmDialog />
      <RemoveAgentDialog />
    </div>
  );
}
