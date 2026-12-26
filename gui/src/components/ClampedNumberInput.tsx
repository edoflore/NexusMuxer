import React, { useEffect, useState } from "react";

interface ClampedNumberInputProps {
  value: number;
  min: number;
  max?: number;
  step?: number;
  integer?: boolean;
  fallback: number;
  title?: string;
  className?: string;
  style?: React.CSSProperties;
  onCommit: (next: number) => void;
}

function clampValue(raw: number, min: number, max?: number, integer?: boolean): number {
  let clamped = Math.max(min, raw);
  if (max !== undefined) {
    clamped = Math.min(max, clamped);
  }
  if (integer) {
    clamped = Math.round(clamped);
    clamped = Math.max(min, clamped);
    if (max !== undefined) {
      clamped = Math.min(max, clamped);
    }
  }
  return clamped;
}

export const ClampedNumberInput: React.FC<ClampedNumberInputProps> = ({
  value,
  min,
  max,
  step,
  integer = false,
  fallback,
  title,
  className,
  style,
  onCommit,
}) => {
  const [editing, setEditing] = useState(false);
  const [draft, setDraft] = useState(() => String(value));

  useEffect(() => {
    setEditing(false);
  }, [min, max, integer]);

  const handleFocus = () => {
    setDraft(String(value));
    setEditing(true);
  };

  const handleChange = (e: React.ChangeEvent<HTMLInputElement>) => {
    const raw = e.target.value;
    if (raw.trim() === "" || raw === "-") {
      setDraft(raw);
      return;
    }
    const parsed = Number.parseFloat(raw);
    if (!Number.isFinite(parsed)) {
      setDraft(raw);
      return;
    }
    const clamped = clampValue(parsed, min, max, integer);
    const outOfRange =
      parsed < min ||
      (max !== undefined && parsed > max) ||
      (integer && !Number.isInteger(parsed));
    setDraft(outOfRange ? String(clamped) : raw);
    onCommit(clamped);
  };

  const handleBlur = () => {
    const trimmed = draft.trim();
    const parsed = trimmed === "" ? Number.NaN : Number.parseFloat(trimmed);
    if (!Number.isFinite(parsed)) {
      const next = clampValue(fallback, min, max, integer);
      onCommit(next);
    } else {
      const next = clampValue(parsed, min, max, integer);
      if (next !== value) {
        onCommit(next);
      }
    }
    setEditing(false);
  };

  return (
    <input
      type="number"
      min={min}
      max={max}
      step={step}
      value={editing ? draft : String(value)}
      title={title}
      className={className}
      style={style}
      onFocus={handleFocus}
      onChange={handleChange}
      onBlur={handleBlur}
    />
  );
};
