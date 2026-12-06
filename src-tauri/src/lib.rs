use tauri::{Emitter, Manager, RunEvent, WindowEvent};

pub mod commands;
pub mod domain;
pub mod extraction;
pub mod notifications;
pub mod platform;
pub mod reminders;
pub mod services;
pub mod shortcuts;
pub mod storage;
pub mod sync;
pub mod window_manager;

/// Shared lifecycle state coordinating lazy WebView destruction and explicit tray exit.
#[derive(Default)]
pub struct AppState {
    window_manager: window_manager::WindowManager,
}

impl AppState {
    /// Returns the window lifecycle manager governing lazy `"main"` panel instances.
    pub fn window_manager(&self) -> &window_manager::WindowManager {
        &self.window_manager
    }

    /// Marks that an explicit Quit action was requested.
    pub fn request_exit(&self) {
        self.window_manager.request_exit_flag();
    }

    /// Returns true only after an explicit Quit request.
    pub fn should_exit(&self) -> bool {
        self.window_manager.should_exit()
    }
}

#[cfg(target_os = "windows")]
fn run_windows_com_embedding_activation() {
    use std::path::PathBuf;

    let Some(local_app_data) = std::env::var_os("LOCALAPPDATA") else {
        return;
    };
    let app_id = "ai.projectora.oratray";
    let local_dir = PathBuf::from(local_app_data).join(app_id);
    let legacy_roaming = std::env::var_os("APPDATA")
        .map(|p| PathBuf::from(p).join(app_id))
        .filter(|p| p != &local_dir);

    let promise_service =
        services::PromiseService::for_vault_dirs(&local_dir, legacy_roaming, app_id);
    let status = promise_service.initialize_blocking();
    if !status.ready {
        eprintln!(
            "[ora] encrypted storage unavailable during Windows COM activation (code={})",
            status.error_code.as_deref().unwrap_or("unknown")
        );
    }

    // Always register COM LocalServer32 cleanly even if vault unlock failed so Windows does not
    // stall waiting for COM server registration, while refusing mutations when locked.
    let svc_for_cb = promise_service.clone();
    notifications::windows::run_headless_com_activator_mode(app_id, move |event| {
        if !svc_for_cb.is_ready_cached() {
            return;
        }
        let now_ms = domain::now_unix_ms();
        match event.action {
            domain::NotificationActionKind::Done => {
                let _ = svc_for_cb.apply_notification_done_blocking(
                    &event.promise_id,
                    &event.delivery_token,
                    now_ms,
                );
            }
            domain::NotificationActionKind::SnoozeOneHour => {
                let _ = svc_for_cb.apply_notification_snooze_blocking(
                    &event.promise_id,
                    &event.delivery_token,
                    now_ms,
                    domain::DEFAULT_SNOOZE_DURATION_MS,
                );
            }
        }
    });

    promise_service.shutdown();
}

/// Initializes and runs the Tauri tray application event loop.
#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    #[cfg(target_os = "windows")]
    if notifications::windows::is_com_embedding_launch() {
        run_windows_com_embedding_activation();
        return;
    }

    #[cfg(target_os = "windows")]
    let Some(win_single_instance) =
        platform::WindowsSingleInstanceGuard::try_acquire_or_signal_existing()
    else {
        return;
    };

    #[cfg_attr(not(target_os = "windows"), allow(unused_mut))]
    let mut builder = tauri::Builder::default().manage(AppState::default());
    #[cfg(target_os = "windows")]
    {
        builder = builder.manage(win_single_instance);
    }

    let app = builder
        .setup(|app| {
            #[cfg(target_os = "windows")]
            app.state::<platform::WindowsSingleInstanceGuard>()
                .start_wakeup_listener(app.handle().clone());

            // Register tray first so users can inspect recovery state or quit even if storage is locked.
            platform::tray::init(app.handle())?;

            let app_local_data_dir = app.path().app_local_data_dir()?;
            let legacy_roaming_dir = app
                .path()
                .app_data_dir()
                .ok()
                .filter(|roaming| roaming != &app_local_data_dir);
            let app_identifier = app.config().identifier.clone();
            let promise_service = services::PromiseService::for_vault_dirs(
                &app_local_data_dir,
                legacy_roaming_dir,
                &app_identifier,
            );
            app.manage(promise_service.clone());

            // Initialize native notification adapter and register Rust action handler BEFORE any
            // notification can be shown, operating cleanly even while the WebView is destroyed.
            let notification_backend =
                notifications::create_platform_notification_backend(&app_identifier);
            let reminder_engine =
                reminders::ReminderEngine::new(promise_service.clone(), notification_backend);

            let app_for_sync = app.handle().clone();
            reminder_engine.set_ui_sync_hook(std::sync::Arc::new(move || {
                if app_for_sync
                    .get_webview_window(window_manager::MAIN_WINDOW_LABEL)
                    .is_some()
                {
                    let _ = app_for_sync.emit("ora://promises-updated", ());
                }
            }));
            reminder_engine.start();
            app.manage(reminder_engine);

            let sync_engine = sync::SyncEngine::start(
                promise_service.clone(),
                sync::SyncEngineConfig::from_env(),
            );
            let app_for_sync_promises = app.handle().clone();
            let app_for_sync_status = app.handle().clone();
            sync_engine.set_ui_hooks(
                std::sync::Arc::new(move || {
                    if app_for_sync_promises
                        .get_webview_window(window_manager::MAIN_WINDOW_LABEL)
                        .is_some()
                    {
                        let _ = app_for_sync_promises.emit("ora://promises-updated", ());
                    }
                }),
                std::sync::Arc::new(move || {
                    if app_for_sync_status
                        .get_webview_window(window_manager::MAIN_WINDOW_LABEL)
                        .is_some()
                    {
                        let _ = app_for_sync_status.emit("ora://sync-updated", ());
                    }
                }),
            );
            app.manage(sync_engine.clone());

            let sync_engine_for_boot = sync_engine;
            tauri::async_runtime::spawn_blocking(move || {
                let status = promise_service.initialize_blocking();
                if status.ready {
                    sync_engine_for_boot.ensure_discovery_started();
                    sync_engine_for_boot.request_background_sync();
                } else {
                    let code = status.error_code.as_deref().unwrap_or("unknown");
                    eprintln!("[ora] encrypted storage unavailable at startup (code={code})");
                }
            });

            let shortcut_service = shortcuts::ShortcutService::for_app(app.handle());
            app.manage(shortcut_service.clone());
            let _ = shortcut_service.register_if_inactive();

            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            commands::get_app_meta,
            commands::hide_panel,
            commands::take_panel_intent,
            commands::get_shortcut_status,
            commands::retry_shortcut_registration,
            commands::configure_shortcut_in_portal,
            commands::get_storage_status,
            commands::retry_storage_unlock,
            commands::get_notification_status,
            commands::create_promise,
            commands::capture_quick_promise,
            commands::list_promises,
            commands::get_promise,
            commands::update_promise,
            commands::complete_promise,
            commands::cancel_promise,
            commands::delete_promise,
            commands::pick_whatsapp_file,
            commands::pick_eml_folder,
            commands::import_whatsapp_preview,
            commands::import_eml_folder_preview,
            commands::commit_import_review,
            commands::get_sync_status,
            commands::rename_local_device,
            commands::rename_paired_device,
            commands::revoke_paired_device,
            commands::start_pairing,
            commands::join_pairing,
            commands::approve_pairing,
            commands::reject_pairing,
            commands::cancel_pairing,
            commands::sync_now,
            commands::list_sync_conflicts,
            commands::resolve_sync_conflict,
        ])
        .on_window_event(|window, event| {
            if window.label() != window_manager::MAIN_WINDOW_LABEL {
                return;
            }
            if let WindowEvent::CloseRequested { api, .. } = event {
                let app_handle = window.app_handle();
                let state = app_handle.state::<AppState>();
                state
                    .window_manager()
                    .handle_close_requested(app_handle, api);
            }
        })
        .build(tauri::generate_context!())
        .expect("failed to build Ora Tauri application");

    app.run(|app_handle, event| match event {
        RunEvent::WindowEvent {
            ref label,
            event: WindowEvent::Destroyed,
            ..
        } if label == window_manager::MAIN_WINDOW_LABEL => {
            let state = app_handle.state::<AppState>();
            state.window_manager().handle_window_destroyed(app_handle);
        }
        RunEvent::ExitRequested { api, .. } => {
            let state = app_handle.state::<AppState>();
            if !state.should_exit() {
                api.prevent_exit();
            }
        }
        RunEvent::Exit => {
            #[cfg(target_os = "windows")]
            if let Some(single_instance) =
                app_handle.try_state::<platform::WindowsSingleInstanceGuard>()
            {
                single_instance.shutdown();
            }
            if let Some(sync_engine) = app_handle.try_state::<sync::SyncEngine>() {
                sync_engine.shutdown();
            }
            if let Some(reminder_engine) = app_handle.try_state::<reminders::ReminderEngine>() {
                reminder_engine.shutdown();
            }
            if let Some(shortcut_service) = app_handle.try_state::<shortcuts::ShortcutService>() {
                shortcut_service.shutdown();
            }
            if let Some(promise_service) = app_handle.try_state::<services::PromiseService>() {
                promise_service.shutdown();
            }
        }
        _ => {}
    });
}

#[cfg(test)]
mod tests {
    use super::AppState;

    #[test]
    fn exit_guard_defaults_to_false_and_transitions_on_request() {
        let state = AppState::default();
        assert!(!state.should_exit());
        state.request_exit();
        assert!(state.should_exit());
    }
}
