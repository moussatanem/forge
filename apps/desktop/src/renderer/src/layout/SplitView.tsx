import { Group, Panel, Separator } from 'react-resizable-panels';
import { useLayout } from '../store/layout';
import { AgentPane } from '../agents/AgentPane';
import { WorktreeDiffView } from '../diff/WorktreeDiffView';
import { TerminalView } from '../terminal/TerminalView';
import { PaneDropZones } from './PaneDropZones';
import {
  isAgentPane,
  isDiffPane,
  setRatio,
  updateTabRoot,
  type LayoutNode,
  type PaneNode,
} from './tree';

interface Props {
  readonly tabId: string;
  readonly node: LayoutNode;
  readonly focusedPaneId: string;
  readonly multi: boolean;
}

function PaneBody({
  node,
  focusedPaneId,
  multi,
}: {
  node: PaneNode;
  focusedPaneId: string;
  multi: boolean;
}): React.JSX.Element {
  if (isAgentPane(node)) {
    return (
      <AgentPane
        paneId={node.id}
        agentId={node.agentId}
        focused={node.id === focusedPaneId}
        showFocus={multi}
      />
    );
  }
  if (isDiffPane(node)) {
    return (
      <div className="h-full w-full" data-pane-id={node.id}>
        <WorktreeDiffView
          worktreePath={node.worktreePath}
          {...(node.base !== undefined && { base: node.base })}
        />
      </div>
    );
  }
  return (
    <TerminalView
      paneId={node.id}
      sessionId={node.sessionId}
      focused={node.id === focusedPaneId}
      showFocus={multi}
    />
  );
}

/** Renders a split tree: panes are terminals or agent details, splits are resizable two-panel groups. */
export function SplitView({ tabId, node, focusedPaneId, multi }: Props): React.JSX.Element {
  if (node.type === 'pane') {
    return (
      <div className="relative h-full w-full">
        <PaneBody node={node} focusedPaneId={focusedPaneId} multi={multi} />
        <PaneDropZones paneId={node.id} tabId={tabId} />
      </div>
    );
  }
  const a = `${node.id}:a`;
  const b = `${node.id}:b`;
  const row = node.direction === 'row';
  return (
    <Group
      id={node.id}
      orientation={row ? 'horizontal' : 'vertical'}
      defaultLayout={{ [a]: node.ratio * 100, [b]: (1 - node.ratio) * 100 }}
      onLayoutChanged={(layout) => {
        const pct = layout[a];
        if (pct === undefined) return;
        useLayout
          .getState()
          .update((l) => updateTabRoot(l, tabId, (root) => setRatio(root, node.id, pct / 100)));
      }}
      className="h-full w-full"
    >
      <Panel id={a} minSize="5%">
        <SplitView tabId={tabId} node={node.first} focusedPaneId={focusedPaneId} multi={multi} />
      </Panel>
      <Separator
        className={`relative bg-line transition-colors hover:bg-accent/60 data-[separator=active]:bg-accent ${
          row ? 'w-px' : 'h-px'
        }`}
      />
      <Panel id={b} minSize="5%">
        <SplitView tabId={tabId} node={node.second} focusedPaneId={focusedPaneId} multi={multi} />
      </Panel>
    </Group>
  );
}
