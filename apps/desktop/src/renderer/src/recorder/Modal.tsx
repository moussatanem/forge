/** Centered modal shell shared by the recorder dialogs (Escape and backdrop click close). */
export function Modal({
  label,
  onClose,
  busy = false,
  children,
}: {
  label: string;
  onClose: () => void;
  busy?: boolean;
  children: React.ReactNode;
}): React.JSX.Element {
  return (
    <div
      className="fixed inset-0 z-40 flex items-start justify-center bg-black/45 pt-[12vh]"
      onMouseDown={() => {
        if (!busy) onClose();
      }}
    >
      <div
        role="dialog"
        aria-label={label}
        className="flex max-h-[80vh] w-[min(520px,92vw)] flex-col overflow-hidden rounded-lg border border-white/10 bg-panel shadow-2xl shadow-black/50"
        onMouseDown={(e) => {
          e.stopPropagation();
        }}
        onKeyDown={(e) => {
          if (e.key === 'Escape' && !busy) {
            e.preventDefault();
            e.stopPropagation();
            onClose();
          }
        }}
      >
        <header className="border-b border-line px-5 py-3.5">
          <h2 className="text-sm font-medium text-fg">{label}</h2>
        </header>
        {children}
      </div>
    </div>
  );
}
