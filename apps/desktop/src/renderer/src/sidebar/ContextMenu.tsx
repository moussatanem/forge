import { useEffect, useRef } from 'react';

export interface MenuItem {
  readonly id: string;
  readonly label: string;
  readonly danger?: boolean;
  readonly disabled?: boolean;
  readonly run: () => void;
}

export interface MenuState {
  readonly x: number;
  readonly y: number;
  readonly items: readonly MenuItem[];
}

/** Small right-click menu; Escape, a click elsewhere or choosing an item closes it. */
export function ContextMenu({
  menu,
  onClose,
}: {
  menu: MenuState;
  onClose: () => void;
}): React.JSX.Element {
  const ref = useRef<HTMLDivElement>(null);
  useEffect(() => {
    ref.current?.querySelector('button')?.focus();
    const away = (e: MouseEvent): void => {
      if (!ref.current?.contains(e.target as Node)) onClose();
    };
    window.addEventListener('mousedown', away, true);
    return () => {
      window.removeEventListener('mousedown', away, true);
    };
  }, [onClose]);
  return (
    <div
      ref={ref}
      role="menu"
      data-testid="context-menu"
      className="fixed z-50 min-w-44 rounded border border-white/10 bg-panel py-1 text-xs shadow-xl shadow-black/50"
      style={{ left: menu.x, top: menu.y }}
      onKeyDown={(e) => {
        if (e.key === 'Escape') {
          e.preventDefault();
          e.stopPropagation();
          onClose();
        }
      }}
    >
      {menu.items.map((item) => (
        <button
          key={item.id}
          type="button"
          role="menuitem"
          disabled={item.disabled === true}
          data-testid={`menu-${item.id}`}
          className={`block w-full px-3 py-1.5 text-left text-fg/90 hover:bg-white/[0.06] disabled:opacity-40 ${
            item.danger === true ? 'hover:text-danger' : ''
          }`}
          onClick={() => {
            onClose();
            item.run();
          }}
        >
          {item.label}
        </button>
      ))}
    </div>
  );
}
