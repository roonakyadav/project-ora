import { useCallback, useEffect, useMemo, useState } from "react";
import {
  cancelPromise,
  completePromise,
  configureShortcutInPortal,
  deletePromise,
  getAppMeta,
  getNotificationStatus,
  getShortcutStatus,
  getStorageStatus,
  getSyncStatus,
  hidePanel,
  listPromises,
  retryShortcutRegistration,
  retryStorageUnlock,
  takePanelIntent,
} from "../api/desktop";
import { AddPromiseSheet } from "../components/AddPromiseSheet";
import { ConflictReviewSheet } from "../components/ConflictReviewSheet";
import { HeaderBar } from "../components/HeaderBar";
import {
  IconAlert,
  IconBolt,
  IconConflict,
  IconImport,
  IconPlus,
  IconSync,
} from "../components/Icons";
import { ImportReviewSheet } from "../components/ImportReviewSheet";
import { PromiseEmptyState } from "../components/PromiseEmptyState";
import { PromiseList } from "../components/PromiseList";
import { QuickCaptureSheet } from "../components/QuickCaptureSheet";
import { SettingsDialog } from "../components/SettingsDialog";
import { SyncSheet } from "../components/SyncSheet";
import { useTrayEvents } from "../hooks/useTrayEvents";
import type {
  AppMeta,
  NotificationCapabilityStatus,
  PanelMode,
  PromiseItem,
  PromiseStatus,
  ShortcutStatus,
  StorageStatus,
  SyncStatusSnapshot,
} from "../types/ora";
import { presentShortcutStatus } from "../utils/shortcutStatus";
import { useThemePreference } from "../utils/theme";

function getGreetingContext(now: Date): { greeting: string; dateLabel: string } {
  const hour = now.getHours();
  const greeting =
    hour < 12 ? "Good morning" : hour < 17 ? "Good afternoon" : "Good evening";
  const dateLabel = new Intl.DateTimeFormat(undefined, {
    weekday: "short",
    month: "short",
    day: "numeric",
  }).format(now);
  return { greeting, dateLabel };
}

export function TrayPanelPage() {
  const [mode, setMode] = useState<PanelMode>("home");
  const [editingPromise, setEditingPromise] = useState<PromiseItem | null>(null);
  const [activeTab, setActiveTab] = useState<PromiseStatus>("open");
  const [settingsOpen, setSettingsOpen] = useState(false);
  const [appMeta, setAppMeta] = useState<AppMeta | null>(null);
  const [storageStatus, setStorageStatus] = useState<StorageStatus | null>(null);
  const [shortcutStatus, setShortcutStatus] = useState<ShortcutStatus | null>(null);
  const [notificationStatus, setNotificationStatus] =
    useState<NotificationCapabilityStatus | null>(null);
  const [syncStatus, setSyncStatus] = useState<SyncStatusSnapshot | null>(null);
  const [promises, setPromises] = useState<PromiseItem[]>([]);
  const [loading, setLoading] = useState(true);
  const [busyId, setBusyId] = useState<string | null>(null);
  const [actionError, setActionError] = useState<string | null>(null);
  const [retryingUnlock, setRetryingUnlock] = useState(false);
  const [retryingShortcut, setRetryingShortcut] = useState(false);
  const [configuringShortcut, setConfiguringShortcut] = useState(false);
  const [shortcutActionError, setShortcutActionError] = useState<string | null>(null);
  const [quickCaptureFocusNonce, setQuickCaptureFocusNonce] = useState(0);
  const [clockTick, setClockTick] = useState(() => new Date());

  const { preference, systemScheme, setPreference } = useThemePreference();

  const refreshPromises = useCallback(async () => {
    const items = await listPromises();
    setPromises(items);
  }, []);

  const refreshSyncStatus = useCallback(async () => {
    try {
      const snap = await getSyncStatus();
      setSyncStatus(snap);
    } catch {
      /* Non-blocking sync status refresh */
    }
  }, []);

  const loadVaultState = useCallback(async () => {
    setLoading(true);
    setActionError(null);
    try {
      const status = await getStorageStatus();
      setStorageStatus(status);
      if (status.ready && status.encrypted) {
        const items = await listPromises();
        setPromises(items);
      } else {
        setPromises([]);
        setEditingPromise(null);
        setMode("home");
      }
      await refreshSyncStatus();
      return status;
    } catch (err) {
      const message = err instanceof Error ? err.message : String(err);
      setActionError(message);
      setEditingPromise(null);
      setMode("home");
      return null;
    } finally {
      setLoading(false);
    }
  }, [refreshSyncStatus]);

  useEffect(() => {
    void getAppMeta()
      .then(setAppMeta)
      .catch(() => {
        /* Non-blocking metadata fallback */
      });

    void getShortcutStatus()
      .then(setShortcutStatus)
      .catch(() => {
        /* Non-blocking shortcut status fallback */
      });

    void getNotificationStatus()
      .then(setNotificationStatus)
      .catch(() => {
        /* Non-blocking notification status fallback */
      });

    void refreshSyncStatus();

    void Promise.all([
      loadVaultState(),
      takePanelIntent().catch(() => "home" as const),
    ]).then(([status, intent]) => {
      if (intent === "quick-capture" && status?.ready && status.encrypted) {
        setSettingsOpen(false);
        setEditingPromise(null);
        setMode("quick-capture");
        setQuickCaptureFocusNonce((n) => n + 1);
        setClockTick(new Date());
      } else if (intent === "quick-capture") {
        setEditingPromise(null);
        setMode("home");
      }
    });
  }, [loadVaultState, refreshSyncStatus]);

  const handleOpenQuickCapture = useCallback(() => {
    setSettingsOpen(false);
    setEditingPromise(null);
    setClockTick(new Date());
    if (!storageStatus?.ready || !storageStatus.encrypted) {
      setMode("home");
      return;
    }
    setMode("quick-capture");
    setQuickCaptureFocusNonce((n) => n + 1);
  }, [storageStatus]);

  useEffect(() => {
    if (
      storageStatus &&
      (!storageStatus.ready || !storageStatus.encrypted) &&
      mode !== "home"
    ) {
      setEditingPromise(null);
      setMode("home");
    }
  }, [mode, storageStatus]);

  const handlePanelShown = useCallback(() => {
    setClockTick(new Date());
    void getShortcutStatus()
      .then(setShortcutStatus)
      .catch(() => {
        /* Keep latest known status if transient IPC error */
      });
    void getNotificationStatus()
      .then(setNotificationStatus)
      .catch(() => {
        /* Keep latest known notification status */
      });
    void refreshSyncStatus();
    if (!storageStatus?.ready || !storageStatus.encrypted) {
      void loadVaultState();
      return;
    }
    void refreshPromises().catch(() => {
      /* Vault status already reflects locked state if unavailable */
    });
  }, [loadVaultState, refreshPromises, refreshSyncStatus, storageStatus]);

  const handleBackgroundPromisesUpdated = useCallback(() => {
    setClockTick(new Date());
    if (storageStatus?.ready && storageStatus.encrypted) {
      void refreshPromises().catch(() => {
        /* Safe non-blocking refresh if panel is open */
      });
    }
  }, [refreshPromises, storageStatus]);

  useTrayEvents({
    onOpenQuickCapture: handleOpenQuickCapture,
    onPanelShown: handlePanelShown,
    onShortcutStatusChanged: setShortcutStatus,
    onPromisesUpdated: handleBackgroundPromisesUpdated,
    onSyncUpdated: refreshSyncStatus,
  });

  useEffect(() => {
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key !== "Escape") return;
      if (settingsOpen) {
        return;
      }
      if (mode !== "home") {
        event.preventDefault();
        setEditingPromise(null);
        setMode("home");
        return;
      }
      event.preventDefault();
      void hidePanel();
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [mode, settingsOpen]);

  const handleSavedPromise = useCallback(async () => {
    setEditingPromise(null);
    setActiveTab("open");
    setMode("home");
    setClockTick(new Date());
    try {
      await refreshPromises();
    } catch (err) {
      setActionError(err instanceof Error ? err.message : String(err));
    }
  }, [refreshPromises]);

  const handleComplete = useCallback(
    async (id: string) => {
      setBusyId(id);
      setActionError(null);
      try {
        await completePromise(id);
        setClockTick(new Date());
        await refreshPromises();
      } catch (err) {
        setActionError(err instanceof Error ? err.message : String(err));
      } finally {
        setBusyId(null);
      }
    },
    [refreshPromises]
  );

  const handleCancel = useCallback(
    async (id: string) => {
      setBusyId(id);
      setActionError(null);
      try {
        await cancelPromise(id);
        setClockTick(new Date());
        await refreshPromises();
      } catch (err) {
        setActionError(err instanceof Error ? err.message : String(err));
      } finally {
        setBusyId(null);
      }
    },
    [refreshPromises]
  );

  const handleDelete = useCallback(
    async (id: string) => {
      setBusyId(id);
      setActionError(null);
      try {
        await deletePromise(id);
        setClockTick(new Date());
        await refreshPromises();
      } catch (err) {
        setActionError(err instanceof Error ? err.message : String(err));
      } finally {
        setBusyId(null);
      }
    },
    [refreshPromises]
  );

  const handleEdit = useCallback((item: PromiseItem) => {
    setEditingPromise(item);
    setMode("add-promise");
  }, []);

  const handleRetryUnlock = useCallback(async () => {
    setRetryingUnlock(true);
    setActionError(null);
    try {
      const next = await retryStorageUnlock();
      setStorageStatus(next);
      if (next.ready) {
        await refreshPromises();
      }
    } catch (err) {
      setActionError(err instanceof Error ? err.message : String(err));
    } finally {
      setRetryingUnlock(false);
    }
  }, [refreshPromises]);

  const handleRetryShortcut = useCallback(async () => {
    setRetryingShortcut(true);
    setShortcutActionError(null);
    try {
      const next = await retryShortcutRegistration();
      setShortcutStatus(next);
    } catch (err) {
      setShortcutActionError(err instanceof Error ? err.message : String(err));
    } finally {
      setRetryingShortcut(false);
    }
  }, []);

  const handleConfigureShortcut = useCallback(async () => {
    setConfiguringShortcut(true);
    setShortcutActionError(null);
    try {
      await configureShortcutInPortal();
    } catch (err) {
      setShortcutActionError(err instanceof Error ? err.message : String(err));
    } finally {
      setConfiguringShortcut(false);
    }
  }, []);

  const openPromises = useMemo(
    () => promises.filter((p) => p.status === "open"),
    [promises]
  );
  const donePromises = useMemo(
    () => promises.filter((p) => p.status === "done"),
    [promises]
  );
  const cancelledPromises = useMemo(
    () => promises.filter((p) => p.status === "cancelled"),
    [promises]
  );

  const visiblePromises =
    activeTab === "open"
      ? openPromises
      : activeTab === "done"
        ? donePromises
        : cancelledPromises;

  const { greeting, dateLabel } = getGreetingContext(clockTick);
  const vaultReady = Boolean(storageStatus?.ready && storageStatus?.encrypted);
  const shortcutPres = presentShortcutStatus(shortcutStatus);
  const activeShortcutLabel =
    shortcutStatus?.registered && shortcutStatus.activeTrigger
      ? shortcutStatus.activeTrigger
      : null;
  const conflictCount = syncStatus?.unresolvedConflictCount ?? 0;

  return (
    <div className="ora-shell">
      <HeaderBar
        greeting={greeting}
        dateLabel={dateLabel}
        storageStatus={storageStatus}
        quickCaptureDisabled={!vaultReady}
        onOpenQuickCapture={handleOpenQuickCapture}
        onOpenSettings={() => setSettingsOpen(true)}
        onHidePanel={() => void hidePanel()}
      />

      <main className="ora-main" id="main-content">
        {mode === "home" ? (
          <>
            <section
              className="ora-capture-launcher"
              aria-label="Quick capture entry point"
            >
              <button
                type="button"
                className="ora-capture-trigger"
                disabled={!vaultReady}
                onClick={handleOpenQuickCapture}
              >
                <span className="ora-capture-trigger-left">
                  <span className="ora-capture-icon">
                    <IconBolt size={14} />
                  </span>
                  <span>Capture a promise&hellip;</span>
                </span>
                <kbd className="ora-kbd-cap">
                  {activeShortcutLabel ?? "Quick"}
                </kbd>
              </button>
            </section>

            {shortcutStatus && shortcutPres.needsAttention ? (
              <div
                className="ora-shortcut-notice"
                role="status"
                aria-live="polite"
              >
                <span className="ora-shortcut-notice-copy">
                  <IconAlert size={13} />
                  <span>
                    Shortcut: <strong>{shortcutPres.badgeText}</strong>
                  </span>
                </span>
                <span className="ora-shortcut-notice-actions">
                  {shortcutStatus.canRetry &&
                  shortcutStatus.kind !== "registered-unbound" ? (
                    <button
                      type="button"
                      className="ora-link-btn"
                      disabled={retryingShortcut}
                      onClick={() => void handleRetryShortcut()}
                    >
                      {retryingShortcut ? "Retrying…" : "Retry"}
                    </button>
                  ) : null}
                  <button
                    type="button"
                    className="ora-link-btn"
                    onClick={() => setSettingsOpen(true)}
                  >
                    Details
                  </button>
                </span>
              </div>
            ) : null}

            {actionError ? (
              <div className="ora-inline-error" role="alert" aria-live="polite">
                <span>{actionError}</span>
                <button
                  type="button"
                  className="ora-link-btn"
                  onClick={() => setActionError(null)}
                >
                  Dismiss
                </button>
              </div>
            ) : null}

            {storageStatus && !vaultReady ? (
              <section
                className="ora-recovery"
                aria-labelledby="storage-recovery-heading"
                role="alert"
              >
                <div className="ora-empty-mark" aria-hidden="true">
                  <IconAlert size={26} />
                </div>
                <h2 id="storage-recovery-heading" className="ora-empty-title">
                  Encrypted storage unavailable
                </h2>
                <p className="ora-empty-copy">
                  {storageStatus.errorMessage ??
                    "Unable to unlock your encrypted local database."}
                </p>
                <p className="ora-recovery-meta">
                  {storageStatus.keyringBackend} &middot;{" "}
                  <code>{storageStatus.dbFilename}</code>
                </p>
                <div className="ora-empty-actions">
                  <button
                    type="button"
                    className="ora-btn ora-btn-primary"
                    disabled={retryingUnlock}
                    onClick={() => void handleRetryUnlock()}
                  >
                    {retryingUnlock ? "Unlocking…" : "Retry Unlock"}
                  </button>
                </div>
              </section>
            ) : (
              <section
                className="ora-promises-section"
                aria-labelledby="open-promises-heading"
              >
                <div className="ora-toolbar">
                  <div className="ora-toolbar-left">
                    <h2 id="open-promises-heading" className="ora-section-title">
                      Promises
                    </h2>
                    <span
                      className="ora-count-pill"
                      aria-label={`${openPromises.length} open promises`}
                    >
                      {openPromises.length}
                    </span>

                    <div
                      className="ora-segmented"
                      role="tablist"
                      aria-label="Filter promises"
                    >
                      <button
                        type="button"
                        role="tab"
                        aria-selected={activeTab === "open"}
                        className="ora-segmented-btn"
                        onClick={() => setActiveTab("open")}
                      >
                        Open
                      </button>
                      <button
                        type="button"
                        role="tab"
                        aria-selected={activeTab === "done"}
                        className="ora-segmented-btn"
                        onClick={() => setActiveTab("done")}
                      >
                        Done
                        {donePromises.length > 0
                          ? ` (${donePromises.length})`
                          : ""}
                      </button>
                    </div>
                  </div>

                  <div className="ora-toolbar-actions">
                    <button
                      type="button"
                      className="ora-btn ora-btn-ghost ora-btn-sm"
                      disabled={!vaultReady}
                      onClick={() => {
                        setEditingPromise(null);
                        setMode("sync");
                      }}
                    >
                      <IconSync size={13} />
                      <span>Sync</span>
                    </button>
                    <button
                      type="button"
                      className="ora-btn ora-btn-ghost ora-btn-sm"
                      disabled={!vaultReady}
                      onClick={() => {
                        setEditingPromise(null);
                        setMode("import");
                      }}
                    >
                      <IconImport size={13} />
                      <span>Import</span>
                    </button>
                    <button
                      type="button"
                      className="ora-btn ora-btn-secondary ora-btn-sm"
                      disabled={!vaultReady}
                      aria-label="Add Promise"
                      onClick={() => {
                        setEditingPromise(null);
                        setMode("add-promise");
                      }}
                    >
                      <IconPlus size={12} />
                      <span>Add</span>
                    </button>
                  </div>
                </div>

                {conflictCount > 0 ? (
                  <button
                    type="button"
                    className="ora-conflict-banner"
                    disabled={!vaultReady}
                    onClick={() => {
                      setEditingPromise(null);
                      setMode("conflicts");
                    }}
                  >
                    <span className="ora-conflict-banner-left">
                      <IconConflict size={14} />
                      <span>
                        {conflictCount} sync{" "}
                        {conflictCount === 1 ? "conflict needs" : "conflicts need"}{" "}
                        review
                      </span>
                    </span>
                    <span>Review</span>
                  </button>
                ) : null}

                {loading ? (
                  <div
                    className="ora-loading-card"
                    role="status"
                    aria-live="polite"
                  >
                    Unlocking encrypted vault&hellip;
                  </div>
                ) : visiblePromises.length > 0 ? (
                  <PromiseList
                    items={visiblePromises}
                    activeTab={activeTab}
                    busyId={busyId}
                    nowMs={clockTick.getTime()}
                    onComplete={(id) => void handleComplete(id)}
                    onEdit={handleEdit}
                    onCancel={(id) => void handleCancel(id)}
                    onDelete={(id) => void handleDelete(id)}
                  />
                ) : (
                  <PromiseEmptyState
                    activeTab={activeTab}
                    onQuickCapture={handleOpenQuickCapture}
                    onAddPromise={() => {
                      if (!vaultReady) return;
                      setEditingPromise(null);
                      setMode("add-promise");
                    }}
                  />
                )}
              </section>
            )}
          </>
        ) : null}

        {mode === "quick-capture" ? (
          <QuickCaptureSheet
            vaultReady={vaultReady}
            focusSignal={quickCaptureFocusNonce}
            shortcutLabel={activeShortcutLabel}
            onBack={() => setMode("home")}
            onSaved={() => void handleSavedPromise()}
          />
        ) : null}

        {mode === "add-promise" ? (
          <AddPromiseSheet
            vaultReady={vaultReady}
            editingPromise={editingPromise}
            onBack={() => {
              setEditingPromise(null);
              setMode("home");
            }}
            onSaved={() => void handleSavedPromise()}
          />
        ) : null}

        {mode === "import" ? (
          <ImportReviewSheet
            vaultReady={vaultReady}
            onBack={() => setMode("home")}
            onCommitted={() => void handleSavedPromise()}
          />
        ) : null}

        {mode === "sync" ? (
          <SyncSheet
            syncStatus={syncStatus}
            onRefreshSync={refreshSyncStatus}
            onOpenConflicts={() => setMode("conflicts")}
            onBack={() => setMode("home")}
          />
        ) : null}

        {mode === "conflicts" ? (
          <ConflictReviewSheet
            onResolved={async () => {
              await Promise.all([refreshPromises(), refreshSyncStatus()]);
            }}
            onBack={() => setMode("home")}
          />
        ) : null}
      </main>

      <footer className="ora-footer">
        <span className="ora-footer-note">
          {vaultReady
            ? "Local SQLCipher vault · No cloud"
            : "Offline-first · No cloud backend"}
        </span>
        <button
          type="button"
          className="ora-link-btn"
          onClick={() => setSettingsOpen(true)}
        >
          Settings
        </button>
      </footer>

      <SettingsDialog
        open={settingsOpen}
        vaultReady={vaultReady}
        appMeta={appMeta}
        storageStatus={storageStatus}
        shortcutStatus={shortcutStatus}
        notificationStatus={notificationStatus}
        themePreference={preference}
        systemTheme={systemScheme}
        retryingUnlock={retryingUnlock}
        retryingShortcut={retryingShortcut}
        configuringShortcut={configuringShortcut}
        shortcutActionError={shortcutActionError}
        onChangeTheme={setPreference}
        onOpenImport={() => {
          setSettingsOpen(false);
          setEditingPromise(null);
          setMode("import");
        }}
        onOpenSync={() => {
          setSettingsOpen(false);
          setEditingPromise(null);
          setMode("sync");
        }}
        onClose={() => setSettingsOpen(false)}
        onRetryUnlock={() => void handleRetryUnlock()}
        onRetryShortcut={() => void handleRetryShortcut()}
        onConfigureShortcut={() => void handleConfigureShortcut()}
      />
    </div>
  );
}
