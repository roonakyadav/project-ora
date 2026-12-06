import { invoke } from "@tauri-apps/api/core";
import type {
  AppMeta,
  CommitImportRequest,
  CommitImportResult,
  CreatePromisePayload,
  ImportPreviewResult,
  NotificationCapabilityStatus,
  PanelMode,
  PromiseItem,
  PromiseStatus,
  ShortcutStatus,
  StorageStatus,
  UpdatePromisePayload,
} from "../types/ora";

const isTauriRuntime = (): boolean =>
  typeof window !== "undefined" && "__TAURI_INTERNALS__" in window;

export async function getAppMeta(): Promise<AppMeta> {
  if (!isTauriRuntime()) {
    return {
      name: "Ora",
      version: "0.1.0",
      identifier: "ai.projectora.oratray",
      platform: "web-preview",
    };
  }
  return invoke<AppMeta>("get_app_meta");
}

export async function takePanelIntent(): Promise<Extract<PanelMode, "home" | "quick-capture">> {
  if (!isTauriRuntime()) return "home";
  const intent = await invoke<string>("take_panel_intent");
  return intent === "quick-capture" ? "quick-capture" : "home";
}

export async function hidePanel(): Promise<void> {
  if (!isTauriRuntime()) return;
  await invoke("hide_panel");
}

const PREVIEW_SHORTCUT_STATUS: ShortcutStatus = {
  kind: "unsupported-platform",
  registered: false,
  listenerActive: false,
  canConfigureInPortal: false,
  canRetry: false,
  platform: "web-preview",
  backend: "Browser Preview (unavailable)",
  preferredShortcut: "Ctrl+Shift+Space",
  activeTrigger: null,
  portalActionId: null,
  userMessage: "System-wide global shortcuts require the native desktop Tauri runtime.",
};

export async function getShortcutStatus(): Promise<ShortcutStatus> {
  if (!isTauriRuntime()) {
    return PREVIEW_SHORTCUT_STATUS;
  }
  return invoke<ShortcutStatus>("get_shortcut_status");
}

export async function retryShortcutRegistration(): Promise<ShortcutStatus> {
  if (!isTauriRuntime()) {
    return PREVIEW_SHORTCUT_STATUS;
  }
  return invoke<ShortcutStatus>("retry_shortcut_registration");
}

export async function configureShortcutInPortal(): Promise<void> {
  if (!isTauriRuntime()) {
    throw new Error("Portal configuration requires the native desktop Tauri runtime.");
  }
  await invoke("configure_shortcut_in_portal");
}

export async function getStorageStatus(): Promise<StorageStatus> {
  if (!isTauriRuntime()) {
    return {
      ready: false,
      encrypted: false,
      cipherVersion: null,
      journalMode: null,
      keyringBackend: "Browser Preview (unavailable)",
      dbFilename: "ora.db",
      errorCode: "browser_preview",
      errorMessage: "Encrypted SQLCipher storage requires the native desktop Tauri runtime.",
    };
  }
  return invoke<StorageStatus>("get_storage_status");
}

export async function retryStorageUnlock(): Promise<StorageStatus> {
  if (!isTauriRuntime()) {
    return getStorageStatus();
  }
  return invoke<StorageStatus>("retry_storage_unlock");
}

export async function listPromises(status?: PromiseStatus): Promise<PromiseItem[]> {
  if (!isTauriRuntime()) {
    return [];
  }
  return invoke<PromiseItem[]>("list_promises", {
    query: status ? { status } : null,
  });
}

export async function createPromise(
  input: CreatePromisePayload,
  dueHasTime?: boolean | null
): Promise<PromiseItem> {
  if (!isTauriRuntime()) {
    throw new Error("Encrypted persistence requires the desktop Tauri runtime.");
  }
  return invoke<PromiseItem>("create_promise", {
    input,
    dueHasTime: dueHasTime ?? null,
  });
}

export async function captureQuickPromise(
  text: string,
  dueTimezone?: string | null
): Promise<PromiseItem> {
  if (!isTauriRuntime()) {
    throw new Error("Encrypted persistence requires the desktop Tauri runtime.");
  }
  return invoke<PromiseItem>("capture_quick_promise", {
    text,
    dueTimezone: dueTimezone ?? null,
  });
}

export async function getPromise(id: string): Promise<PromiseItem> {
  if (!isTauriRuntime()) {
    throw new Error("Encrypted persistence requires the desktop Tauri runtime.");
  }
  return invoke<PromiseItem>("get_promise", { id });
}

export async function updatePromise(
  input: UpdatePromisePayload,
  dueHasTime?: boolean | null
): Promise<PromiseItem> {
  if (!isTauriRuntime()) {
    throw new Error("Encrypted persistence requires the desktop Tauri runtime.");
  }
  return invoke<PromiseItem>("update_promise", {
    input,
    dueHasTime: dueHasTime ?? null,
  });
}

export async function completePromise(id: string): Promise<PromiseItem> {
  if (!isTauriRuntime()) {
    throw new Error("Encrypted persistence requires the desktop Tauri runtime.");
  }
  return invoke<PromiseItem>("complete_promise", { id });
}

export async function cancelPromise(id: string): Promise<PromiseItem> {
  if (!isTauriRuntime()) {
    throw new Error("Encrypted persistence requires the desktop Tauri runtime.");
  }
  return invoke<PromiseItem>("cancel_promise", { id });
}

export async function pickWhatsappFile(): Promise<string | null> {
  if (!isTauriRuntime()) {
    throw new Error("Native file selection requires the desktop Tauri runtime.");
  }
  return invoke<string | null>("pick_whatsapp_file");
}

export async function pickEmlFolder(): Promise<string | null> {
  if (!isTauriRuntime()) {
    throw new Error("Native folder selection requires the desktop Tauri runtime.");
  }
  return invoke<string | null>("pick_eml_folder");
}

export async function importWhatsappPreview(
  path: string,
  selfIdentifiers?: string[]
): Promise<ImportPreviewResult> {
  if (!isTauriRuntime()) {
    throw new Error("Conversation import requires the desktop Tauri runtime.");
  }
  return invoke<ImportPreviewResult>("import_whatsapp_preview", {
    path,
    selfIdentifiers: selfIdentifiers && selfIdentifiers.length > 0 ? selfIdentifiers : null,
  });
}

export async function importEmlFolderPreview(
  folderPath: string,
  selfIdentifiers?: string[]
): Promise<ImportPreviewResult> {
  if (!isTauriRuntime()) {
    throw new Error("Email import requires the desktop Tauri runtime.");
  }
  return invoke<ImportPreviewResult>("import_eml_folder_preview", {
    folderPath,
    selfIdentifiers: selfIdentifiers && selfIdentifiers.length > 0 ? selfIdentifiers : null,
  });
}

export async function commitImportReview(
  request: CommitImportRequest
): Promise<CommitImportResult> {
  if (!isTauriRuntime()) {
    throw new Error("Saving imported promises requires the desktop Tauri runtime.");
  }
  return invoke<CommitImportResult>("commit_import_review", { request });
}

export async function getNotificationStatus(): Promise<NotificationCapabilityStatus> {
  if (!isTauriRuntime()) {
    return {
      backend: "browser-preview",
      available: false,
      actionsSupported: false,
      message: "Native OS reminder notifications require the desktop Tauri runtime.",
      lastError: "browser_preview",
    };
  }
  return invoke<NotificationCapabilityStatus>("get_notification_status");
}

export async function deletePromise(id: string): Promise<void> {
  if (!isTauriRuntime()) {
    throw new Error("Encrypted persistence requires the desktop Tauri runtime.");
  }
  return invoke<void>("delete_promise", { id });
}

export async function getSyncStatus(): Promise<import("../types/ora").SyncStatusSnapshot> {
  if (!isTauriRuntime()) {
    return {
      identityReady: false,
      identityBackend: "browser-preview",
      identityErrorCode: "browser_preview",
      identityErrorMessage: "Device sync requires the desktop Tauri runtime.",
      localDeviceId: null,
      localDeviceName: null,
      localFingerprint: null,
      listenPort: null,
      lanEndpoints: [],
      mdnsActive: false,
      syncing: false,
      lastSyncAtMs: null,
      lastSyncMessage: null,
      devices: [],
      unresolvedConflictCount: 0,
      activePairing: null,
    };
  }
  return invoke("get_sync_status");
}

export async function renameLocalDevice(newName: string): Promise<string> {
  if (!isTauriRuntime()) {
    throw new Error("Device sync requires the desktop Tauri runtime.");
  }
  return invoke<string>("rename_local_device", { newName });
}

export async function renamePairedDevice(
  deviceId: string,
  newName: string
): Promise<import("../types/ora").SyncDeviceInfo> {
  if (!isTauriRuntime()) {
    throw new Error("Device sync requires the desktop Tauri runtime.");
  }
  return invoke("rename_paired_device", { deviceId, newName });
}

export async function revokePairedDevice(
  deviceId: string
): Promise<import("../types/ora").SyncDeviceInfo> {
  if (!isTauriRuntime()) {
    throw new Error("Device sync requires the desktop Tauri runtime.");
  }
  return invoke("revoke_paired_device", { deviceId });
}

export async function startPairing(): Promise<import("../types/ora").PairingSessionView> {
  if (!isTauriRuntime()) {
    throw new Error("Device pairing requires the desktop Tauri runtime.");
  }
  return invoke("start_pairing");
}

export async function joinPairing(
  invitation: string
): Promise<import("../types/ora").PairingSessionView> {
  if (!isTauriRuntime()) {
    throw new Error("Device pairing requires the desktop Tauri runtime.");
  }
  return invoke("join_pairing", { invitation });
}

export async function approvePairing(
  sessionId: string
): Promise<import("../types/ora").PairingSessionView> {
  if (!isTauriRuntime()) {
    throw new Error("Device pairing requires the desktop Tauri runtime.");
  }
  return invoke("approve_pairing", { sessionId });
}

export async function rejectPairing(
  sessionId: string
): Promise<import("../types/ora").PairingSessionView> {
  if (!isTauriRuntime()) {
    throw new Error("Device pairing requires the desktop Tauri runtime.");
  }
  return invoke("reject_pairing", { sessionId });
}

export async function cancelPairing(): Promise<void> {
  if (!isTauriRuntime()) {
    throw new Error("Device pairing requires the desktop Tauri runtime.");
  }
  return invoke("cancel_pairing");
}

export async function syncNow(
  deviceId?: string | null
): Promise<import("../types/ora").SyncRunSummary> {
  if (!isTauriRuntime()) {
    throw new Error("Device sync requires the desktop Tauri runtime.");
  }
  return invoke("sync_now", { deviceId: deviceId ?? null });
}

export async function listSyncConflicts(): Promise<
  import("../types/ora").SyncConflictRecord[]
> {
  if (!isTauriRuntime()) {
    return [];
  }
  return invoke("list_sync_conflicts");
}

export async function resolveSyncConflict(
  request: import("../types/ora").ResolveConflictRequest
): Promise<PromiseItem | null> {
  if (!isTauriRuntime()) {
    throw new Error("Conflict resolution requires the desktop Tauri runtime.");
  }
  return invoke("resolve_sync_conflict", { request });
}
