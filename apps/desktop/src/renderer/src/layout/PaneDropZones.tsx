import { useState } from 'react';
import { useLayout } from '../store/layout';
import { edgeAt, TAB_DRAG_MIME, useTabDrag } from './tab-drag';
import { moveTabToPane, type DropEdge } from './tree';

const HIGHLIGHT: Record<DropEdge, string> = {
  left: 'inset-y-0 left-0 w-1/2',
  right: 'inset-y-0 right-0 w-1/2',
  top: 'inset-x-0 top-0 h-1/2',
  bottom: 'inset-x-0 bottom-0 h-1/2',
};

/**
 * Drop target over a pane while a tab is dragged: the nearest edge decides the split side. Does
 * nothing (and does not intercept the mouse) otherwise, so terminals keep every pointer event.
 */
export function PaneDropZones({
  paneId,
  tabId,
}: {
  paneId: string;
  tabId: string;
}): React.JSX.Element | null {
  const dragged = useTabDrag((s) => s.tabId);
  const [edge, setEdge] = useState<DropEdge | null>(null);
  if (dragged === null || dragged === tabId) return null;
  return (
    <div
      className="absolute inset-0 z-30"
      data-testid="pane-drop"
      data-pane-id={paneId}
      onDragOver={(e) => {
        if (!e.dataTransfer.types.includes(TAB_DRAG_MIME)) return;
        e.preventDefault();
        e.dataTransfer.dropEffect = 'move';
        const r = e.currentTarget.getBoundingClientRect();
        setEdge(edgeAt(e.clientX - r.left, e.clientY - r.top, r.width, r.height));
      }}
      onDragLeave={() => {
        setEdge(null);
      }}
      onDrop={(e) => {
        e.preventDefault();
        const id = e.dataTransfer.getData(TAB_DRAG_MIME);
        const r = e.currentTarget.getBoundingClientRect();
        const at = edgeAt(e.clientX - r.left, e.clientY - r.top, r.width, r.height);
        setEdge(null);
        useTabDrag.getState().end();
        if (id === '') return;
        useLayout.getState().update((l) => moveTabToPane(l, id, paneId, at));
      }}
    >
      {edge !== null && (
        <div
          className={`pointer-events-none absolute border border-accent bg-accent/20 ${HIGHLIGHT[edge]}`}
        />
      )}
    </div>
  );
}
