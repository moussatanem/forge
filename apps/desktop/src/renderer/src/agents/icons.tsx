// Small stroke icons (16px grid, currentColor). Hand-drawn SVG, no icon dependency.
import type { ToolKind } from '@forge/protocol';

interface IconProps {
  readonly className?: string;
}

function Svg({
  className = 'h-4 w-4',
  children,
}: IconProps & { children: React.ReactNode }): React.JSX.Element {
  return (
    <svg
      viewBox="0 0 16 16"
      className={className}
      fill="none"
      stroke="currentColor"
      strokeWidth="1.3"
      strokeLinecap="round"
      strokeLinejoin="round"
      aria-hidden="true"
    >
      {children}
    </svg>
  );
}

export function TerminalIcon(p: IconProps): React.JSX.Element {
  return (
    <Svg {...p}>
      <rect x="1.75" y="2.75" width="12.5" height="10.5" rx="1.5" />
      <path d="M4.5 6l2 2-2 2M8.5 10.5h3" />
    </Svg>
  );
}

export function AgentsIcon(p: IconProps): React.JSX.Element {
  return (
    <Svg {...p}>
      <rect x="1.75" y="1.75" width="5.25" height="5.25" rx="1" />
      <rect x="9" y="1.75" width="5.25" height="5.25" rx="1" />
      <rect x="1.75" y="9" width="5.25" height="5.25" rx="1" />
      <rect x="9" y="9" width="5.25" height="5.25" rx="1" />
    </Svg>
  );
}

export function InboxIcon(p: IconProps): React.JSX.Element {
  return (
    <Svg {...p}>
      <path d="M1.75 9.25l1.9-6a1 1 0 0 1 .95-.7h6.8a1 1 0 0 1 .95.7l1.9 6" />
      <path d="M1.75 9.25v3.5a1 1 0 0 0 1 1h10.5a1 1 0 0 0 1-1v-3.5h-3.5l-1 1.75h-3.5l-1-1.75z" />
    </Svg>
  );
}

export function PlusIcon(p: IconProps): React.JSX.Element {
  return (
    <Svg {...p}>
      <path d="M8 3v10M3 8h10" />
    </Svg>
  );
}

export function ChevronIcon(p: IconProps & { open: boolean }): React.JSX.Element {
  return (
    <Svg
      className={`${p.className ?? 'h-3 w-3'} transition-transform ${p.open ? 'rotate-90' : ''}`}
    >
      <path d="M6 4l4 4-4 4" />
    </Svg>
  );
}

export function CheckIcon(p: IconProps): React.JSX.Element {
  return (
    <Svg {...p}>
      <path d="M3.5 8.5l3 3 6-7" />
    </Svg>
  );
}

const KIND_PATHS: Readonly<Record<ToolKind, React.JSX.Element>> = {
  read: (
    <>
      <path d="M4 1.75h5.5l3 3v9.5H4z" />
      <path d="M6 8h4.5M6 10.5h4.5" />
    </>
  ),
  edit: (
    <>
      <path d="M10.5 2.5l3 3-7.5 7.5H3v-3z" />
      <path d="M9 4l3 3" />
    </>
  ),
  delete: (
    <>
      <path d="M2.5 4h11M6 4V2.5h4V4M4 4l.75 9.5h6.5L12 4" />
    </>
  ),
  move: (
    <>
      <path d="M2 8h11M10 5l3 3-3 3" />
    </>
  ),
  search: (
    <>
      <circle cx="7" cy="7" r="4.25" />
      <path d="M10.25 10.25l3.5 3.5" />
    </>
  ),
  execute: (
    <>
      <path d="M3 4.5l3.5 3.5L3 11.5M8 12h5" />
    </>
  ),
  think: (
    <>
      <circle cx="8" cy="7" r="4.5" />
      <path d="M6.5 13.5h3" />
    </>
  ),
  fetch: (
    <>
      <circle cx="8" cy="8" r="6" />
      <path d="M2 8h12M8 2c2 2 2 10 0 12M8 2c-2 2-2 10 0 12" />
    </>
  ),
  switchMode: (
    <>
      <path d="M3 5h9l-2.5-2.5M13 11H4l2.5 2.5" />
    </>
  ),
  other: (
    <>
      <circle cx="8" cy="8" r="2" />
    </>
  ),
};

export function ToolKindIcon({
  kind,
  className,
}: IconProps & { kind: ToolKind }): React.JSX.Element {
  return <Svg className={className ?? 'h-3.5 w-3.5'}>{KIND_PATHS[kind]}</Svg>;
}
