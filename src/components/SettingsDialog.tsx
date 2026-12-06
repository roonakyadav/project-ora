import { useEffect, useRef } from "react";
import type {
  AppMeta,
  NotificationCapabilityStatus,
  PhaseCapability,
  ShortcutStatus,
  StorageStatus,
} from "../types/ora";
import { presentShortcutStatus } from "../utils/shortcutStatus";
import type { ThemePreference } from "../utils/theme";
import { BrandMark } from "./BrandMark";
import {
  IconClose,
  IconImport,
  IconMonitor,
  IconMoon,
  IconSun,
  IconSync,
} from "./Icons";

interface SettingsDialogProps {
  open: boolean;
  vaultReady: boolean;
  appMeta: AppMeta | null;
  storageStatus: StorageStatus | null;
  shortcutStatus: ShortcutStatus | null;
  notificationStatus: NotificationCapabilityStatus | null;
  themePreference: ThemePreference;
  systemTheme: "light" | "dark";
  retryingUnlock?: boolean;
  retryingShortcut?: boolean;
  configuringShortcut?: boolean;
  shortcutActionError?: string | null;
  onChangeTheme: (next: ThemePreference) => void;
  onOpenImport: () => void;
  onOpenSync: () => void;
  onClose: () => void;
  onRetryUnlock: () => void;
  onRetryShortcut: () => void;
  onConfigureShortcut: () => void;
}

export function SettingsDialog({
  open,
  vaultReady,
  appMeta,
  storageStatus,
  shortcutStatus,
  notificationStatus,
  themePreference,
  systemTheme,
  retryingUnlock = false,
  retryingShortcut = false,
  configuringShortcut = false,
  shortcutActionError = null,
  onChangeTheme,
  onOpenImport,
  onOpenSync,
  onClose,
  onRetryUnlock,
  onRetryShortcut,
  onConfigureShortcut,
}: SettingsDialogProps) {
  const dialogRef = useRef<HTMLDialogElement>(null);

  useEffect(() => {
    const dialog = dialogRef.current;
    if (!dialog) return;

    if (open && !dialog.open) {
      dialog.showModal();
    } else if (!open && dialog.open) {
      dialog.close();
    }
  }, [open]);

  const storageCap: PhaseCapability = storageStatus
    ? storageStatus.ready && storageStatus.encrypted
      ? {
          id: "storage",
          label: "Encrypted SQLCipher + OS keyring",
          detail: `SQLCipher ${storageStatus.cipherVersion ?? "active"} (${
            storageStatus.journalMode?.toUpperCase() ?? "WAL"
          }) · ${storageStatus.keyringBackend} · ${storageStatus.dbFilename}`,
          status: "active",
        }
      : {
          id: "storage",
          label: "Encrypted SQLCipher + OS keyring",
          detail:
            storageStatus.errorMessage ??
            "Encrypted vault locked or unavailable.",
          status: "error",
          badgeText: "Locked",
        }
    : {
        id: "storage",
        label: "Encrypted SQLCipher + OS keyring",
        detail: "Verifying OS credential store and SQLCipher encryption…",
        status: "planned",
        badgeText: "Checking",
      };

  const shortcutPres = presentShortcutStatus(shortcutStatus);
  const shortcutCap: PhaseCapability = {
    id: "global-shortcut",
    label: "System-wide Quick Capture shortcut",
    detail: shortcutPres.detail,
    status: shortcutPres.capabilityStatus,
    badgeText: shortcutPres.badgeText,
  };

  const notificationCap: PhaseCapability = notificationStatus
    ? notificationStatus.available && notificationStatus.actionsSupported
      ? {
          id: "reminders",
          label: "Native reminders & notifications",
          detail: notificationStatus.message,
          status: "active",
        }
      : {
          id: "reminders",
          label: "Native reminders & notifications",
          detail: notificationStatus.message,
          status: "error",
          badgeText: notificationStatus.available ? "No Actions" : "Unavailable",
        }
    : {
        id: "reminders",
        label: "Native reminders & notifications",
        detail: "Probing OS notification daemon capabilities…",
        status: "planned",
        badgeText: "Checking",
      };

  const capabilities: PhaseCapability[] = [
    {
      id: "tray",
      label: "Tray & lazy WebView lifecycle",
      detail: "WebView created on open, destroyed on dismiss.",
      status: "active",
    },
    storageCap,
    shortcutCap,
    {
      id: "capture",
      label: "Offline extraction & imports",
      detail: "WhatsApp .txt, .eml folders, English & Hinglish dates.",
      status: "active",
    },
    notificationCap,
    {
      id: "sync",
      label: "Encrypted LAN sync & conflicts",
      detail: "Noise XXpsk3/IK pairing, Ed25519 logs, causal review.",
      status: "active",
    },
  ];

  return (
    <dialog
      ref={dialogRef}
      className="ora-dialog"
      aria-labelledby="settings-dialog-title"
      onClose={() => {
        if (dialogRef.current) dialogRef.current.returnValue = "";
        onClose();
      }}
    >
      <div className="ora-dialog-surface">
        <div className="ora-dialog-header">
          <div className="ora-dialog-brand">
            <BrandMark variant="framed" width={24} height={24} />
            <div>
              <h1 id="settings-dialog-title" className="ora-dialog-title">
                Settings &amp; Status
              </h1>
              <p className="ora-dialog-subtitle">
                {appMeta
                  ? `${appMeta.name} v${appMeta.version} · ${appMeta.platform}`
                  : "Ora Tray"}
              </p>
            </div>
          </div>
          <button
            type="button"
            className="ora-icon-btn"
            aria-label="Close Settings"
            title="Close (Esc)"
            onClick={onClose}
            autoFocus
          >
            <IconClose size={14} />
          </button>
        </div>

        <div className="ora-dialog-section">
          <span className="ora-dialog-label">Appearance</span>
          <div className="ora-theme-row">
            <span className="ora-theme-note">
              {themePreference === "system"
                ? `System (${systemTheme === "dark" ? "Dark" : "Light"})`
                : themePreference === "dark"
                  ? "Pinned Dark"
                  : "Pinned Light"}
            </span>
            <div
              className="ora-segmented"
              role="group"
              aria-label="Color appearance"
            >
              <button
                type="button"
                aria-pressed={themePreference === "system"}
                className={`ora-segmented-btn${
                  themePreference === "system" ? " is-active" : ""
                }`}
                onClick={() => onChangeTheme("system")}
              >
                <IconMonitor size={12} />
                <span>System</span>
              </button>
              <button
                type="button"
                aria-pressed={themePreference === "light"}
                className={`ora-segmented-btn${
                  themePreference === "light" ? " is-active" : ""
                }`}
                onClick={() => onChangeTheme("light")}
              >
                <IconSun size={12} />
                <span>Light</span>
              </button>
              <button
                type="button"
                aria-pressed={themePreference === "dark"}
                className={`ora-segmented-btn${
                  themePreference === "dark" ? " is-active" : ""
                }`}
                onClick={() => onChangeTheme("dark")}
              >
                <IconMoon size={12} />
                <span>Dark</span>
              </button>
            </div>
          </div>
        </div>

        <div className="ora-dialog-section">
          <span className="ora-dialog-label">Tools &amp; Devices</span>
          <div className="ora-dialog-actions">
            <button
              type="button"
              className="ora-btn ora-btn-secondary ora-btn-sm"
              disabled={!vaultReady}
              onClick={onOpenSync}
            >
              <IconSync size={13} />
              <span>Device Sync &amp; Pairing</span>
            </button>
            <button
              type="button"
              className="ora-btn ora-btn-secondary ora-btn-sm"
              disabled={!vaultReady}
              onClick={onOpenImport}
            >
              <IconImport size={13} />
              <span>Import Conversations</span>
            </button>
          </div>
        </div>

        <div className="ora-dialog-section">
          <span className="ora-dialog-label">System Diagnostics</span>
          <ul className="ora-diag-list">
            {capabilities.map((item) => (
              <li key={item.id} className="ora-diag-item">
                <div className="ora-diag-top">
                  <span className="ora-diag-name">{item.label}</span>
                  <span
                    className={`ora-badge ${
                      item.status === "active"
                        ? "ora-badge-ok"
                        : item.status === "error"
                          ? "ora-badge-warn"
                          : "ora-badge-neutral"
                    }`}
                  >
                    {item.badgeText ??
                      (item.status === "active"
                        ? "Active"
                        : item.status === "error"
                          ? "Attention"
                          : "Checking")}
                  </span>
                </div>
                <p className="ora-diag-detail">{item.detail}</p>
              </li>
            ))}
          </ul>
        </div>

        {shortcutActionError ? (
          <div className="ora-inline-error" role="alert" aria-live="polite">
            <span>{shortcutActionError}</span>
          </div>
        ) : null}

        {(storageStatus && !storageStatus.ready) ||
        shortcutStatus?.canRetry ||
        shortcutStatus?.canConfigureInPortal ? (
          <div className="ora-dialog-actions">
            {storageStatus && !storageStatus.ready ? (
              <button
                type="button"
                className="ora-btn ora-btn-primary ora-btn-sm"
                disabled={retryingUnlock}
                onClick={onRetryUnlock}
              >
                {retryingUnlock ? "Unlocking…" : "Retry Keyring Unlock"}
              </button>
            ) : null}

            {shortcutStatus?.canRetry ? (
              <button
                type="button"
                className="ora-btn ora-btn-secondary ora-btn-sm"
                disabled={retryingShortcut}
                onClick={onRetryShortcut}
              >
                {retryingShortcut ? "Registering…" : "Retry Global Shortcut"}
              </button>
            ) : null}

            {shortcutStatus?.canConfigureInPortal ? (
              <button
                type="button"
                className="ora-btn ora-btn-secondary ora-btn-sm"
                disabled={configuringShortcut}
                onClick={onConfigureShortcut}
              >
                {configuringShortcut ? "Opening…" : "Configure in Compositor"}
              </button>
            ) : null}
          </div>
        ) : null}

        <div className="ora-dialog-meta">
          <span>App ID</span>
          <code>{appMeta?.identifier ?? "ai.projectora.oratray"}</code>
        </div>
      </div>
    </dialog>
  );
}
