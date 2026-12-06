use serde::Serialize;
use tauri::{AppHandle, Manager, Runtime, State};

use crate::AppState;
use crate::domain::import::{CommitImportRequest, CommitImportResult, ImportPreviewResult};
use crate::domain::sync::{
    PairingSessionView, ResolveConflictRequest, SyncConflictRecord, SyncDeviceInfo, SyncRunSummary,
    SyncStatusSnapshot,
};
use crate::domain::{
    CreatePromiseInput, ListPromisesQuery, NotificationCapabilityStatus, Promise,
    UpdatePromiseInput,
};
use crate::reminders::ReminderEngine;
use crate::services::PromiseService;
use crate::shortcuts::{ShortcutService, ShortcutStatus};
use crate::storage::StorageStatus;
use crate::sync::SyncEngine;
use crate::window_manager::MAIN_WINDOW_LABEL;

/// Basic non-sensitive metadata exposed to the Ora UI shell.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct AppMeta {
    pub name: String,
    pub version: String,
    pub identifier: String,
    pub platform: &'static str,
}

/// Builds application metadata from runtime config and compile-time target OS.
pub fn build_app_meta<R: Runtime>(app: &AppHandle<R>) -> AppMeta {
    let config = app.config();
    AppMeta {
        name: config
            .product_name
            .clone()
            .unwrap_or_else(|| "Ora".to_owned()),
        version: config
            .version
            .clone()
            .unwrap_or_else(|| env!("CARGO_PKG_VERSION").to_owned()),
        identifier: config.identifier.clone(),
        platform: std::env::consts::OS,
    }
}

/// Returns application identity and platform details to the frontend.
#[tauri::command]
pub fn get_app_meta(app: AppHandle) -> AppMeta {
    build_app_meta(&app)
}

/// Dismisses the main Ora panel by destroying its lazy WebView while keeping the tray alive.
#[tauri::command]
pub async fn hide_panel(app: AppHandle, state: State<'_, AppState>) -> Result<(), String> {
    state.window_manager().dismiss_panel(&app);
    Ok(())
}

/// Consumes any pending launch intent requested before the WebView finished mounting,
/// falling back to `"home"` (recovery screen) if encrypted storage is currently locked.
#[tauri::command]
pub async fn take_panel_intent(
    state: State<'_, AppState>,
    service: State<'_, PromiseService>,
) -> Result<String, String> {
    let intent = state.window_manager().take_pending_intent();
    if intent == crate::window_manager::PanelIntent::QuickCapture {
        let ready = if service.is_ready_cached() {
            true
        } else {
            service
                .get_storage_status()
                .await
                .map(|s| s.ready && s.encrypted)
                .unwrap_or(false)
        };
        if !ready {
            return Ok(crate::window_manager::PanelIntent::Home.as_str().to_owned());
        }
    }
    Ok(intent.as_str().to_owned())
}

/// Reports the current system-wide Quick Capture shortcut status without leaking raw OS paths.
#[tauri::command]
pub fn get_shortcut_status(service: State<'_, ShortcutService>) -> ShortcutStatus {
    service.status()
}

/// Retries global Quick Capture shortcut registration if previously denied, unavailable, or conflicted.
#[tauri::command]
pub fn retry_shortcut_registration(service: State<'_, ShortcutService>) -> ShortcutStatus {
    service.retry_registration()
}

/// Requests the desktop portal configuration UI when supported by the compositor (portal v2+).
#[tauri::command]
pub fn configure_shortcut_in_portal(service: State<'_, ShortcutService>) -> Result<(), String> {
    service.configure_in_portal()
}

/// Reports truthful encrypted-storage initialization status without exposing keys or paths.
#[tauri::command]
pub async fn get_storage_status(
    service: State<'_, PromiseService>,
) -> Result<StorageStatus, String> {
    service.get_storage_status().await
}

/// Retries OS keyring unlock + SQLCipher verification when recovering from locked storage state.
#[tauri::command]
pub async fn retry_storage_unlock(
    service: State<'_, PromiseService>,
) -> Result<StorageStatus, String> {
    service.retry_storage_unlock().await
}

/// Reports native notification backend capabilities and health without leaking sensitive data.
#[tauri::command]
pub async fn get_notification_status(
    engine: State<'_, ReminderEngine>,
) -> Result<NotificationCapabilityStatus, String> {
    let engine = engine.inner().clone();
    tauri::async_runtime::spawn_blocking(move || engine.notification_status())
        .await
        .map_err(|_| "Notification status probe failed cleanly.".to_owned())
}

/// Validates and persists a new promise into encrypted SQLCipher storage.
#[tauri::command]
pub async fn create_promise(
    input: CreatePromiseInput,
    due_has_time: Option<bool>,
    service: State<'_, PromiseService>,
) -> Result<Promise, String> {
    service
        .create_promise_with_due_flag(input, due_has_time)
        .await
}

/// Fetches persisted promises sorted by status/due date (undated grouped after dated).
#[tauri::command]
pub async fn list_promises(
    query: Option<ListPromisesQuery>,
    service: State<'_, PromiseService>,
) -> Result<Vec<Promise>, String> {
    service.list_promises(query.unwrap_or_default()).await
}

/// Fetches a single persisted promise by UUID.
#[tauri::command]
pub async fn get_promise(
    id: String,
    service: State<'_, PromiseService>,
) -> Result<Promise, String> {
    service.get_promise(id).await
}

/// Updates an existing promise in encrypted storage without conflating snooze with completion.
#[tauri::command]
pub async fn update_promise(
    input: UpdatePromiseInput,
    due_has_time: Option<bool>,
    service: State<'_, PromiseService>,
) -> Result<Promise, String> {
    service
        .update_promise_with_due_flag(input, due_has_time)
        .await
}

/// Parses and stores a Quick Capture commitment using system timezone relative to capture time.
#[tauri::command]
pub async fn capture_quick_promise(
    text: String,
    due_timezone: Option<String>,
    service: State<'_, PromiseService>,
) -> Result<Promise, String> {
    service.capture_quick_promise(text, due_timezone).await
}

/// Opens a native OS file picker for selecting a WhatsApp exported `.txt` conversation.
#[tauri::command]
pub async fn pick_whatsapp_file(app: AppHandle) -> Result<Option<String>, String> {
    let mut dialog = rfd::AsyncFileDialog::new()
        .add_filter("WhatsApp Chat Export (.txt)", &["txt"])
        .set_title("Select WhatsApp .txt Export");
    if let Some(window) = app.get_webview_window(MAIN_WINDOW_LABEL) {
        dialog = dialog.set_parent(&window);
    }
    let picked = dialog.pick_file().await;
    Ok(picked.map(|handle| handle.path().to_string_lossy().into_owned()))
}

/// Opens a native OS folder picker for selecting a directory containing `.eml` emails.
#[tauri::command]
pub async fn pick_eml_folder(app: AppHandle) -> Result<Option<String>, String> {
    let mut dialog = rfd::AsyncFileDialog::new().set_title("Select Folder Containing .eml Emails");
    if let Some(window) = app.get_webview_window(MAIN_WINDOW_LABEL) {
        dialog = dialog.set_parent(&window);
    }
    let picked = dialog.pick_folder().await;
    Ok(picked.map(|handle| handle.path().to_string_lossy().into_owned()))
}

/// Imports and extracts promise candidates from a WhatsApp `.txt` file for user review (does not save yet).
#[tauri::command]
pub async fn import_whatsapp_preview(
    path: String,
    self_identifiers: Option<Vec<String>>,
    service: State<'_, PromiseService>,
) -> Result<ImportPreviewResult, String> {
    service
        .preview_whatsapp_import(path, self_identifiers.unwrap_or_default())
        .await
}

/// Imports and extracts promise candidates from an `.eml` folder for user review (does not save yet).
#[tauri::command]
pub async fn import_eml_folder_preview(
    folder_path: String,
    self_identifiers: Option<Vec<String>>,
    service: State<'_, PromiseService>,
) -> Result<ImportPreviewResult, String> {
    service
        .preview_eml_folder_import(folder_path, self_identifiers.unwrap_or_default())
        .await
}

/// Atomically commits accepted candidates to encrypted SQLite storage and records rejected fingerprints.
#[tauri::command]
pub async fn commit_import_review(
    request: CommitImportRequest,
    service: State<'_, PromiseService>,
) -> Result<CommitImportResult, String> {
    service.commit_import_review(request).await
}

/// Marks a persisted promise completed (`done`) with completion timestamp.
#[tauri::command]
pub async fn complete_promise(
    id: String,
    service: State<'_, PromiseService>,
) -> Result<Promise, String> {
    service.complete_promise(id).await
}

/// Marks a persisted promise cancelled.
#[tauri::command]
pub async fn cancel_promise(
    id: String,
    service: State<'_, PromiseService>,
) -> Result<Promise, String> {
    service.cancel_promise(id).await
}

/// Tombstone-deletes a persisted promise locally and logs a signed sync tombstone.
#[tauri::command]
pub async fn delete_promise(id: String, service: State<'_, PromiseService>) -> Result<(), String> {
    service.delete_promise(id).await
}

/// Returns sanitized sync identity status, LAN discovery state, paired devices, conflict count, and active pairing.
#[tauri::command]
pub async fn get_sync_status(
    sync_engine: State<'_, SyncEngine>,
) -> Result<SyncStatusSnapshot, String> {
    let engine = sync_engine.inner().clone();
    tauri::async_runtime::spawn_blocking(move || engine.get_status_snapshot())
        .await
        .map_err(|_| "Failed reading sync status snapshot.".to_owned())
}

/// Renames this device's display label in encrypted local sync metadata.
#[tauri::command]
pub async fn rename_local_device(
    new_name: String,
    service: State<'_, PromiseService>,
) -> Result<String, String> {
    service.rename_local_device(new_name).await
}

/// Renames a paired device entry locally.
#[tauri::command]
pub async fn rename_paired_device(
    device_id: String,
    new_name: String,
    service: State<'_, PromiseService>,
) -> Result<SyncDeviceInfo, String> {
    service.rename_paired_device(device_id, new_name).await
}

/// Immediately revokes trust for a paired device, refusing future Noise_IK sessions and inbound batches.
#[tauri::command]
pub async fn revoke_paired_device(
    device_id: String,
    service: State<'_, PromiseService>,
) -> Result<SyncDeviceInfo, String> {
    service.revoke_paired_device(device_id).await
}

/// Opens a temporary single-use Noise_XXpsk3 pairing listener and returns QR matrix + `ora-pair:v1:` token.
#[tauri::command]
pub async fn start_pairing(
    sync_engine: State<'_, SyncEngine>,
) -> Result<PairingSessionView, String> {
    let engine = sync_engine.inner().clone();
    tauri::async_runtime::spawn_blocking(move || engine.start_pairing(None))
        .await
        .map_err(|_| "Failed starting pairing session.".to_owned())?
}

/// Connects to an inviting peer using a pasted/scanned `ora-pair:v1:` token.
#[tauri::command]
pub async fn join_pairing(
    invitation: String,
    sync_engine: State<'_, SyncEngine>,
) -> Result<PairingSessionView, String> {
    let engine = sync_engine.inner().clone();
    tauri::async_runtime::spawn_blocking(move || engine.join_pairing(invitation))
        .await
        .map_err(|_| "Failed joining pairing session.".to_owned())?
}

/// Confirms the 6-digit SAS code on this device; trust is committed only once both devices approve.
#[tauri::command]
pub async fn approve_pairing(
    session_id: String,
    sync_engine: State<'_, SyncEngine>,
) -> Result<PairingSessionView, String> {
    let engine = sync_engine.inner().clone();
    tauri::async_runtime::spawn_blocking(move || engine.approve_pairing(&session_id))
        .await
        .map_err(|_| "Failed confirming pairing session.".to_owned())?
}

/// Rejects an in-progress SAS pairing confirmation cleanly without storing trust.
#[tauri::command]
pub async fn reject_pairing(
    session_id: String,
    sync_engine: State<'_, SyncEngine>,
) -> Result<PairingSessionView, String> {
    let engine = sync_engine.inner().clone();
    tauri::async_runtime::spawn_blocking(move || engine.reject_pairing(&session_id))
        .await
        .map_err(|_| "Failed rejecting pairing session.".to_owned())?
}

/// Cancels any active pairing listener or handshake cleanly.
#[tauri::command]
pub async fn cancel_pairing(sync_engine: State<'_, SyncEngine>) -> Result<(), String> {
    let engine = sync_engine.inner().clone();
    tauri::async_runtime::spawn_blocking(move || engine.cancel_pairing())
        .await
        .map_err(|_| "Failed cancelling pairing session.".to_owned())?
}

/// Triggers an immediate authenticated sync attempt with one or all trusted paired peers.
#[tauri::command]
pub async fn sync_now(
    device_id: Option<String>,
    sync_engine: State<'_, SyncEngine>,
) -> Result<SyncRunSummary, String> {
    let engine = sync_engine.inner().clone();
    tauri::async_runtime::spawn_blocking(move || engine.sync_now_blocking(device_id))
        .await
        .map_err(|_| "Failed running sync task.".to_owned())
}

/// Lists all unresolved sync conflicts detected across concurrent multi-device edits.
#[tauri::command]
pub async fn list_sync_conflicts(
    service: State<'_, PromiseService>,
) -> Result<Vec<SyncConflictRecord>, String> {
    service.list_sync_conflicts().await
}

/// Resolves an open sync conflict via Keep Local, Use Remote, or Manual Merge, propagating causal history.
#[tauri::command]
pub async fn resolve_sync_conflict(
    request: ResolveConflictRequest,
    service: State<'_, PromiseService>,
) -> Result<Option<Promise>, String> {
    service.resolve_sync_conflict(request).await
}

#[cfg(test)]
mod tests {
    use super::AppMeta;

    #[test]
    fn app_meta_serializes_expected_fields() {
        let meta = AppMeta {
            name: "Ora".to_owned(),
            version: "0.1.0".to_owned(),
            identifier: "ai.projectora.oratray".to_owned(),
            platform: std::env::consts::OS,
        };
        let json = serde_json::to_value(&meta).expect("AppMeta must serialize");
        assert_eq!(json["name"], "Ora");
        assert_eq!(json["identifier"], "ai.projectora.oratray");
    }
}
