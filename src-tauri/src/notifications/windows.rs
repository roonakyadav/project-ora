use std::env;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use windows::Data::Xml::Dom::XmlDocument;
use windows::Foundation::TypedEventHandler;
use windows::UI::Notifications::{ToastNotification, ToastNotificationManager};
use windows::Win32::Foundation::{E_NOINTERFACE, LPARAM, WPARAM};
use windows::Win32::System::Com::StructuredStorage::{InitPropVariantFromCLSID, PropVariantClear};
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, CLSCTX_LOCAL_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance,
    CoInitializeEx, CoRegisterClassObject, CoRevokeClassObject, CoTaskMemFree, CoUninitialize,
    IClassFactory, IClassFactory_Impl, IPersistFile, REGCLS_MULTIPLEUSE, STGM_READWRITE,
};
use windows::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, KEY_SET_VALUE, REG_OPTION_NON_VOLATILE, REG_SZ, RegCloseKey,
    RegCreateKeyExW, RegSetValueExW,
};
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::Notifications::{
    INotificationActivationCallback, INotificationActivationCallback_Impl,
    NOTIFICATION_USER_INPUT_DATA,
};
use windows::Win32::UI::Shell::PropertiesSystem::IPropertyStore;
use windows::Win32::UI::Shell::{
    FOLDERID_Desktop, FOLDERID_Programs, IShellLinkW, KF_FLAG_DEFAULT, SHGetKnownFolderPath,
    SetCurrentProcessExplicitAppUserModelID, ShellLink,
};
use windows::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, GetMessageW, MSG, PostThreadMessageW, TranslateMessage, WM_QUIT,
};
use windows::core::{BOOL, GUID, HSTRING, IInspectable, Interface, PCWSTR, Ref, h, implement};

use crate::domain::NotificationCapabilityStatus;

use super::{
    ActionCallbackSlot, NotificationActionCallback, NotificationActionEvent, NotificationBackend,
    NotificationDeliveryError, NotificationDeliveryReceipt, NotificationRequest,
    decode_action_payload, encode_action_payload,
};

/// Stable COM LocalServer CLSID for Ora's Windows 10/11 Toast & Action Center callbacks.
pub const ORA_TOAST_ACTIVATOR_CLSID: GUID = GUID::from_u128(0xb5f8d34a_1e3b_4a6d_9c28_7e4a6f1092b1);
pub const ORA_TOAST_ACTIVATOR_CLSID_STR: &str = "{B5F8D34A-1E3B-4A6D-9C28-7E4A6F1092B1}";
const POWERSHELL_DEV_APP_ID: &str =
    "{1AC14E77-02E7-4E5D-B744-2EB1AE5198B7}\\WindowsPowerShell\\v1.0\\powershell.exe";
const TOAST_GROUP: &str = "ora-due";
const HEADLESS_COM_MAX_WAIT: Duration = Duration::from_secs(8);
const HEADLESS_COM_POST_ACTION_GRACE: Duration = Duration::from_millis(250);

struct ComServerState {
    thread_id: Arc<AtomicU32>,
    thread: Mutex<Option<JoinHandle<()>>>,
}

impl Default for ComServerState {
    fn default() -> Self {
        Self {
            thread_id: Arc::new(AtomicU32::new(0)),
            thread: Mutex::new(None),
        }
    }
}

/// Native Windows 10/11 WinRT + COM notification backend supporting `Scenario="reminder"`
/// toasts with background `Done` / `Snooze 1 hour` actions across both live banners and
/// Windows Action Center.
pub struct WindowsNotificationBackend {
    app_identifier: String,
    callbacks: Arc<ActionCallbackSlot>,
    com_server: ComServerState,
    last_error: Mutex<Option<String>>,
    installed_mode: bool,
    shutdown: AtomicBool,
}

impl WindowsNotificationBackend {
    pub fn new(app_identifier: impl Into<String>) -> Self {
        let app_identifier = app_identifier.into();
        let installed_mode = !is_current_exe_dev_target();

        unsafe {
            let _ = SetCurrentProcessExplicitAppUserModelID(&HSTRING::from(&app_identifier));
        }

        if installed_mode {
            let _ = register_installed_com_and_shortcut(&app_identifier);
        }

        let backend = Self {
            app_identifier,
            callbacks: Arc::new(ActionCallbackSlot::default()),
            com_server: ComServerState::default(),
            last_error: Mutex::new(None),
            installed_mode,
            shutdown: AtomicBool::new(false),
        };
        backend.start_com_activator_thread();
        backend
    }

    fn effective_toast_aumid(&self) -> HSTRING {
        if self.installed_mode {
            HSTRING::from(&self.app_identifier)
        } else {
            HSTRING::from(POWERSHELL_DEV_APP_ID)
        }
    }

    fn expected_aumid_str(&self) -> &str {
        if self.installed_mode {
            &self.app_identifier
        } else {
            POWERSHELL_DEV_APP_ID
        }
    }

    fn start_com_activator_thread(&self) {
        let callbacks = Arc::clone(&self.callbacks);
        let thread_id_slot = Arc::clone(&self.com_server.thread_id);
        let expected_aumid = self.expected_aumid_str().to_owned();
        let handle = thread::Builder::new()
            .name("ora-win-toast-com".to_owned())
            .spawn(move || unsafe {
                let hr = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
                if hr.is_err() {
                    return;
                }

                let tid = GetCurrentThreadId();
                thread_id_slot.store(tid, Ordering::Release);

                let factory: IClassFactory = NotificationActivatorFactory {
                    callbacks,
                    expected_aumid,
                    completion: None,
                }
                .into();
                let cookie = CoRegisterClassObject(
                    &ORA_TOAST_ACTIVATOR_CLSID,
                    &factory,
                    CLSCTX_LOCAL_SERVER,
                    REGCLS_MULTIPLEUSE,
                );

                if let Ok(cookie) = cookie {
                    let mut msg = MSG::default();
                    while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
                        let _ = TranslateMessage(&msg);
                        DispatchMessageW(&msg);
                    }
                    let _ = CoRevokeClassObject(cookie);
                }

                CoUninitialize();
            })
            .ok();

        if let Some(h) = handle
            && let Ok(mut guard) = self.com_server.thread.lock()
        {
            *guard = Some(h);
        }
    }
}

impl NotificationBackend for WindowsNotificationBackend {
    fn capabilities(&self) -> NotificationCapabilityStatus {
        let last_err = self.last_error.lock().ok().and_then(|g| g.clone());
        let notifier_ok =
            ToastNotificationManager::CreateToastNotifierWithId(&self.effective_toast_aumid())
                .is_ok();

        NotificationCapabilityStatus {
            backend: if self.installed_mode {
                "windows-winrt-com-installed".to_owned()
            } else {
                "windows-winrt-dev-fallback".to_owned()
            },
            available: notifier_ok,
            actions_supported: notifier_ok,
            message: if !notifier_ok {
                "Windows ToastNotifier initialization failed.".to_owned()
            } else if self.installed_mode {
                "Active (Windows WinRT Toast + COM Action Center Done / Snooze 1 hour)".to_owned()
            } else {
                "Development binary active using PowerShell AUMID fallback; full Ora Start Menu identity & Action Center COM activation require the NSIS-installed build."
                    .to_owned()
            },
            last_error: last_err,
        }
    }

    fn send(
        &self,
        request: &NotificationRequest,
    ) -> Result<NotificationDeliveryReceipt, NotificationDeliveryError> {
        if self.shutdown.load(Ordering::Acquire) {
            return Err(NotificationDeliveryError::ServerUnavailable(
                "backend_shutting_down".to_owned(),
            ));
        }

        let tag = compact_toast_tag(&request.promise_id);
        let xml_doc = build_toast_xml(request).map_err(|_| {
            NotificationDeliveryError::DeliveryFailed("winrt_toast_xml_failed".to_owned())
        })?;

        let toast = ToastNotification::CreateToastNotification(&xml_doc).map_err(|_| {
            NotificationDeliveryError::DeliveryFailed("winrt_toast_create_failed".to_owned())
        })?;

        let tag_h = HSTRING::from(&tag);
        let group_h = HSTRING::from(TOAST_GROUP);
        let _ = toast.SetTag(&tag_h);
        let _ = toast.SetGroup(&group_h);

        let callbacks_act = Arc::clone(&self.callbacks);
        let aumid_for_dismiss = self.effective_toast_aumid();
        let tag_for_dismiss = tag.clone();
        let activated_handler: TypedEventHandler<ToastNotification, IInspectable> =
            TypedEventHandler::new(move |_, insp: Ref<'_, IInspectable>| {
                if let Some(insp) = insp.as_ref()
                    && let Ok(args) =
                        insp.cast::<windows::UI::Notifications::ToastActivatedEventArgs>()
                    && let Ok(raw_args) = args.Arguments()
                    && let Some((action, promise_id, token)) =
                        decode_action_payload(&raw_args.to_string_lossy())
                {
                    callbacks_act.emit(NotificationActionEvent {
                        promise_id,
                        delivery_token: token,
                        action,
                        os_notification_id: Some(tag_for_dismiss.clone()),
                    });
                    remove_history_tag(&aumid_for_dismiss, &tag_for_dismiss);
                }
                Ok(())
            });
        let _ = toast.Activated(&activated_handler);

        let aumid = self.effective_toast_aumid();
        let notifier =
            ToastNotificationManager::CreateToastNotifierWithId(&aumid).map_err(|err| {
                let code = format!("winrt_notifier_hresult_{:#x}", err.code().0 as u32);
                if let Ok(mut g) = self.last_error.lock() {
                    *g = Some(code.clone());
                }
                NotificationDeliveryError::ServerUnavailable(code)
            })?;

        notifier.Show(&toast).map_err(|err| {
            let code = format!("winrt_show_hresult_{:#x}", err.code().0 as u32);
            if let Ok(mut g) = self.last_error.lock() {
                *g = Some(code.clone());
            }
            NotificationDeliveryError::DeliveryFailed(code)
        })?;

        if let Ok(mut g) = self.last_error.lock() {
            *g = None;
        }

        Ok(NotificationDeliveryReceipt {
            os_notification_id: tag,
        })
    }

    fn dismiss(&self, os_notification_id: &str) {
        let tag = os_notification_id.trim();
        if tag.is_empty() {
            return;
        }
        remove_history_tag(&self.effective_toast_aumid(), tag);
    }

    fn register_action_handler(&self, handler: NotificationActionCallback) {
        self.callbacks.set(handler);
    }

    fn shutdown(&self) {
        self.shutdown.store(true, Ordering::Release);
        let tid = self.com_server.thread_id.load(Ordering::Acquire);
        if tid != 0 {
            unsafe {
                let _ = PostThreadMessageW(tid, WM_QUIT, WPARAM(0), LPARAM(0));
            }
        }
        if let Ok(mut guard) = self.com_server.thread.lock()
            && let Some(handle) = guard.take()
        {
            let _ = handle.join();
        }
    }
}

/// Checks if the process was launched headless by Windows COM LocalServer activation (`-Embedding`).
pub fn is_com_embedding_launch() -> bool {
    env::args()
        .any(|arg| arg.eq_ignore_ascii_case("-Embedding") || arg.eq_ignore_ascii_case("/Embedding"))
}

/// Runs headless COM activation when Windows spawns `ora-tray.exe -Embedding` from Action Center
/// while no tray instance is open, handling the action directly via encrypted SQLCipher storage.
pub fn run_headless_com_activator_mode(
    app_identifier: &str,
    handler: impl Fn(NotificationActionEvent) + Send + Sync + 'static,
) {
    let callbacks = Arc::new(ActionCallbackSlot::default());
    let completion = Arc::new((Mutex::new(false), Condvar::new()));
    let user_handler = Arc::new(handler);

    callbacks.set(Arc::new(move |ev| {
        user_handler(ev);
    }));

    unsafe {
        if CoInitializeEx(None, COINIT_APARTMENTTHREADED).is_err() {
            return;
        }
        let sta_tid = GetCurrentThreadId();
        let factory: IClassFactory = NotificationActivatorFactory {
            callbacks,
            expected_aumid: app_identifier.to_owned(),
            completion: Some(Arc::clone(&completion)),
        }
        .into();

        if let Ok(cookie) = CoRegisterClassObject(
            &ORA_TOAST_ACTIVATOR_CLSID,
            &factory,
            CLSCTX_LOCAL_SERVER,
            REGCLS_MULTIPLEUSE,
        ) {
            let watchdog_pair = Arc::clone(&completion);
            let watchdog = thread::Builder::new()
                .name("ora-win-com-watchdog".to_owned())
                .spawn(move || {
                    let (lock, cvar) = &*watchdog_pair;
                    let deadline = Instant::now() + HEADLESS_COM_MAX_WAIT;
                    let mut activated = lock
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    while !*activated {
                        let Some(rem) = deadline.checked_duration_since(Instant::now()) else {
                            break;
                        };
                        let (next, wait_res) = cvar
                            .wait_timeout(activated, rem)
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        activated = next;
                        if wait_res.timed_out() {
                            break;
                        }
                    }
                    let was_activated = *activated;
                    drop(activated);

                    if was_activated {
                        // Brief grace allows rapid back-to-back Action Center activations before exit.
                        thread::sleep(HEADLESS_COM_POST_ACTION_GRACE);
                    }
                    let _ = PostThreadMessageW(sta_tid, WM_QUIT, WPARAM(0), LPARAM(0));
                })
                .ok();

            let mut msg = MSG::default();
            while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }

            if let Some(handle) = watchdog {
                let (lock, cvar) = &*completion;
                *lock
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner) = true;
                cvar.notify_all();
                let _ = handle.join();
            }

            let _ = CoRevokeClassObject(cookie);
        }
        CoUninitialize();
    }
}

#[implement(IClassFactory)]
struct NotificationActivatorFactory {
    callbacks: Arc<ActionCallbackSlot>,
    expected_aumid: String,
    completion: Option<Arc<(Mutex<bool>, Condvar)>>,
}

impl IClassFactory_Impl for NotificationActivatorFactory_Impl {
    fn CreateInstance(
        &self,
        punkouter: Ref<windows::core::IUnknown>,
        riid: *const GUID,
        ppvobject: *mut *mut core::ffi::c_void,
    ) -> windows::core::Result<()> {
        if punkouter.is_some() {
            return Err(windows::core::Error::from(E_NOINTERFACE));
        }
        let activator: INotificationActivationCallback = NotificationActivator {
            callbacks: Arc::clone(&self.callbacks),
            expected_aumid: self.expected_aumid.clone(),
            completion: self.completion.clone(),
        }
        .into();
        unsafe { activator.query(riid, ppvobject).ok() }
    }

    fn LockServer(&self, _flock: BOOL) -> windows::core::Result<()> {
        Ok(())
    }
}

#[implement(INotificationActivationCallback)]
struct NotificationActivator {
    callbacks: Arc<ActionCallbackSlot>,
    expected_aumid: String,
    completion: Option<Arc<(Mutex<bool>, Condvar)>>,
}

impl INotificationActivationCallback_Impl for NotificationActivator_Impl {
    fn Activate(
        &self,
        appusermodelid: &PCWSTR,
        invokedargs: &PCWSTR,
        _data: *const NOTIFICATION_USER_INPUT_DATA,
        _count: u32,
    ) -> windows::core::Result<()> {
        let raw_args = unsafe { invokedargs.to_string().unwrap_or_default() };
        let aumid_raw = unsafe { appusermodelid.to_string().unwrap_or_default() };

        if is_aumid_authorized(&aumid_raw, &self.expected_aumid)
            && let Some((action, promise_id, token)) = decode_action_payload(&raw_args)
        {
            let tag = compact_toast_tag(&promise_id);
            self.callbacks.emit(NotificationActionEvent {
                promise_id,
                delivery_token: token,
                action,
                os_notification_id: Some(tag.clone()),
            });
            let dismiss_aumid = if !aumid_raw.trim().is_empty() {
                aumid_raw.trim()
            } else {
                &self.expected_aumid
            };
            remove_history_tag(&HSTRING::from(dismiss_aumid), &tag);
        }

        if let Some(ref completion) = self.completion {
            let (lock, cvar) = &**completion;
            *lock
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = true;
            cvar.notify_all();
        }
        Ok(())
    }
}

fn is_aumid_authorized(incoming_aumid: &str, expected_aumid: &str) -> bool {
    let incoming = incoming_aumid.trim();
    if incoming.is_empty() {
        return true;
    }
    incoming.eq_ignore_ascii_case(expected_aumid.trim())
        || incoming.eq_ignore_ascii_case(POWERSHELL_DEV_APP_ID)
}

fn compact_toast_tag(promise_id: &str) -> String {
    let hex_only: String = promise_id
        .chars()
        .filter(|c| c.is_ascii_hexdigit())
        .take(16)
        .collect();
    if hex_only.is_empty() {
        "ora-reminder".to_owned()
    } else {
        hex_only
    }
}

fn build_toast_xml(request: &NotificationRequest) -> windows::core::Result<XmlDocument> {
    let xml_doc = XmlDocument::new()?;
    let toast = xml_doc.CreateElement(h!("toast"))?;
    toast.SetAttribute(h!("scenario"), h!("reminder"))?;
    toast.SetAttribute(
        h!("launch"),
        &HSTRING::from(format!("ora:v1:tap:{}", request.promise_id)),
    )?;

    let visual = xml_doc.CreateElement(h!("visual"))?;
    let binding = xml_doc.CreateElement(h!("binding"))?;
    binding.SetAttribute(h!("template"), h!("ToastGeneric"))?;

    let text1 = xml_doc.CreateElement(h!("text"))?;
    text1.SetAttribute(h!("id"), h!("1"))?;
    text1.SetInnerText(&HSTRING::from(&request.title))?;
    binding.AppendChild(&text1)?;

    let text2 = xml_doc.CreateElement(h!("text"))?;
    text2.SetAttribute(h!("id"), h!("2"))?;
    text2.SetInnerText(&HSTRING::from(&request.body))?;
    binding.AppendChild(&text2)?;

    visual.AppendChild(&binding)?;
    toast.AppendChild(&visual)?;

    let actions = xml_doc.CreateElement(h!("actions"))?;

    let done_action = xml_doc.CreateElement(h!("action"))?;
    done_action.SetAttribute(h!("content"), h!("Done"))?;
    done_action.SetAttribute(h!("activationType"), h!("background"))?;
    done_action.SetAttribute(
        h!("arguments"),
        &HSTRING::from(encode_action_payload(
            crate::domain::NotificationActionKind::Done,
            &request.promise_id,
            &request.delivery_token,
        )),
    )?;
    actions.AppendChild(&done_action)?;

    let snooze_action = xml_doc.CreateElement(h!("action"))?;
    snooze_action.SetAttribute(h!("content"), h!("Snooze 1 hour"))?;
    snooze_action.SetAttribute(h!("activationType"), h!("background"))?;
    snooze_action.SetAttribute(
        h!("arguments"),
        &HSTRING::from(encode_action_payload(
            crate::domain::NotificationActionKind::SnoozeOneHour,
            &request.promise_id,
            &request.delivery_token,
        )),
    )?;
    actions.AppendChild(&snooze_action)?;

    toast.AppendChild(&actions)?;
    xml_doc.AppendChild(&toast)?;
    Ok(xml_doc)
}

fn remove_history_tag(aumid: &HSTRING, tag: &str) {
    if let Ok(history) = ToastNotificationManager::History() {
        let _ =
            history.RemoveGroupedTagWithId(&HSTRING::from(tag), &HSTRING::from(TOAST_GROUP), aumid);
    }
}

fn is_current_exe_dev_target() -> bool {
    let Ok(exe) = env::current_exe() else {
        return true;
    };
    is_dev_target_exe_path(&exe)
}

fn is_dev_target_exe_path(exe_path: &Path) -> bool {
    let Some(dir) = exe_path.parent() else {
        return true;
    };
    let s = dir.to_string_lossy().to_ascii_lowercase();
    s.contains("\\target\\") || s.ends_with("\\target")
}

fn register_installed_com_and_shortcut(app_identifier: &str) -> windows::core::Result<()> {
    let exe = env::current_exe().ok();
    if let Some(ref exe_path) = exe {
        register_hkcu_com_and_aumid(app_identifier, exe_path)?;
    }
    stamp_ora_shortcuts_activator_clsid(exe.as_deref());
    Ok(())
}

fn register_hkcu_com_and_aumid(app_identifier: &str, exe_path: &Path) -> windows::core::Result<()> {
    let clsid_key = format!("Software\\Classes\\CLSID\\{ORA_TOAST_ACTIVATOR_CLSID_STR}");
    set_hkcu_reg_sz(&clsid_key, None, "Ora Notification Activator")?;

    let local_server_key = format!("{clsid_key}\\LocalServer32");
    let cmd_value = format!("\"{}\" -Embedding", exe_path.display());
    set_hkcu_reg_sz(&local_server_key, None, &cmd_value)?;

    let aumid_key = format!("Software\\Classes\\AppUserModelId\\{app_identifier}");
    set_hkcu_reg_sz(&aumid_key, Some("DisplayName"), "Ora")?;
    set_hkcu_reg_sz(
        &aumid_key,
        Some("CustomActivator"),
        ORA_TOAST_ACTIVATOR_CLSID_STR,
    )?;
    let icon_uri = exe_path.display().to_string();
    set_hkcu_reg_sz(&aumid_key, Some("IconUri"), &icon_uri)?;
    Ok(())
}

fn set_hkcu_reg_sz(
    subkey: &str,
    value_name: Option<&str>,
    data: &str,
) -> windows::core::Result<()> {
    let mut hkey = HKEY::default();
    let status = unsafe {
        RegCreateKeyExW(
            HKEY_CURRENT_USER,
            &HSTRING::from(subkey),
            None,
            PCWSTR::null(),
            REG_OPTION_NON_VOLATILE,
            KEY_SET_VALUE,
            None,
            &mut hkey,
            None,
        )
    };
    if status.is_err() {
        return Err(windows::core::Error::from(status));
    }

    let wide_data: Vec<u16> = data.encode_utf16().chain(std::iter::once(0)).collect();
    let byte_len = wide_data.len().saturating_mul(2);
    let bytes = unsafe { std::slice::from_raw_parts(wide_data.as_ptr().cast::<u8>(), byte_len) };

    let value_h = value_name.map(HSTRING::from);
    let set_status = unsafe {
        match value_h.as_ref() {
            Some(name) => RegSetValueExW(hkey, name, None, REG_SZ, Some(bytes)),
            None => RegSetValueExW(hkey, PCWSTR::null(), None, REG_SZ, Some(bytes)),
        }
    };
    unsafe {
        let _ = RegCloseKey(hkey);
    }
    if set_status.is_err() {
        return Err(windows::core::Error::from(set_status));
    }
    Ok(())
}

fn known_folder_path(folder_id: &GUID) -> Option<PathBuf> {
    let raw = unsafe { SHGetKnownFolderPath(folder_id, KF_FLAG_DEFAULT, None) }.ok()?;
    let path_str = unsafe { raw.to_string().unwrap_or_default() };
    unsafe {
        CoTaskMemFree(Some(raw.as_ptr().cast()));
    }
    (!path_str.is_empty()).then(|| PathBuf::from(path_str))
}

fn stamp_ora_shortcuts_activator_clsid(expected_exe: Option<&Path>) {
    let mut candidates = Vec::new();
    if let Some(programs_dir) = known_folder_path(&FOLDERID_Programs) {
        candidates.push(programs_dir.join("Ora.lnk"));
        if let Ok(entries) = std::fs::read_dir(&programs_dir) {
            for entry in entries.flatten() {
                let p = entry.path();
                if p.is_dir() {
                    let nested = p.join("Ora.lnk");
                    if nested.is_file() {
                        candidates.push(nested);
                    }
                }
            }
        }
    }
    if let Some(desktop_dir) = known_folder_path(&FOLDERID_Desktop) {
        candidates.push(desktop_dir.join("Ora.lnk"));
    }

    for lnk in candidates {
        if lnk.is_file() {
            let _ = apply_clsid_to_shortcut(&lnk, expected_exe);
        }
    }
}

fn apply_clsid_to_shortcut(
    lnk_path: &Path,
    expected_exe: Option<&Path>,
) -> windows::core::Result<()> {
    unsafe {
        let hr = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let should_uninit = hr.is_ok();
        let res = (|| -> windows::core::Result<()> {
            let shell_link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)?;
            let persist: IPersistFile = shell_link.cast()?;
            let wide_path = HSTRING::from(lnk_path.as_os_str());
            persist.Load(&wide_path, STGM_READWRITE)?;

            if let Some(exe) = expected_exe {
                let mut target_buf = [0u16; 1024];
                if shell_link
                    .GetPath(&mut target_buf, std::ptr::null_mut(), 0)
                    .is_ok()
                {
                    let end = target_buf
                        .iter()
                        .position(|&c| c == 0)
                        .unwrap_or(target_buf.len());
                    let target = String::from_utf16_lossy(&target_buf[..end]);
                    if !target.is_empty() && !target.eq_ignore_ascii_case(&exe.to_string_lossy()) {
                        return Ok(());
                    }
                }
            }

            let prop_store: IPropertyStore = shell_link.cast()?;
            let mut prop_var = InitPropVariantFromCLSID(&ORA_TOAST_ACTIVATOR_CLSID)?;
            let set_res = prop_store.SetValue(
                &windows::Win32::Storage::EnhancedStorage::PKEY_AppUserModel_ToastActivatorCLSID,
                &prop_var,
            );
            let _ = PropVariantClear(&mut prop_var);
            set_res?;
            prop_store.Commit()?;
            persist.Save(&wide_path, true)?;
            Ok(())
        })();
        if should_uninit {
            CoUninitialize();
        }
        res
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::NotificationActionKind;

    #[test]
    fn com_aumid_authorization_allows_expected_and_rejects_foreign() {
        assert!(is_aumid_authorized(
            "ai.projectora.oratray",
            "ai.projectora.oratray"
        ));
        assert!(is_aumid_authorized(
            "AI.PROJECTORA.ORATRAY",
            "ai.projectora.oratray"
        ));
        assert!(is_aumid_authorized(
            POWERSHELL_DEV_APP_ID,
            "ai.projectora.oratray"
        ));
        assert!(!is_aumid_authorized(
            "com.malicious.otherapp",
            "ai.projectora.oratray"
        ));
    }

    #[test]
    fn dev_target_detector_identifies_cargo_target_dirs_and_installed_paths() {
        assert!(is_dev_target_exe_path(Path::new(
            "C:\\Users\\dev\\project-ora\\src-tauri\\target\\debug\\ora-tray.exe"
        )));
        assert!(is_dev_target_exe_path(Path::new(
            "C:\\Users\\dev\\project-ora\\src-tauri\\target\\x86_64-pc-windows-msvc\\release\\ora-tray.exe"
        )));
        assert!(!is_dev_target_exe_path(Path::new(
            "C:\\Users\\Alice\\AppData\\Local\\Ora\\ora-tray.exe"
        )));
    }

    #[test]
    fn toast_xml_contains_reminder_scenario_background_actions_and_escaped_text() {
        let promise_id = "0194b4d2-8e1f-7000-8000-000000000001";
        let req = NotificationRequest {
            promise_id: promise_id.to_owned(),
            delivery_token: "tok-win-xml-1".to_owned(),
            replaces_os_id: None,
            title: "Ora — Promise due".to_owned(),
            body: "Send <draft> & notes · For Yash".to_owned(),
        };

        let xml_doc = build_toast_xml(&req).expect("WinRT XmlDocument must build cleanly");
        let xml = xml_doc
            .GetXml()
            .expect("XmlDocument::GetXml")
            .to_string_lossy();

        assert!(xml.contains("scenario=\"reminder\""), "xml={xml}");
        assert!(
            xml.contains("launch=\"ora:v1:tap:0194b4d2-8e1f-7000-8000-000000000001\""),
            "xml={xml}"
        );
        assert!(xml.contains("activationType=\"background\""), "xml={xml}");
        assert!(xml.contains("content=\"Done\""), "xml={xml}");
        assert!(xml.contains("content=\"Snooze 1 hour\""), "xml={xml}");
        assert!(xml.contains("&lt;draft&gt; &amp; notes"), "xml={xml}");

        let expected_done =
            encode_action_payload(NotificationActionKind::Done, promise_id, "tok-win-xml-1");
        let expected_snooze = encode_action_payload(
            NotificationActionKind::SnoozeOneHour,
            promise_id,
            "tok-win-xml-1",
        );
        assert!(xml.contains(&expected_done), "xml={xml}");
        assert!(xml.contains(&expected_snooze), "xml={xml}");
    }

    #[test]
    fn com_activator_rejects_forged_aumid_and_tap_or_arbitrary_command_args() {
        let events = Arc::new(Mutex::new(Vec::new()));
        let events_cb = Arc::clone(&events);
        let slot = Arc::new(ActionCallbackSlot::default());
        slot.set(Arc::new(move |ev| {
            events_cb.lock().unwrap().push(ev);
        }));

        let completion = Arc::new((Mutex::new(false), Condvar::new()));
        let activator: INotificationActivationCallback = NotificationActivator {
            callbacks: slot,
            expected_aumid: "ai.projectora.oratray".to_owned(),
            completion: Some(Arc::clone(&completion)),
        }
        .into();

        // 1. Foreign AUMID must be rejected even with a syntactically valid payload.
        let valid_done = encode_action_payload(
            NotificationActionKind::Done,
            "0194b4d2-8e1f-7000-8000-000000000002",
            "tok-win-2",
        );
        unsafe {
            activator
                .Activate(
                    &HSTRING::from("com.evil.other"),
                    &HSTRING::from(&valid_done),
                    &[],
                )
                .unwrap();
        }
        assert!(events.lock().unwrap().is_empty());

        // 2. Arbitrary command / tap payloads must be ignored cleanly.
        unsafe {
            activator
                .Activate(
                    &HSTRING::from("ai.projectora.oratray"),
                    &HSTRING::from("cmd.exe /c calc.exe"),
                    &[],
                )
                .unwrap();
            activator
                .Activate(
                    &HSTRING::from("ai.projectora.oratray"),
                    &HSTRING::from("ora:v1:tap:0194b4d2-8e1f-7000-8000-000000000002"),
                    &[],
                )
                .unwrap();
        }
        assert!(events.lock().unwrap().is_empty());

        // 3. Valid Done activation emits event and triggers headless completion signal.
        unsafe {
            activator
                .Activate(
                    &HSTRING::from("ai.projectora.oratray"),
                    &HSTRING::from(&valid_done),
                    &[],
                )
                .unwrap();
        }
        let recorded = events.lock().unwrap();
        assert_eq!(recorded.len(), 1);
        assert_eq!(recorded[0].action, NotificationActionKind::Done);
        assert_eq!(recorded[0].delivery_token, "tok-win-2");
        assert!(*completion.0.lock().unwrap());
    }
}
