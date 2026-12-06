use std::cell::RefCell;
use std::sync::{Arc, Mutex, Once, mpsc};
use std::thread::ThreadId;

use global_hotkey::hotkey::HotKey;
use global_hotkey::{GlobalHotKeyEvent, GlobalHotKeyManager, HotKeyState};
use tauri::{AppHandle, Runtime};

use super::{
    BackendBindingHandle, BackendSignal, BackendStartupFailure, ShortcutBackend,
    ShortcutStatusKind, normalize_trigger_description,
};

struct ActiveWindowsBinding {
    hotkey_id: u32,
    on_signal: Arc<dyn Fn(BackendSignal) + Send + Sync>,
}

static INSTALL_EVENT_HANDLER: Once = Once::new();
static ACTIVE_BINDING: Mutex<Option<ActiveWindowsBinding>> = Mutex::new(None);

thread_local! {
    static UI_HOTKEY_MANAGER: RefCell<Option<GlobalHotKeyManager>> = const { RefCell::new(None) };
}

pub fn create_windows_backend<R: Runtime>(app: AppHandle<R>) -> Arc<dyn ShortcutBackend> {
    Arc::new(WindowsShortcutBackend {
        app,
        ui_thread_id: std::thread::current().id(),
    })
}

/// Windows system-wide hotkey backend using native Win32 `RegisterHotKey` (`global-hotkey`)
/// bound on the main Win32 message-pump thread without background polling.
struct WindowsShortcutBackend<R: Runtime> {
    app: AppHandle<R>,
    ui_thread_id: ThreadId,
}

impl<R: Runtime> ShortcutBackend for WindowsShortcutBackend<R> {
    fn platform_label(&self) -> &'static str {
        "windows"
    }

    fn backend_name(&self) -> &'static str {
        "Windows RegisterHotKey"
    }

    fn start_registration(
        &self,
        preferred_shortcut: &str,
        on_signal: Arc<dyn Fn(BackendSignal) + Send + Sync>,
    ) -> Result<Box<dyn BackendBindingHandle>, BackendStartupFailure> {
        let hotkey: HotKey = preferred_shortcut.parse().map_err(|_| {
            BackendStartupFailure::with_message(
                ShortcutStatusKind::RegistrationFailed,
                "windows_invalid_hotkey",
                "Configured Quick Capture shortcut is not valid on Windows.",
            )
        })?;

        install_process_handler_once();

        {
            let mut active = ACTIVE_BINDING
                .lock()
                .expect("windows active binding lock poisoned");
            *active = Some(ActiveWindowsBinding {
                hotkey_id: hotkey.id(),
                on_signal: Arc::clone(&on_signal),
            });
        }

        let reg_res = run_on_ui_thread(&self.app, self.ui_thread_id, move || {
            UI_HOTKEY_MANAGER.with(|cell| {
                let mut guard = cell.borrow_mut();
                if guard.is_none() {
                    *guard = Some(GlobalHotKeyManager::new()?);
                }
                let manager = guard
                    .as_ref()
                    .expect("GlobalHotKeyManager initialized cleanly");
                manager.register(hotkey)
            })
        });

        match reg_res {
            Ok(Ok(())) => {
                let display_trigger = normalize_trigger_description(preferred_shortcut)
                    .unwrap_or_else(|| preferred_shortcut.to_owned());

                on_signal(BackendSignal::StatusUpdate {
                    kind: ShortcutStatusKind::Active,
                    active_trigger: Some(display_trigger),
                    portal_action_id: None,
                    can_configure_in_portal: false,
                    user_message: None,
                });

                Ok(Box::new(WindowsHandle {
                    app: self.app.clone(),
                    ui_thread_id: self.ui_thread_id,
                    hotkey,
                }))
            }
            Ok(Err(err)) => {
                *ACTIVE_BINDING
                    .lock()
                    .expect("windows active binding lock poisoned") = None;
                Err(classify_global_hotkey_error(&err))
            }
            Err(_) => {
                *ACTIVE_BINDING
                    .lock()
                    .expect("windows active binding lock poisoned") = None;
                Err(BackendStartupFailure::new(
                    ShortcutStatusKind::RegistrationFailed,
                    "windows_ui_dispatch_failed",
                ))
            }
        }
    }
}

struct WindowsHandle<R: Runtime> {
    app: AppHandle<R>,
    ui_thread_id: ThreadId,
    hotkey: HotKey,
}

impl<R: Runtime> BackendBindingHandle for WindowsHandle<R> {
    fn shutdown(&self) {
        {
            let mut active = ACTIVE_BINDING
                .lock()
                .expect("windows active binding lock poisoned");
            if active
                .as_ref()
                .is_some_and(|entry| entry.hotkey_id == self.hotkey.id())
            {
                *active = None;
            }
        }

        let hotkey = self.hotkey;
        let _ = run_on_ui_thread(&self.app, self.ui_thread_id, move || {
            UI_HOTKEY_MANAGER.with(|cell| {
                let mut guard = cell.borrow_mut();
                if let Some(manager) = guard.as_ref() {
                    let _ = manager.unregister(hotkey);
                }
                *guard = None;
            });
        });
    }
}

fn install_process_handler_once() {
    INSTALL_EVENT_HANDLER.call_once(|| {
        GlobalHotKeyEvent::set_event_handler(Some(move |event: GlobalHotKeyEvent| {
            if event.state != HotKeyState::Pressed {
                return;
            }
            let callback = {
                let guard = ACTIVE_BINDING
                    .lock()
                    .expect("windows active binding lock poisoned");
                guard.as_ref().and_then(|active| {
                    if active.hotkey_id == event.id {
                        Some(Arc::clone(&active.on_signal))
                    } else {
                        None
                    }
                })
            };
            if let Some(cb) = callback {
                cb(BackendSignal::Activated);
            }
        }));
    });
}

fn run_on_ui_thread<R, F, T>(app: &AppHandle<R>, ui_thread_id: ThreadId, task: F) -> Result<T, ()>
where
    R: Runtime,
    F: FnOnce() -> T + Send + 'static,
    T: Send + 'static,
{
    if std::thread::current().id() == ui_thread_id {
        return Ok(task());
    }

    let (tx, rx) = mpsc::sync_channel::<T>(1);
    app.run_on_main_thread(move || {
        let result = task();
        let _ = tx.send(result);
    })
    .map_err(|_| ())?;

    rx.recv().map_err(|_| ())
}

fn classify_global_hotkey_error(err: &global_hotkey::Error) -> BackendStartupFailure {
    match err {
        global_hotkey::Error::AlreadyRegistered(_) => BackendStartupFailure::new(
            ShortcutStatusKind::AlreadyInUse,
            "windows_hotkey_already_registered",
        ),
        global_hotkey::Error::HotKeyParseError(_) => BackendStartupFailure::new(
            ShortcutStatusKind::RegistrationFailed,
            "windows_hotkey_parse_error",
        ),
        global_hotkey::Error::OsError(_)
        | global_hotkey::Error::FailedToRegister(_)
        | global_hotkey::Error::FailedToUnRegister(_)
        | global_hotkey::Error::FailedToWatchMediaKeyEvent => BackendStartupFailure::new(
            ShortcutStatusKind::RegistrationFailed,
            "windows_register_hotkey_failed",
        ),
        _ => BackendStartupFailure::new(
            ShortcutStatusKind::RegistrationFailed,
            "windows_hotkey_error",
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use global_hotkey::hotkey::{Code, Modifiers};

    #[test]
    fn parses_ctrl_shift_space_for_windows_register_hotkey() {
        let parsed: HotKey = "Ctrl+Shift+Space"
            .parse()
            .expect("Ctrl+Shift+Space must parse cleanly on Windows");
        assert_eq!(parsed.mods, Modifiers::CONTROL | Modifiers::SHIFT);
        assert_eq!(parsed.key, Code::Space);
    }

    #[test]
    fn maps_already_registered_to_already_in_use() {
        let hotkey: HotKey = "Ctrl+Shift+Space".parse().unwrap();
        let err = global_hotkey::Error::AlreadyRegistered(hotkey);
        let mapped = classify_global_hotkey_error(&err);
        assert_eq!(mapped.kind, ShortcutStatusKind::AlreadyInUse);
    }
}
