import type { StorageStatus } from "../types/ora";
import { BrandMark } from "./BrandMark";
import {
  IconAlert,
  IconBolt,
  IconLock,
  IconSliders,
  IconTrayDown,
} from "./Icons";

interface HeaderBarProps {
  greeting: string;
  dateLabel: string;
  storageStatus: StorageStatus | null;
  quickCaptureDisabled?: boolean;
  onOpenQuickCapture: () => void;
  onOpenSettings: () => void;
  onHidePanel: () => void;
}

export function HeaderBar({
  greeting,
  dateLabel,
  storageStatus,
  quickCaptureDisabled = false,
  onOpenQuickCapture,
  onOpenSettings,
  onHidePanel,
}: HeaderBarProps) {
  let pillText = "Checking";
  let pillAria = "Checking encrypted local storage status";
  let pillTone = "ora-status-pill";
  let isLocked = false;
  let isOk = false;

  if (storageStatus) {
    if (storageStatus.ready && storageStatus.encrypted) {
      pillText = "Encrypted";
      pillAria = `Encrypted local SQLCipher storage verified (${storageStatus.keyringBackend})`;
      pillTone = "ora-status-pill ora-status-pill-ok";
      isOk = true;
    } else {
      pillText = "Locked";
      pillAria = "Encrypted storage locked or unavailable";
      pillTone = "ora-status-pill ora-status-pill-error";
      isLocked = true;
    }
  }

  const quickCaptureTitle = quickCaptureDisabled
    ? "Quick Capture unavailable while encrypted vault is locked"
    : "Quick Capture";

  return (
    <header className="ora-header">
      <div className="ora-brand-group">
        <BrandMark variant="framed" className="ora-brand-mark" />
        <div className="ora-brand-copy">
          <div className="ora-title-row">
            <h1 className="ora-title">Ora</h1>
            <span
              className={pillTone}
              aria-label={pillAria}
              title={
                storageStatus?.ready && storageStatus.cipherVersion
                  ? `SQLCipher ${storageStatus.cipherVersion} · ${storageStatus.keyringBackend}`
                  : pillAria
              }
            >
              {isLocked ? (
                <IconAlert size={11} />
              ) : (
                <IconLock size={11} opacity={isOk ? 1 : 0.65} />
              )}
              <span>{pillText}</span>
            </span>
          </div>
          <p className="ora-date-context">
            {greeting} &middot; {dateLabel}
          </p>
        </div>
      </div>

      <div className="ora-header-actions">
        <button
          type="button"
          className="ora-icon-btn"
          disabled={quickCaptureDisabled}
          onClick={onOpenQuickCapture}
          aria-label={quickCaptureTitle}
          title={quickCaptureTitle}
        >
          <IconBolt size={15} />
        </button>

        <button
          type="button"
          className="ora-icon-btn"
          onClick={onOpenSettings}
          aria-label="Settings and status"
          title="Settings & Status"
        >
          <IconSliders size={15} />
        </button>

        <button
          type="button"
          className="ora-icon-btn"
          onClick={onHidePanel}
          aria-label="Hide panel to tray"
          title="Hide to tray (Esc)"
        >
          <IconTrayDown size={15} />
        </button>
      </div>
    </header>
  );
}
