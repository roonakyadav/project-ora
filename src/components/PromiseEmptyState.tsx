import type { PromiseStatus } from "../types/ora";
import { BrandMark } from "./BrandMark";
import { IconBolt, IconPlus } from "./Icons";

interface PromiseEmptyStateProps {
  activeTab: PromiseStatus;
  onQuickCapture: () => void;
  onAddPromise: () => void;
}

export function PromiseEmptyState({
  activeTab,
  onQuickCapture,
  onAddPromise,
}: PromiseEmptyStateProps) {
  const isOpenTab = activeTab === "open";

  return (
    <div className="ora-empty">
      <div className="ora-empty-mark" aria-hidden="true">
        <BrandMark variant="brand" width={34} height={34} />
      </div>

      <h3 className="ora-empty-title">
        {isOpenTab
          ? "No open promises"
          : activeTab === "done"
            ? "No completed promises"
            : "No cancelled promises"}
      </h3>
      <p className="ora-empty-copy">
        {isOpenTab
          ? "Capture a commitment in plain text, add one directly, or import from conversations."
          : activeTab === "done"
            ? "Promises marked done remain recorded here cleanly."
            : "Cancelled promises remain recorded here for reference."}
      </p>

      {isOpenTab ? (
        <div className="ora-empty-actions">
          <button
            type="button"
            className="ora-btn ora-btn-primary"
            onClick={onQuickCapture}
          >
            <IconBolt size={13} />
            <span>Quick Capture</span>
          </button>
          <button
            type="button"
            className="ora-btn ora-btn-secondary"
            onClick={onAddPromise}
          >
            <IconPlus size={13} />
            <span>Add Promise</span>
          </button>
        </div>
      ) : null}
    </div>
  );
}
