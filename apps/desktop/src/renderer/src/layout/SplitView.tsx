import { Group, Panel, Separator } from 'react-resizable-panels';
import { useLayout } from '../store/layout';
import { AgentPane } from '../agents/AgentPane';
import { TerminalView } from '../terminal/TerminalView';
import { setRatio, updateTabRoot, type LayoutNode } from './tree';

interface Props {
  readonly tabId: string;
  readonly node: LayoutNode;
  readonly focusedPaneId: string;
  readonly multi: boolean;
}

/** Renders a split tree: panes are terminals or agent details, splits are resizable two-panel groups. */
export function SplitView({ tabId, node, focusedPaneId, multi }: Props): React.JSX.Element {
  if (node.type === 'pane' && node.kind === 'agent') {
    return (
      <AgentPane
        paneId={node.id}
        agentId={node.agentId}
        focused={node.id === focusedPaneId}
        showFocus={multi}
      />
    );
  }
  if (node.type === 'pane') {
    return (
      <TerminalView
        paneId={node.id}
        sessionId={node.sessionId}
        focused={node.id === focusedPaneId}
        showFocus={multi}
      />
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
