// Collapsible right panel of an agent tab: plan, files changed, usage and (Phase 5) the
// timeline. It renders a list of sections, so a feature adds a section instead of editing the
// panel; the timeline has its own explicit slot.
import { TimelinePanel } from '../recorder/TimelinePanel';

export interface RightPanelSection {
  readonly id: string;
  readonly title: string;
  /** Short text at the right of the title (counts, progress). */
  readonly aside?: string | undefined;
  readonly body: React.ReactNode;
}

function Section({ s }: { s: RightPanelSection }): React.JSX.Element {
  return (
    <section className="border-b border-line px-3 py-3" data-testid={`panel-${s.id}`}>
      <h3 className="mb-2 flex items-center text-[11px] font-medium text-muted">
        {s.title}
        {s.aside !== undefined && <span className="ml-auto font-normal text-faint">{s.aside}</span>}
      </h3>
      {s.body}
    </section>
  );
}

/** The flight-recorder timeline section of an agent's panel. */
export function TimelineSlot({ agentId }: { readonly agentId: string }): React.JSX.Element {
  return <TimelinePanel agentId={agentId} />;
}

export function RightPanel({
  sections,
  timeline,
}: {
  sections: readonly RightPanelSection[];
  /** The timeline section, rendered last (see `TimelineSlot`). */
  timeline?: React.ReactNode;
}): React.JSX.Element {
  return (
    <aside
      className="scroll-quiet hidden w-72 shrink-0 overflow-y-auto border-l border-line bg-chrome/40 @3xl:block"
      data-testid="agent-right-panel"
    >
      {sections.map((s) => (
        <Section key={s.id} s={s} />
      ))}
      {timeline}
    </aside>
  );
}
