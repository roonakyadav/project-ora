import { useEffect } from "react";
import { listen } from "@tauri-apps/api/event";
import type { ShortcutStatus } from "../types/ora";

interface TrayEventHandlers {
  onOpenQuickCapture: () => void;
  onPanelShown: () => void;
  onShortcutStatusChanged?: (status: ShortcutStatus) => void;
  onPromisesUpdated?: () => void;
  onSyncUpdated?: () => void;
}

export function useTrayEvents({
  onOpenQuickCapture,
  onPanelShown,
  onShortcutStatusChanged,
  onPromisesUpdated,
  onSyncUpdated,
}: TrayEventHandlers): void {
  useEffect(() => {
    if (typeof window === "undefined" || !("__TAURI_INTERNALS__" in window)) {
      return;
    }

    let disposed = false;
    const unlisteners: Array<() => void> = [];

    const subscribe = async () => {
      const unlistenCapture = await listen("ora://open-quick-capture", () => {
        if (!disposed) onOpenQuickCapture();
      });
      const unlistenShown = await listen("ora://panel-shown", () => {
        if (!disposed) onPanelShown();
      });
      const unlistenShortcut = await listen<ShortcutStatus>(
        "ora://shortcut-status-changed",
        (event) => {
          if (!disposed) onShortcutStatusChanged?.(event.payload);
        }
      );
      const unlistenUpdated = await listen("ora://promises-updated", () => {
        if (!disposed) onPromisesUpdated?.();
      });
      const unlistenSyncUpdated = await listen("ora://sync-updated", () => {
        if (!disposed) onSyncUpdated?.();
      });

      if (disposed) {
        unlistenCapture();
        unlistenShown();
        unlistenShortcut();
        unlistenUpdated();
        unlistenSyncUpdated();
      } else {
        unlisteners.push(
          unlistenCapture,
          unlistenShown,
          unlistenShortcut,
          unlistenUpdated,
          unlistenSyncUpdated
        );
      }
    };

    void subscribe();

    return () => {
      disposed = true;
      for (const unlisten of unlisteners) {
        unlisten();
      }
    };
  }, [
    onOpenQuickCapture,
    onPanelShown,
    onPromisesUpdated,
    onShortcutStatusChanged,
    onSyncUpdated,
  ]);
}
