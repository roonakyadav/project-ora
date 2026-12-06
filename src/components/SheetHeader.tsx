import type { RefObject } from "react";
import { IconArrowLeft } from "./Icons";

interface SheetHeaderProps {
  headingId: string;
  title: string;
  subtitle?: string;
  backLabel?: string;
  backDisabled?: boolean;
  backRef?: RefObject<HTMLButtonElement | null>;
  onBack: () => void;
}

export function SheetHeader({
  headingId,
  title,
  subtitle,
  backLabel = "Back",
  backDisabled = false,
  backRef,
  onBack,
}: SheetHeaderProps) {
  return (
    <div className="ora-sheet-nav">
      <div className="ora-sheet-head">
        <h2 id={headingId} className="ora-sheet-title">
          {title}
        </h2>
        {subtitle ? <p className="ora-sheet-subtitle">{subtitle}</p> : null}
      </div>
      <button
        ref={backRef}
        type="button"
        className="ora-btn ora-btn-ghost ora-btn-sm"
        onClick={onBack}
        disabled={backDisabled}
      >
        <IconArrowLeft size={13} />
        <span>{backLabel}</span>
      </button>
    </div>
  );
}
