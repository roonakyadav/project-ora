use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use crate::domain::import::{
    CommitImportRequest, CommitImportResult, ImportPreviewResult, PreviousDecision,
};
use crate::domain::promise::resolve_timezone;
use crate::domain::sync::{
    ResolveConflictRequest, SignedSyncChange, SyncConflictRecord, SyncDeviceInfo,
};
use crate::domain::{
    CreatePromiseInput, EligibleReminderRecord, ListPromisesQuery, NotificationActionOutcome,
    Promise, PromiseReminderState, SourceType, UpdatePromiseInput, now_unix_ms,
};
use crate::extraction;
use crate::storage::connection::{DB_FILENAME, VerifiedConnectionPragmas};
use crate::storage::repository;
use crate::storage::sync_repository::{self, AppliedBatchReport, TrustedPeerRecord};
use crate::storage::{
    IdentityKeyProvider, KeyProvider, MemoryIdentityKeyProvider, OsKeyringProvider, StorageError,
    StorageService, StorageStatus,
};
use crate::sync::crypto::LocalSyncIdentity;

type ScheduleChangeListener = Arc<dyn Fn() + Send + Sync>;

#[derive(Debug, Clone)]
pub struct IdentityStatusSnapshot {
    pub ready: bool,
    pub backend: &'static str,
    pub error_code: Option<String>,
    pub error_message: Option<String>,
}

/// Application service orchestrating encrypted storage lifecycle, sync identity, and non-blocking async CRUD calls.
#[derive(Clone)]
pub struct PromiseService {
    inner: Arc<PromiseServiceInner>,
}

struct PromiseServiceInner {
    db_path: PathBuf,
    legacy_roaming_dir: Option<PathBuf>,
    key_provider: Arc<dyn KeyProvider>,
    identity_provider: Arc<dyn IdentityKeyProvider>,
    preferred_device_name: Option<String>,
    init_guard: Mutex<()>,
    storage: Mutex<Option<Arc<StorageService>>>,
    local_identity: Mutex<Option<LocalSyncIdentity>>,
    identity_status: Mutex<IdentityStatusSnapshot>,
    change_listeners: Mutex<Vec<ScheduleChangeListener>>,
    sync_listeners: Mutex<Vec<ScheduleChangeListener>>,
}

impl PromiseService {
    pub fn for_app_data_dir(app_local_data_dir: &Path) -> Self {
        Self::for_vault_dirs(app_local_data_dir, None, "ai.projectora.oratray")
    }

    pub fn for_vault_dirs(
        app_local_data_dir: &Path,
        legacy_roaming_dir: Option<PathBuf>,
        app_identifier: &str,
    ) -> Self {
        let filtered_roaming = legacy_roaming_dir.filter(|p| p != app_local_data_dir);
        Self::with_roaming_and_providers(
            app_local_data_dir.join(DB_FILENAME),
            filtered_roaming,
            Arc::new(OsKeyringProvider::for_app_identifier(app_identifier)),
            Arc::new(OsKeyringProvider::for_app_identifier_identity(
                app_identifier,
            )),
            None,
        )
    }

    pub fn with_provider(db_path: PathBuf, key_provider: Arc<dyn KeyProvider>) -> Self {
        Self::with_roaming_and_providers(
            db_path,
            None,
            key_provider,
            Arc::new(MemoryIdentityKeyProvider::empty()),
            None,
        )
    }

    pub fn with_providers(
        db_path: PathBuf,
        key_provider: Arc<dyn KeyProvider>,
        identity_provider: Arc<dyn IdentityKeyProvider>,
        preferred_device_name: Option<String>,
    ) -> Self {
        Self::with_roaming_and_providers(
            db_path,
            None,
            key_provider,
            identity_provider,
            preferred_device_name,
        )
    }

    pub fn with_roaming_and_provider(
        db_path: PathBuf,
        legacy_roaming_dir: Option<PathBuf>,
        key_provider: Arc<dyn KeyProvider>,
    ) -> Self {
        Self::with_roaming_and_providers(
            db_path,
            legacy_roaming_dir,
            key_provider,
            Arc::new(MemoryIdentityKeyProvider::empty()),
            None,
        )
    }

    pub fn with_roaming_and_providers(
        db_path: PathBuf,
        legacy_roaming_dir: Option<PathBuf>,
        key_provider: Arc<dyn KeyProvider>,
        identity_provider: Arc<dyn IdentityKeyProvider>,
        preferred_device_name: Option<String>,
    ) -> Self {
        let identity_backend = identity_provider.backend_name();
        Self {
            inner: Arc::new(PromiseServiceInner {
                db_path,
                legacy_roaming_dir,
                key_provider,
                identity_provider,
                preferred_device_name,
                init_guard: Mutex::new(()),
                storage: Mutex::new(None),
                local_identity: Mutex::new(None),
                identity_status: Mutex::new(IdentityStatusSnapshot {
                    ready: false,
                    backend: identity_backend,
                    error_code: None,
                    error_message: Some("Initializing device sync identity...".to_owned()),
                }),
                change_listeners: Mutex::new(Vec::new()),
                sync_listeners: Mutex::new(Vec::new()),
            }),
        }
    }

    /// Registers a wake-up listener notified whenever storage unlocks or promises change.
    pub fn register_change_listener(&self, listener: ScheduleChangeListener) {
        self.inner
            .change_listeners
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(listener);
    }

    /// Registers a wake-up listener notified whenever local promise/conflict mutations occur.
    pub fn register_sync_listener(&self, listener: ScheduleChangeListener) {
        self.inner
            .sync_listeners
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(listener);
    }

    /// Emits schedule-change notifications without holding any internal service locks.
    pub fn notify_schedule_change(&self) {
        let listeners = self
            .inner
            .change_listeners
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        for listener in listeners {
            listener();
        }
    }

    /// Emits local sync-change notifications without holding internal service locks.
    pub fn notify_sync_change(&self) {
        let listeners = self
            .inner
            .sync_listeners
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        for listener in listeners {
            listener();
        }
    }

    /// Non-blocking cached readiness check safe for tray/UI command guards.
    pub fn is_ready_cached(&self) -> bool {
        let guard = self
            .inner
            .storage
            .lock()
            .expect("promise service storage lock poisoned");
        guard.as_ref().is_some_and(|svc| svc.is_ready_cached())
    }

    pub fn local_identity_cached(&self) -> Option<LocalSyncIdentity> {
        self.inner
            .local_identity
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    pub fn identity_status_cached(&self) -> IdentityStatusSnapshot {
        self.inner
            .identity_status
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    fn init_sync_identity_with_storage(&self, svc: &StorageService) {
        let backend = self.inner.identity_provider.backend_name();
        if !svc.is_ready_cached() {
            *self
                .inner
                .local_identity
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
            let st = svc.status();
            *self
                .inner
                .identity_status
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = IdentityStatusSnapshot {
                ready: false,
                backend,
                error_code: st.error_code,
                error_message: st.error_message,
            };
            return;
        }

        let res = svc.with_connection(|conn| {
            sync_repository::initialize_or_verify_sync_identity(
                conn,
                self.inner.identity_provider.as_ref(),
                self.inner.preferred_device_name.as_deref(),
            )
        });

        match res {
            Ok(identity) => {
                *self
                    .inner
                    .local_identity
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(identity);
                *self
                    .inner
                    .identity_status
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner) = IdentityStatusSnapshot {
                    ready: true,
                    backend,
                    error_code: None,
                    error_message: None,
                };
            }
            Err(err) => {
                eprintln!("[ora] {}", err.to_diagnostic_summary());
                *self
                    .inner
                    .local_identity
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
                *self
                    .inner
                    .identity_status
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner) = IdentityStatusSnapshot {
                    ready: false,
                    backend,
                    error_code: Some(err.error_code().to_owned()),
                    error_message: Some(err.to_user_message()),
                };
            }
        }
    }

    /// Initializes the encrypted storage service once on a blocking worker without repeating
    /// initialization on subsequent calls.
    pub fn initialize_blocking(&self) -> StorageStatus {
        let status = {
            let _init_lock = self
                .inner
                .init_guard
                .lock()
                .expect("promise service init lock poisoned");

            let mut guard = self
                .inner
                .storage
                .lock()
                .expect("promise service storage lock poisoned");

            if let Some(existing) = guard.as_ref() {
                existing.status()
            } else {
                let svc = Arc::new(StorageService::initialize_with_provider_and_roaming(
                    self.inner.db_path.clone(),
                    self.inner.legacy_roaming_dir.clone(),
                    self.inner.key_provider.clone(),
                ));
                let status = svc.status();
                self.init_sync_identity_with_storage(&svc);
                *guard = Some(svc);
                status
            }
        };
        if status.ready {
            self.notify_schedule_change();
        }
        status
    }

    fn get_or_init_storage(&self) -> Arc<StorageService> {
        if let Some(existing) = self
            .inner
            .storage
            .lock()
            .expect("promise service storage lock poisoned")
            .as_ref()
            .cloned()
        {
            return existing;
        }

        let _ = self.initialize_blocking();
        self.inner
            .storage
            .lock()
            .expect("promise service storage lock poisoned")
            .as_ref()
            .cloned()
            .expect("storage service initialized after initialize_blocking")
    }

    pub async fn get_storage_status(&self) -> Result<StorageStatus, String> {
        let this = self.clone();
        tauri::async_runtime::spawn_blocking(move || {
            let svc = this.get_or_init_storage();
            svc.status()
        })
        .await
        .map_err(|_| "Unable to query encrypted storage status cleanly.".to_owned())
    }

    pub async fn retry_storage_unlock(&self) -> Result<StorageStatus, String> {
        let this = self.clone();
        let status = tauri::async_runtime::spawn_blocking(move || {
            let svc = this.get_or_init_storage();
            let status = svc.try_unlock_and_open();
            this.init_sync_identity_with_storage(&svc);
            status
        })
        .await
        .map_err(|_| "Encrypted storage recovery task failed cleanly.".to_owned())?;

        if status.ready {
            self.notify_schedule_change();
            self.notify_sync_change();
        }
        Ok(status)
    }

    pub async fn verify_security_pragmas(&self) -> Result<VerifiedConnectionPragmas, StorageError> {
        let this = self.clone();
        tauri::async_runtime::spawn_blocking(move || {
            let svc = this.get_or_init_storage();
            svc.verify_security_pragmas()
        })
        .await
        .map_err(|_| StorageError::NotInitialized("blocking_task_failed".to_owned()))?
    }

    pub fn run_db_blocking<F, T>(&self, op: F) -> Result<T, StorageError>
    where
        F: FnOnce(&mut rusqlite::Connection) -> Result<T, StorageError>,
    {
        let svc = self.get_or_init_storage();
        svc.with_connection(op)
    }

    async fn run_db<F, T>(&self, op: F) -> Result<T, StorageError>
    where
        F: FnOnce(&mut rusqlite::Connection) -> Result<T, StorageError> + Send + 'static,
        T: Send + 'static,
    {
        let this = self.clone();
        tauri::async_runtime::spawn_blocking(move || {
            let svc = this.get_or_init_storage();
            svc.with_connection(op)
        })
        .await
        .map_err(|_| StorageError::NotInitialized("blocking_task_failed".to_owned()))?
    }

    async fn run_db_mutating<F, T>(&self, op: F) -> Result<T, String>
    where
        F: FnOnce(&mut rusqlite::Connection, Option<&LocalSyncIdentity>) -> Result<T, StorageError>
            + Send
            + 'static,
        T: Send + 'static,
    {
        let this = self.clone();
        let result = tauri::async_runtime::spawn_blocking(move || {
            let svc = this.get_or_init_storage();
            let actor = this.local_identity_cached();
            svc.with_connection(|conn| op(conn, actor.as_ref()))
        })
        .await
        .map_err(|_| StorageError::NotInitialized("blocking_task_failed".to_owned()))
        .and_then(|inner| inner)
        .map_err(|err| err.to_user_message())?;

        self.notify_schedule_change();
        self.notify_sync_change();
        Ok(result)
    }

    pub async fn create_promise(&self, input: CreatePromiseInput) -> Result<Promise, String> {
        self.create_promise_with_due_flag(input, None).await
    }

    /// Persists a newly created promise while honoring explicit `due_has_time` precision.
    pub async fn create_promise_with_due_flag(
        &self,
        input: CreatePromiseInput,
        due_has_time: Option<bool>,
    ) -> Result<Promise, String> {
        let has_time = due_has_time.unwrap_or(true);
        self.run_db_mutating(move |conn, actor| {
            repository::create_promise_with_details_sync(conn, input, has_time, None, actor)
        })
        .await
    }

    pub async fn list_promises(&self, query: ListPromisesQuery) -> Result<Vec<Promise>, String> {
        self.run_db(move |conn| repository::list_promises(conn, query))
            .await
            .map_err(|err| err.to_user_message())
    }

    pub async fn get_promise(&self, id: String) -> Result<Promise, String> {
        self.run_db(move |conn| repository::get_promise(conn, &id))
            .await
            .map_err(|err| err.to_user_message())
    }

    pub async fn update_promise(&self, input: UpdatePromiseInput) -> Result<Promise, String> {
        self.run_db_mutating(move |conn, actor| {
            repository::update_promise_with_due_flag_sync(conn, input, None, actor)
        })
        .await
    }

    pub async fn update_promise_with_due_flag(
        &self,
        input: UpdatePromiseInput,
        due_has_time: Option<bool>,
    ) -> Result<Promise, String> {
        self.run_db_mutating(move |conn, actor| {
            repository::update_promise_with_due_flag_sync(conn, input, due_has_time, actor)
        })
        .await
    }

    pub async fn capture_quick_promise(
        &self,
        text: String,
        due_timezone: Option<String>,
    ) -> Result<Promise, String> {
        let trimmed = text.trim().to_owned();
        if trimmed.is_empty() {
            return Err("Commitment text cannot be empty.".to_owned());
        }
        let tz = resolve_timezone(due_timezone.as_deref())?;
        let now_ms = now_unix_ms();
        let (counterparty, due_at_ms, due_has_time, due_confidence) =
            extraction::extract_quick_capture_interpretation(&trimmed, now_ms, &tz);

        self.run_db_mutating(move |conn, actor| {
            repository::create_promise_with_details_sync(
                conn,
                CreatePromiseInput {
                    action_text: trimmed.clone(),
                    counterparty,
                    owner: None,
                    raw_input: Some(trimmed),
                    source_type: Some(SourceType::QuickCapture),
                    source_ref: None,
                    due_at_ms,
                    due_timezone: Some(tz),
                    due_confidence: Some(due_confidence),
                },
                due_has_time,
                None,
                actor,
            )
        })
        .await
    }

    pub async fn preview_whatsapp_import(
        &self,
        file_path: String,
        self_identifiers: Vec<String>,
    ) -> Result<ImportPreviewResult, String> {
        let this = self.clone();
        tauri::async_runtime::spawn_blocking(move || -> Result<ImportPreviewResult, String> {
            let svc = this.get_or_init_storage();
            // Fail closed BEFORE parsing/exposing previews when encrypted storage is locked.
            svc.with_connection(|_| Ok(()))
                .map_err(|err| err.to_user_message())?;

            let mut preview = extraction::extract_whatsapp_preview(
                Path::new(&file_path),
                &self_identifiers,
                None,
            )?;
            annotate_existing_decisions(&svc, &mut preview)?;
            Ok(preview)
        })
        .await
        .map_err(|_| "WhatsApp import background task failed cleanly.".to_owned())?
    }

    pub async fn preview_eml_folder_import(
        &self,
        folder_path: String,
        self_identifiers: Vec<String>,
    ) -> Result<ImportPreviewResult, String> {
        let this = self.clone();
        tauri::async_runtime::spawn_blocking(move || -> Result<ImportPreviewResult, String> {
            let svc = this.get_or_init_storage();
            svc.with_connection(|_| Ok(()))
                .map_err(|err| err.to_user_message())?;

            let mut preview = extraction::extract_eml_folder_preview(
                Path::new(&folder_path),
                &self_identifiers,
                None,
            )?;
            annotate_existing_decisions(&svc, &mut preview)?;
            Ok(preview)
        })
        .await
        .map_err(|_| "Email folder import background task failed cleanly.".to_owned())?
    }

    pub async fn commit_import_review(
        &self,
        request: CommitImportRequest,
    ) -> Result<CommitImportResult, String> {
        let this = self.clone();
        let res = tauri::async_runtime::spawn_blocking(move || {
            let svc = this.get_or_init_storage();
            let actor = this.local_identity_cached();
            svc.with_connection(|conn| {
                repository::commit_import_review_sync(conn, request, actor.as_ref())
            })
        })
        .await
        .map_err(|_| StorageError::NotInitialized("blocking_task_failed".to_owned()))
        .and_then(|inner| inner)
        .map_err(|err| err.to_user_message())?;

        if res.accepted_count > 0 {
            self.notify_schedule_change();
            self.notify_sync_change();
        }
        Ok(res)
    }

    pub async fn complete_promise(&self, id: String) -> Result<Promise, String> {
        self.run_db_mutating(move |conn, actor| repository::complete_promise_sync(conn, &id, actor))
            .await
    }

    pub async fn cancel_promise(&self, id: String) -> Result<Promise, String> {
        self.run_db_mutating(move |conn, actor| repository::cancel_promise_sync(conn, &id, actor))
            .await
    }

    pub async fn delete_promise(&self, id: String) -> Result<(), String> {
        self.run_db_mutating(move |conn, actor| repository::delete_promise_sync(conn, &id, actor))
            .await
    }

    pub fn list_eligible_reminders_blocking(
        &self,
    ) -> Result<Vec<EligibleReminderRecord>, StorageError> {
        let svc = self.get_or_init_storage();
        svc.with_connection(|conn| repository::list_eligible_reminders(conn))
    }

    pub fn get_reminder_state_blocking(
        &self,
        id: &str,
    ) -> Result<Option<PromiseReminderState>, StorageError> {
        let svc = self.get_or_init_storage();
        svc.with_connection(|conn| repository::get_reminder_state(conn, id))
    }

    pub fn get_promise_blocking(&self, id: &str) -> Result<Promise, StorageError> {
        let svc = self.get_or_init_storage();
        svc.with_connection(|conn| repository::get_promise(conn, id))
    }

    pub fn claim_due_reminder_dispatch_blocking(
        &self,
        promise_id: &str,
        target_due_ms: i64,
        now_ms: i64,
        delivery_token: &str,
    ) -> Result<Option<Option<String>>, StorageError> {
        let svc = self.get_or_init_storage();
        svc.with_connection(|conn| {
            repository::claim_due_reminder_dispatch(
                conn,
                promise_id,
                target_due_ms,
                now_ms,
                delivery_token,
            )
        })
    }

    pub fn record_reminder_delivery_result_blocking(
        &self,
        promise_id: &str,
        delivery_token: &str,
        os_notification_id: Option<&str>,
        error_summary: Option<&str>,
        now_ms: i64,
        next_retry_at_ms: Option<i64>,
    ) -> Result<(), StorageError> {
        let svc = self.get_or_init_storage();
        svc.with_connection(|conn| {
            repository::record_reminder_delivery_result(
                conn,
                promise_id,
                delivery_token,
                os_notification_id,
                error_summary,
                now_ms,
                next_retry_at_ms,
            )
        })
    }

    pub fn apply_notification_done_blocking(
        &self,
        promise_id: &str,
        delivery_token: &str,
        now_ms: i64,
    ) -> Result<NotificationActionOutcome, StorageError> {
        let svc = self.get_or_init_storage();
        let actor = self.local_identity_cached();
        let outcome = svc.with_connection(|conn| {
            repository::apply_notification_done_sync(
                conn,
                promise_id,
                delivery_token,
                now_ms,
                actor.as_ref(),
            )
        })?;
        match outcome {
            NotificationActionOutcome::Completed(_) => {
                self.notify_schedule_change();
                self.notify_sync_change();
            }
            NotificationActionOutcome::AlreadyDone(_) => {
                self.notify_schedule_change();
            }
            _ => {}
        }
        Ok(outcome)
    }

    pub fn apply_notification_snooze_blocking(
        &self,
        promise_id: &str,
        delivery_token: &str,
        action_time_ms: i64,
        snooze_duration_ms: i64,
    ) -> Result<NotificationActionOutcome, StorageError> {
        let svc = self.get_or_init_storage();
        let outcome = svc.with_connection(|conn| {
            repository::apply_notification_snooze(
                conn,
                promise_id,
                delivery_token,
                action_time_ms,
                snooze_duration_ms,
            )
        })?;
        if matches!(outcome, NotificationActionOutcome::Snoozed(_)) {
            self.notify_schedule_change();
        }
        Ok(outcome)
    }

    pub fn load_local_identity_info_blocking(
        &self,
    ) -> Result<Option<sync_repository::LocalIdentityPublicInfo>, StorageError> {
        self.run_db_blocking(|conn| sync_repository::load_local_identity_public_info(conn))
    }

    pub async fn rename_local_device(&self, new_name: String) -> Result<String, String> {
        let this = self.clone();
        let updated = tauri::async_runtime::spawn_blocking(move || {
            let svc = this.get_or_init_storage();
            let clean =
                svc.with_connection(|conn| sync_repository::rename_local_device(conn, &new_name))?;
            if let Some(id) = this
                .inner
                .local_identity
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .as_mut()
            {
                id.device_name = clean.clone();
            }
            Ok::<_, StorageError>(clean)
        })
        .await
        .map_err(|_| StorageError::NotInitialized("blocking_task_failed".to_owned()))
        .and_then(|inner| inner)
        .map_err(|err| err.to_user_message())?;

        self.notify_sync_change();
        Ok(updated)
    }

    pub fn list_sync_devices_blocking(&self) -> Result<Vec<TrustedPeerRecord>, StorageError> {
        self.run_db_blocking(|conn| sync_repository::list_sync_devices(conn))
    }

    pub async fn list_sync_devices(&self) -> Result<Vec<SyncDeviceInfo>, String> {
        let records = self
            .run_db(|conn| sync_repository::list_sync_devices(conn))
            .await
            .map_err(|err| err.to_user_message())?;
        Ok(records.into_iter().map(|r| r.info).collect())
    }

    pub fn get_sync_device_blocking(
        &self,
        device_id: &str,
    ) -> Result<Option<TrustedPeerRecord>, StorageError> {
        self.run_db_blocking(|conn| sync_repository::get_sync_device(conn, device_id))
    }

    pub fn save_paired_device_blocking(
        &self,
        peer_device_id: &str,
        peer_device_name: &str,
        noise_pubkey: &[u8; 32],
        signing_pubkey: &[u8; 32],
        fingerprint: &str,
        endpoints: &[String],
    ) -> Result<SyncDeviceInfo, StorageError> {
        let local_id = self.local_identity_cached().ok_or_else(|| {
            StorageError::SyncIdentityUnavailable("local_identity_locked".to_owned())
        })?;
        let saved = self.run_db_blocking(|conn| {
            sync_repository::save_paired_device(
                conn,
                &local_id.device_id,
                peer_device_id,
                peer_device_name,
                noise_pubkey,
                signing_pubkey,
                fingerprint,
                endpoints,
            )
        })?;
        self.notify_sync_change();
        Ok(saved)
    }

    pub async fn rename_paired_device(
        &self,
        device_id: String,
        new_name: String,
    ) -> Result<SyncDeviceInfo, String> {
        let updated = self
            .run_db(move |conn| sync_repository::rename_paired_device(conn, &device_id, &new_name))
            .await
            .map_err(|err| err.to_user_message())?;
        self.notify_sync_change();
        Ok(updated)
    }

    pub async fn revoke_paired_device(&self, device_id: String) -> Result<SyncDeviceInfo, String> {
        let updated = self
            .run_db(move |conn| sync_repository::revoke_paired_device(conn, &device_id))
            .await
            .map_err(|err| err.to_user_message())?;
        self.notify_sync_change();
        Ok(updated)
    }

    pub fn update_peer_sync_telemetry_blocking(
        &self,
        device_id: &str,
        addrs: Option<&[String]>,
        seen: bool,
        synced: bool,
        status_label: &str,
        error_message: Option<&str>,
    ) -> Result<(), StorageError> {
        self.run_db_blocking(|conn| {
            sync_repository::update_peer_sync_telemetry(
                conn,
                device_id,
                addrs,
                seen,
                synced,
                status_label,
                error_message,
            )
        })
    }

    pub fn consume_pairing_nonce_blocking(
        &self,
        nonce_b64: &str,
        expires_at_ms: i64,
        now_ms: i64,
    ) -> Result<(), StorageError> {
        self.run_db_blocking(|conn| {
            sync_repository::consume_pairing_nonce(conn, nonce_b64, expires_at_ms, now_ms)
        })
    }

    pub fn is_pairing_nonce_used_blocking(&self, nonce_b64: &str) -> Result<bool, StorageError> {
        self.run_db_blocking(|conn| sync_repository::is_pairing_nonce_used(conn, nonce_b64))
    }

    pub fn get_local_have_heads_blocking(&self) -> Result<BTreeMap<String, u64>, StorageError> {
        self.run_db_blocking(|conn| sync_repository::get_local_have_heads(conn))
    }

    pub fn list_unsynced_changes_for_peer_blocking(
        &self,
        peer_have_heads: &BTreeMap<String, u64>,
        max_changes: usize,
        max_bytes: usize,
    ) -> Result<(Vec<SignedSyncChange>, bool), StorageError> {
        self.run_db_blocking(|conn| {
            sync_repository::list_unsynced_changes_for_peer(
                conn,
                peer_have_heads,
                max_changes,
                max_bytes,
            )
        })
    }

    pub fn record_peer_acked_heads_blocking(
        &self,
        peer_device_id: &str,
        acked_heads: &BTreeMap<String, u64>,
    ) -> Result<(), StorageError> {
        self.run_db_blocking(|conn| {
            sync_repository::record_peer_acked_heads(conn, peer_device_id, acked_heads)
        })
    }

    pub fn apply_incoming_sync_batch_blocking(
        &self,
        from_peer_id: &str,
        changes: &[SignedSyncChange],
    ) -> Result<AppliedBatchReport, StorageError> {
        let local_identity = self.local_identity_cached().ok_or_else(|| {
            StorageError::SyncIdentityUnavailable("local_identity_locked".to_owned())
        })?;
        let report = self.run_db_blocking(|conn| {
            sync_repository::apply_incoming_sync_batch(conn, &local_identity, from_peer_id, changes)
        })?;
        if report.promises_changed {
            self.notify_schedule_change();
        }
        Ok(report)
    }

    pub fn list_sync_conflicts_blocking(&self) -> Result<Vec<SyncConflictRecord>, StorageError> {
        self.run_db_blocking(|conn| sync_repository::list_unresolved_conflicts(conn))
    }

    pub async fn list_sync_conflicts(&self) -> Result<Vec<SyncConflictRecord>, String> {
        self.run_db(|conn| sync_repository::list_unresolved_conflicts(conn))
            .await
            .map_err(|err| err.to_user_message())
    }

    pub async fn resolve_sync_conflict(
        &self,
        request: ResolveConflictRequest,
    ) -> Result<Option<Promise>, String> {
        let this = self.clone();
        let resolved = tauri::async_runtime::spawn_blocking(move || {
            let svc = this.get_or_init_storage();
            let identity = this.local_identity_cached().ok_or_else(|| {
                StorageError::SyncIdentityUnavailable("local_identity_locked".to_owned())
            })?;
            svc.with_connection(|conn| {
                sync_repository::resolve_sync_conflict(conn, &identity, request)
            })
        })
        .await
        .map_err(|_| StorageError::NotInitialized("blocking_task_failed".to_owned()))
        .and_then(|inner| inner)
        .map_err(|err| err.to_user_message())?;

        self.notify_schedule_change();
        self.notify_sync_change();
        Ok(resolved)
    }

    pub fn retire_acknowledged_tombstones_blocking(
        &self,
        now_ms: i64,
    ) -> Result<usize, StorageError> {
        self.run_db_blocking(|conn| sync_repository::retire_acknowledged_tombstones(conn, now_ms))
    }

    pub fn shutdown(&self) {
        if let Some(svc) = self
            .inner
            .storage
            .lock()
            .expect("promise service storage lock poisoned")
            .as_ref()
            .cloned()
        {
            svc.shutdown();
        }
    }
}

fn annotate_existing_decisions(
    svc: &StorageService,
    preview: &mut ImportPreviewResult,
) -> Result<(), String> {
    let fps: Vec<String> = preview
        .candidates
        .iter()
        .map(|c| c.fingerprint.clone())
        .collect();
    if fps.is_empty() {
        return Ok(());
    }

    let existing = svc
        .with_connection(|conn| repository::lookup_import_decisions(conn, &fps))
        .map_err(|err| err.to_user_message())?;

    for cand in &mut preview.candidates {
        if let Some(&prev) = existing.get(&cand.fingerprint) {
            cand.previously_decided = Some(prev);
            cand.already_imported = prev == PreviousDecision::Accepted;
        }
    }

    Ok(())
}
