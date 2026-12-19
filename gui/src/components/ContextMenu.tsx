import React, { useEffect, useLayoutEffect, useRef, useState } from "react";

export type ContextMenuEntry =
  | {
      type?: "action";
      id: string;
      label: string;
      icon?: React.ReactNode;
      shortcut?: string;
      disabled?: boolean;
      danger?: boolean;
      onSelect: () => void;
    }
  | {
      type: "separator";
      id: string;
    };

export interface ContextMenuState {
  x: number;
  y: number;
  items: ContextMenuEntry[];
}

interface ContextMenuProps {
  state: ContextMenuState | null;
  onClose: () => void;
}

export const ContextMenu: React.FC<ContextMenuProps> = ({ state, onClose }) => {
  const menuRef = useRef<HTMLDivElement | null>(null);
  const [coords, setCoords] = useState<{ left: number; top: number }>({ left: 0, top: 0 });

  useLayoutEffect(() => {
    if (!state) return;
    const margin = 8;
    const el = menuRef.current;
    const width = el?.offsetWidth ?? 260;
    const height = el?.offsetHeight ?? 260;

    const maxLeft = Math.max(margin, window.innerWidth - width - margin);
    const maxTop = Math.max(margin, window.innerHeight - height - margin);

    setCoords({
      left: Math.min(Math.max(margin, state.x), maxLeft),
      top: Math.min(Math.max(margin, state.y), maxTop),
    });
  }, [state]);

  useEffect(() => {
    if (!state) return;

    const handleMouseDown = (e: MouseEvent) => {
      if (menuRef.current && !menuRef.current.contains(e.target as Node)) {
        onClose();
      }
    };
    const handleKeyDown = (e: KeyboardEvent) => {
      if (e.key === "Escape") {
        onClose();
      }
    };
    const handleDismiss = () => onClose();

    document.addEventListener("mousedown", handleMouseDown, true);
    document.addEventListener("keydown", handleKeyDown, true);
    window.addEventListener("resize", handleDismiss);
    window.addEventListener("scroll", handleDismiss, true);
    window.addEventListener("blur", handleDismiss);

    return () => {
      document.removeEventListener("mousedown", handleMouseDown, true);
      document.removeEventListener("keydown", handleKeyDown, true);
      window.removeEventListener("resize", handleDismiss);
      window.removeEventListener("scroll", handleDismiss, true);
      window.removeEventListener("blur", handleDismiss);
    };
  }, [state, onClose]);

  if (!state || state.items.length === 0) return null;

  return (
    <div
      ref={menuRef}
      className="context-menu"
      style={{ left: coords.left, top: coords.top }}
      role="menu"
      onMouseDown={(e) => {
        // Keep any active text selection until "Copy" is executed
        e.preventDefault();
      }}
      onContextMenu={(e) => e.preventDefault()}
    >
      {state.items.map((item) => {
        if (item.type === "separator") {
          return <div key={item.id} className="context-menu-sep" role="separator" />;
        }

        return (
          <button
            key={item.id}
            type="button"
            role="menuitem"
            className={`context-menu-action ${item.danger ? "danger" : ""}`}
            disabled={item.disabled}
            onClick={() => {
              if (item.disabled) return;
              onClose();
              item.onSelect();
            }}
          >
            <span className="context-menu-left">
              <span className="context-menu-icon">{item.icon ?? null}</span>
              <span>{item.label}</span>
            </span>
            {item.shortcut && <span className="menu-shortcut">{item.shortcut}</span>}
          </button>
        );
      })}
    </div>
  );
};
