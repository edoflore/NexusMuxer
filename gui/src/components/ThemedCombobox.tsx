import React, { useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState } from "react";
import { createPortal } from "react-dom";
import { ChevronDown } from "lucide-react";

export interface ComboboxOption {
  value: string;
  label?: string;
}

interface ThemedComboboxProps {
  value: string;
  placeholder?: string;
  options: readonly ComboboxOption[];
  onChange: (value: string) => void;
  disabled?: boolean;
  clearLabel?: string;
}

interface DropdownPosition {
  left: number;
  width: number;
  top?: number;
  bottom?: number;
  maxHeight: number;
}

export const ThemedCombobox: React.FC<ThemedComboboxProps> = ({
  value,
  placeholder,
  options,
  onChange,
  disabled = false,
  clearLabel,
}) => {
  const [open, setOpen] = useState(false);
  const [showAll, setShowAll] = useState(true);
  const [highlightedIndex, setHighlightedIndex] = useState<number>(-1);
  const [position, setPosition] = useState<DropdownPosition | null>(null);

  const wrapRef = useRef<HTMLDivElement | null>(null);
  const inputRef = useRef<HTMLInputElement | null>(null);
  const dropdownRef = useRef<HTMLDivElement | null>(null);
  const optionRefs = useRef<Array<HTMLButtonElement | null>>([]);

  const filteredOptions = useMemo(() => {
    const query = value.trim().toLowerCase();
    if (
      showAll ||
      query === "" ||
      options.some((opt) => opt.value.toLowerCase() === query)
    ) {
      return options;
    }
    return options.filter(
      (opt) =>
        opt.value.toLowerCase().includes(query) ||
        (opt.label ? opt.label.toLowerCase().includes(query) : false)
    );
  }, [options, showAll, value]);

  const showClearRow = Boolean(clearLabel && value.trim() !== "");

  const computePosition = useCallback(() => {
    const el = wrapRef.current;
    if (!el) return;
    const rect = el.getBoundingClientRect();
    const margin = 8;
    const width = Math.min(Math.max(rect.width, 168), window.innerWidth - margin * 2);
    const left = Math.max(margin, Math.min(rect.left, window.innerWidth - width - margin));
    const spaceBelow = window.innerHeight - rect.bottom - margin;
    const spaceAbove = rect.top - margin;

    if (spaceBelow < 180 && spaceAbove > spaceBelow) {
      setPosition({
        left,
        width,
        bottom: window.innerHeight - rect.top + 2,
        maxHeight: Math.max(120, Math.min(260, spaceAbove - 4)),
      });
    } else {
      setPosition({
        left,
        width,
        top: rect.bottom + 2,
        maxHeight: Math.max(120, Math.min(260, spaceBelow - 4)),
      });
    }
  }, []);

  useLayoutEffect(() => {
    if (!open) return;
    computePosition();
  }, [open, computePosition, filteredOptions.length, showClearRow]);

  useEffect(() => {
    if (!open) return;

    const handleMouseDown = (e: MouseEvent) => {
      const target = e.target as Node;
      if (wrapRef.current?.contains(target)) return;
      if (dropdownRef.current?.contains(target)) return;
      setOpen(false);
    };

    const handleResize = () => setOpen(false);

    const handleScroll = (e: Event) => {
      const target = e.target as Node | null;
      if (target && dropdownRef.current?.contains(target)) return;
      setOpen(false);
    };

    document.addEventListener("mousedown", handleMouseDown);
    window.addEventListener("resize", handleResize);
    window.addEventListener("scroll", handleScroll, true);

    return () => {
      document.removeEventListener("mousedown", handleMouseDown);
      window.removeEventListener("resize", handleResize);
      window.removeEventListener("scroll", handleScroll, true);
    };
  }, [open]);

  useEffect(() => {
    if (!open || highlightedIndex < 0) return;
    const el = optionRefs.current[highlightedIndex];
    el?.scrollIntoView({ block: "nearest" });
  }, [open, highlightedIndex]);

  const selectValue = (next: string) => {
    onChange(next);
    setOpen(false);
    setHighlightedIndex(-1);
  };

  const handleToggle = (e: React.MouseEvent<HTMLButtonElement>) => {
    e.preventDefault();
    if (disabled) return;
    if (open) {
      setOpen(false);
    } else {
      setShowAll(true);
      const exactIdx = options.findIndex(
        (opt) => opt.value.toLowerCase() === value.trim().toLowerCase()
      );
      setHighlightedIndex(exactIdx);
      setOpen(true);
      inputRef.current?.focus();
    }
  };

  const handleKeyDown = (e: React.KeyboardEvent<HTMLInputElement>) => {
    if (disabled) return;
    if (e.key === "ArrowDown") {
      e.preventDefault();
      if (!open) {
        setShowAll(true);
        setOpen(true);
        setHighlightedIndex(filteredOptions.length > 0 ? 0 : -1);
      } else if (filteredOptions.length > 0) {
        setHighlightedIndex((prev) => (prev + 1) % filteredOptions.length);
      }
    } else if (e.key === "ArrowUp") {
      e.preventDefault();
      if (!open) {
        setShowAll(true);
        setOpen(true);
        setHighlightedIndex(filteredOptions.length > 0 ? filteredOptions.length - 1 : -1);
      } else if (filteredOptions.length > 0) {
        setHighlightedIndex((prev) =>
          prev <= 0 ? filteredOptions.length - 1 : prev - 1
        );
      }
    } else if (e.key === "Enter" && open && highlightedIndex >= 0) {
      const chosen = filteredOptions[highlightedIndex];
      if (chosen) {
        e.preventDefault();
        selectValue(chosen.value);
      }
    } else if (e.key === "Escape") {
      if (open) {
        e.preventDefault();
        e.stopPropagation();
        setOpen(false);
      }
    } else if (e.key === "Tab") {
      setOpen(false);
    }
  };

  return (
    <div ref={wrapRef} className="combobox-wrap">
      <input
        ref={inputRef}
        type="text"
        className="combobox-input"
        value={value}
        placeholder={placeholder}
        disabled={disabled}
        autoComplete="off"
        spellCheck={false}
        role="combobox"
        aria-expanded={open}
        aria-autocomplete="list"
        onFocus={() => {
          if (disabled) return;
          setShowAll(true);
          setOpen(true);
        }}
        onChange={(e) => {
          setShowAll(false);
          setHighlightedIndex(0);
          if (!open) setOpen(true);
          onChange(e.target.value);
        }}
        onKeyDown={handleKeyDown}
        onBlur={() => setOpen(false)}
      />
      <button
        type="button"
        className={`combobox-toggle ${open ? "open" : ""}`}
        tabIndex={-1}
        disabled={disabled}
        aria-hidden="true"
        onMouseDown={handleToggle}
      >
        <ChevronDown size={13} />
      </button>

      {open &&
        position &&
        createPortal(
          <div
            ref={dropdownRef}
            className="combobox-dropdown"
            role="listbox"
            style={{
              left: position.left,
              width: position.width,
              top: position.top,
              bottom: position.bottom,
              maxHeight: position.maxHeight,
            }}
          >
            {showClearRow && (
              <>
                <button
                  type="button"
                  className="combobox-option combobox-option-clear"
                  onMouseDown={(e) => {
                    e.preventDefault();
                    selectValue("");
                  }}
                >
                  <span>{clearLabel}</span>
                </button>
                <div className="combobox-sep" />
              </>
            )}

            {filteredOptions.map((opt, idx) => {
              const isSelected =
                value.trim().toLowerCase() === opt.value.toLowerCase();
              const isHighlighted = idx === highlightedIndex;
              return (
                <button
                  key={opt.value}
                  ref={(el) => {
                    optionRefs.current[idx] = el;
                  }}
                  type="button"
                  role="option"
                  aria-selected={isSelected}
                  className={`combobox-option ${isSelected ? "selected" : ""} ${
                    isHighlighted ? "highlighted" : ""
                  }`}
                  onMouseEnter={() => setHighlightedIndex(idx)}
                  onMouseDown={(e) => {
                    e.preventDefault();
                    selectValue(opt.value);
                  }}
                >
                  <span className="combobox-option-code mono">{opt.value}</span>
                  {opt.label && (
                    <span className="combobox-option-label">{opt.label}</span>
                  )}
                </button>
              );
            })}
          </div>,
          document.body
        )}
    </div>
  );
};
