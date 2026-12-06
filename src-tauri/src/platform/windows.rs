use std::ffi::OsStr;
use std::fs;
use std::io;
use std::mem::size_of;
use std::os::windows::ffi::OsStrExt;
use std::path::Path;
use std::ptr::{null, null_mut};

use tauri::{PhysicalPosition, PhysicalSize, Position, Rect, Runtime, Size, WebviewWindow};
use windows_sys::Win32::Foundation::{CloseHandle, ERROR_SUCCESS, HANDLE, HLOCAL, LocalFree};
use windows_sys::Win32::Security::Authorization::{
    EXPLICIT_ACCESS_W, GetNamedSecurityInfoW, SE_FILE_OBJECT, SET_ACCESS, SetEntriesInAclW,
    SetNamedSecurityInfoW, TRUSTEE_IS_SID, TRUSTEE_IS_USER, TRUSTEE_W,
};
use windows_sys::Win32::Security::{
    ACCESS_ALLOWED_ACE, ACL, ACL_SIZE_INFORMATION, AclSizeInformation, CreateWellKnownSid,
    DACL_SECURITY_INFORMATION, EqualSid, GetAce, GetAclInformation, GetSecurityDescriptorControl,
    GetTokenInformation, NO_INHERITANCE, PROTECTED_DACL_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR,
    PSID, SE_DACL_PROTECTED, SECURITY_MAX_SID_SIZE, SUB_CONTAINERS_AND_OBJECTS_INHERIT,
    TOKEN_QUERY, TOKEN_USER, TokenUser, WinBuiltinAdministratorsSid, WinLocalSystemSid,
};
use windows_sys::Win32::Storage::FileSystem::FILE_ALL_ACCESS;
use windows_sys::Win32::System::SystemServices::ACCESS_ALLOWED_ACE_TYPE;
use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

use super::{ScreenRect, compute_clamped_panel_origin};

/// Positions the Ora panel cleanly near the Windows taskbar tray icon rect,
/// falling back to centering when tray bounds or monitor info are unavailable.
pub fn prepare_panel_window<R: Runtime>(window: &WebviewWindow<R>, tray_rect: Option<Rect>) {
    let Some(rect) = tray_rect else {
        let _ = window.center();
        return;
    };

    let Ok(monitor) = window
        .current_monitor()
        .and_then(|m| m.ok_or(tauri::Error::WindowNotFound))
        .or_else(|_| {
            window
                .primary_monitor()?
                .ok_or(tauri::Error::WindowNotFound)
        })
    else {
        let _ = window.center();
        return;
    };

    let scale = monitor.scale_factor();
    let tray_pos: PhysicalPosition<i32> = rect.position.to_physical(scale);
    let tray_size: PhysicalSize<i32> = rect.size.to_physical(scale);

    if tray_size.width <= 0 && tray_size.height <= 0 {
        let _ = window.center();
        return;
    }

    let panel_size = window
        .outer_size()
        .unwrap_or_else(|_| Size::Logical((400.0, 540.0).into()).to_physical(scale));
    let work = monitor.work_area();

    let origin = compute_clamped_panel_origin(
        ScreenRect {
            x: tray_pos.x,
            y: tray_pos.y,
            width: tray_size.width,
            height: tray_size.height,
        },
        ScreenRect {
            x: work.position.x,
            y: work.position.y,
            width: work.size.width as i32,
            height: work.size.height as i32,
        },
        panel_size.width as i32,
        panel_size.height as i32,
        (12.0 * scale).round() as i32,
    );

    let _ = window.set_position(Position::Physical(origin));
}

/// Ensures Ora's local application data directory exists and verifies/enforces a restrictive
/// NTFS DACL permitting only the current user (and optional OS SYSTEM/Administrators on dirs),
/// without modifying parent directories such as `%LOCALAPPDATA%`.
pub fn ensure_private_dir(dir: &Path) -> io::Result<()> {
    if !dir.try_exists()? {
        fs::create_dir_all(dir)?;
    }
    enforce_private_dacl(dir, true)
}

/// Inspects an encrypted database or sidecar file's NTFS security descriptor and enforces a
/// protected DACL granting full access exclusively to the current user SID when needed.
pub fn ensure_private_file(path: &Path) -> io::Result<()> {
    if !path.try_exists()? {
        return Ok(());
    }
    enforce_private_dacl(path, false)
}

/// Checks whether a Windows path currently has a protected, non-null DACL strictly matching
/// current-user-only access (used by Windows ACL security tests).
#[allow(dead_code)]
pub fn has_strict_user_only_dacl(path: &Path) -> io::Result<bool> {
    if !path.try_exists()? {
        return Ok(false);
    }
    let token_user = CurrentUserSid::query()?;
    inspect_dacl_is_restrictive(path, token_user.sid(), false)
}

struct OwnedHandle(HANDLE);

impl Drop for OwnedHandle {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }
}

struct LocalAllocPtr(HLOCAL);

impl Drop for LocalAllocPtr {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                let _ = LocalFree(self.0);
            }
        }
    }
}

struct CurrentUserSid {
    buf: Vec<u8>,
}

impl CurrentUserSid {
    fn query() -> io::Result<Self> {
        let mut token_raw: HANDLE = null_mut();
        let opened = unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token_raw) };
        if opened == 0 {
            return Err(io::Error::last_os_error());
        }
        let _token = OwnedHandle(token_raw);

        let mut needed: u32 = 0;
        unsafe {
            let _ = GetTokenInformation(token_raw, TokenUser, null_mut(), 0, &mut needed);
        }
        if needed < size_of::<TOKEN_USER>() as u32 {
            return Err(io::Error::last_os_error());
        }

        let mut buf = vec![0u8; needed as usize];
        let ok = unsafe {
            GetTokenInformation(
                token_raw,
                TokenUser,
                buf.as_mut_ptr().cast(),
                needed,
                &mut needed,
            )
        };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }

        Ok(Self { buf })
    }

    fn sid(&self) -> PSID {
        let token_user = unsafe { &*(self.buf.as_ptr().cast::<TOKEN_USER>()) };
        token_user.User.Sid
    }
}

fn to_wide_null(path: &Path) -> Vec<u16> {
    let os: &OsStr = path.as_os_str();
    os.encode_wide().chain(std::iter::once(0)).collect()
}

fn build_well_known_sid(kind: i32) -> io::Result<Vec<u8>> {
    let mut size = SECURITY_MAX_SID_SIZE;
    let mut buf = vec![0u8; size as usize];
    let ok = unsafe { CreateWellKnownSid(kind, null_mut(), buf.as_mut_ptr().cast(), &mut size) };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    buf.truncate(size as usize);
    Ok(buf)
}

fn inspect_dacl_is_restrictive(
    path: &Path,
    user_sid: PSID,
    allow_system_and_admins_on_dir: bool,
) -> io::Result<bool> {
    let wide = to_wide_null(path);
    let mut p_dacl: *mut ACL = null_mut();
    let mut p_sd: PSECURITY_DESCRIPTOR = null_mut();

    let status = unsafe {
        GetNamedSecurityInfoW(
            wide.as_ptr(),
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION,
            null_mut(),
            null_mut(),
            &mut p_dacl,
            null_mut(),
            &mut p_sd,
        )
    };
    if status != ERROR_SUCCESS {
        return Err(io::Error::from_raw_os_error(status as i32));
    }
    let _sd_guard = LocalAllocPtr(p_sd);

    // A NULL DACL grants unrestricted access to everyone.
    if p_dacl.is_null() {
        return Ok(false);
    }

    let mut control: u16 = 0;
    let mut revision: u32 = 0;
    let ctrl_ok = unsafe { GetSecurityDescriptorControl(p_sd, &mut control, &mut revision) };
    if ctrl_ok == 0 {
        return Err(io::Error::last_os_error());
    }
    let is_protected = (control & SE_DACL_PROTECTED) != 0;

    if !allow_system_and_admins_on_dir && !is_protected {
        return Ok(false);
    }

    let mut acl_size = ACL_SIZE_INFORMATION::default();
    let info_ok = unsafe {
        GetAclInformation(
            p_dacl,
            (&raw mut acl_size).cast(),
            size_of::<ACL_SIZE_INFORMATION>() as u32,
            AclSizeInformation,
        )
    };
    if info_ok == 0 {
        return Err(io::Error::last_os_error());
    }

    if acl_size.AceCount == 0 {
        return Ok(false);
    }

    let mut system_sid_buf = if allow_system_and_admins_on_dir {
        Some(build_well_known_sid(WinLocalSystemSid)?)
    } else {
        None
    };
    let mut admins_sid_buf = if allow_system_and_admins_on_dir {
        Some(build_well_known_sid(WinBuiltinAdministratorsSid)?)
    } else {
        None
    };

    for idx in 0..acl_size.AceCount {
        let mut raw_ace: *mut core::ffi::c_void = null_mut();
        let ace_ok = unsafe { GetAce(p_dacl, idx, &mut raw_ace) };
        if ace_ok == 0 || raw_ace.is_null() {
            return Err(io::Error::last_os_error());
        }

        let ace = unsafe { &*(raw_ace.cast::<ACCESS_ALLOWED_ACE>()) };
        if ace.Header.AceType != ACCESS_ALLOWED_ACE_TYPE as u8 {
            return Ok(false);
        }

        let ace_sid: PSID = (&raw const ace.SidStart).cast_mut().cast();
        let matches_user = unsafe { EqualSid(ace_sid, user_sid) != 0 };
        let matches_system = system_sid_buf
            .as_mut()
            .is_some_and(|buf| unsafe { EqualSid(ace_sid, buf.as_mut_ptr().cast()) != 0 });
        let matches_admins = admins_sid_buf
            .as_mut()
            .is_some_and(|buf| unsafe { EqualSid(ace_sid, buf.as_mut_ptr().cast()) != 0 });

        if !(matches_user || matches_system || matches_admins) {
            return Ok(false);
        }
    }

    Ok(true)
}

fn enforce_private_dacl(path: &Path, is_directory: bool) -> io::Result<()> {
    let token_user = CurrentUserSid::query()?;
    let user_sid = token_user.sid();

    if inspect_dacl_is_restrictive(path, user_sid, is_directory)? {
        return Ok(());
    }

    let ea = EXPLICIT_ACCESS_W {
        grfAccessPermissions: FILE_ALL_ACCESS,
        grfAccessMode: SET_ACCESS,
        grfInheritance: if is_directory {
            SUB_CONTAINERS_AND_OBJECTS_INHERIT
        } else {
            NO_INHERITANCE
        },
        Trustee: TRUSTEE_W {
            pMultipleTrustee: null_mut(),
            MultipleTrusteeOperation: 0,
            TrusteeForm: TRUSTEE_IS_SID,
            TrusteeType: TRUSTEE_IS_USER,
            ptstrName: user_sid.cast(),
        },
    };

    let mut new_dacl: *mut ACL = null_mut();
    let acl_status = unsafe { SetEntriesInAclW(1, &ea, null(), &mut new_dacl) };
    if acl_status != ERROR_SUCCESS || new_dacl.is_null() {
        return Err(io::Error::from_raw_os_error(acl_status as i32));
    }
    let _acl_guard = LocalAllocPtr(new_dacl.cast());

    let wide = to_wide_null(path);
    let set_status = unsafe {
        SetNamedSecurityInfoW(
            wide.as_ptr(),
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
            null_mut(),
            null_mut(),
            new_dacl,
            null_mut(),
        )
    };
    if set_status != ERROR_SUCCESS {
        return Err(io::Error::from_raw_os_error(set_status as i32));
    }

    Ok(())
}

const SINGLE_INSTANCE_MUTEX_NAME: windows::core::PCWSTR =
    windows::core::w!("Local\\ai.projectora.oratray.instance");
const WAKEUP_WINDOW_CLASS: windows::core::PCWSTR = windows::core::w!("Static");
const WAKEUP_WINDOW_TITLE: windows::core::PCWSTR =
    windows::core::w!("ai.projectora.oratray.wakeup");
const WM_APP_SHOW_PANEL: u32 = windows::Win32::UI::WindowsAndMessaging::WM_APP + 1;

/// Owns Ora's per-user single-instance kernel mutex and message-only wakeup listener on Windows.
pub struct WindowsSingleInstanceGuard {
    mutex_handle_raw: isize,
    wakeup_tid: std::sync::Arc<std::sync::atomic::AtomicU32>,
    shutdown_flag: std::sync::Arc<std::sync::atomic::AtomicBool>,
    wakeup_thread: std::sync::Mutex<Option<std::thread::JoinHandle<()>>>,
}

impl WindowsSingleInstanceGuard {
    /// Acquires Ora's single-instance mutex on Windows, or signals any already-running instance
    /// cleanly to show its tray panel and returns `None` so duplicate processes exit immediately.
    pub fn try_acquire_or_signal_existing() -> Option<Self> {
        use windows::Win32::Foundation::{
            CloseHandle, ERROR_ALREADY_EXISTS, GetLastError, LPARAM, WPARAM,
        };
        use windows::Win32::System::Threading::CreateMutexW;
        use windows::Win32::UI::WindowsAndMessaging::{FindWindowExW, HWND_MESSAGE, PostMessageW};

        let Ok(handle) = (unsafe { CreateMutexW(None, false, SINGLE_INSTANCE_MUTEX_NAME) }) else {
            // Fail open into normal single startup if OS mutex creation itself errors cleanly.
            return Some(Self {
                mutex_handle_raw: 0,
                wakeup_tid: std::sync::Arc::new(std::sync::atomic::AtomicU32::new(0)),
                shutdown_flag: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
                wakeup_thread: std::sync::Mutex::new(None),
            });
        };

        let already_exists = unsafe { GetLastError() == ERROR_ALREADY_EXISTS };
        if already_exists {
            unsafe {
                let _ = CloseHandle(handle);
            }
            if let Ok(hwnd) = unsafe {
                FindWindowExW(
                    Some(HWND_MESSAGE),
                    None,
                    WAKEUP_WINDOW_CLASS,
                    WAKEUP_WINDOW_TITLE,
                )
            } {
                unsafe {
                    let _ = PostMessageW(Some(hwnd), WM_APP_SHOW_PANEL, WPARAM(0), LPARAM(0));
                }
            }
            return None;
        }

        Some(Self {
            mutex_handle_raw: handle.0 as isize,
            wakeup_tid: std::sync::Arc::new(std::sync::atomic::AtomicU32::new(0)),
            shutdown_flag: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
            wakeup_thread: std::sync::Mutex::new(None),
        })
    }

    pub fn start_wakeup_listener(&self, app: tauri::AppHandle) {
        use std::sync::atomic::Ordering;
        use windows::Win32::System::Threading::GetCurrentThreadId;
        use windows::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DestroyWindow, DispatchMessageW, GetMessageW, HWND_MESSAGE, MSG,
            TranslateMessage, WINDOW_EX_STYLE, WINDOW_STYLE,
        };

        if self.shutdown_flag.load(Ordering::Acquire) {
            return;
        }
        let mut guard = self
            .wakeup_thread
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if guard.is_some() {
            return;
        }

        let tid_slot = std::sync::Arc::clone(&self.wakeup_tid);
        let shutdown = std::sync::Arc::clone(&self.shutdown_flag);
        if let Ok(handle) = std::thread::Builder::new()
            .name("ora-win-wakeup".to_owned())
            .spawn(move || unsafe {
                let Ok(hwnd) = CreateWindowExW(
                    WINDOW_EX_STYLE(0),
                    WAKEUP_WINDOW_CLASS,
                    WAKEUP_WINDOW_TITLE,
                    WINDOW_STYLE(0),
                    0,
                    0,
                    0,
                    0,
                    Some(HWND_MESSAGE),
                    None,
                    None,
                    None,
                ) else {
                    return;
                };

                tid_slot.store(GetCurrentThreadId(), Ordering::Release);
                if !shutdown.load(Ordering::Acquire) {
                    let mut msg = MSG::default();
                    while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
                        if msg.message == WM_APP_SHOW_PANEL {
                            super::show_or_focus_main_panel(&app, None);
                            continue;
                        }
                        let _ = TranslateMessage(&msg);
                        DispatchMessageW(&msg);
                    }
                }
                let _ = DestroyWindow(hwnd);
            })
        {
            *guard = Some(handle);
        }
    }

    pub fn shutdown(&self) {
        use std::sync::atomic::Ordering;
        use windows::Win32::Foundation::{LPARAM, WPARAM};
        use windows::Win32::UI::WindowsAndMessaging::{PostThreadMessageW, WM_QUIT};

        self.shutdown_flag.store(true, Ordering::Release);
        let tid = self.wakeup_tid.load(Ordering::Acquire);
        if tid != 0 {
            unsafe {
                let _ = PostThreadMessageW(tid, WM_QUIT, WPARAM(0), LPARAM(0));
            }
        }
        if let Ok(mut guard) = self.wakeup_thread.lock()
            && let Some(handle) = guard.take()
        {
            let _ = handle.join();
        }
    }
}

impl Drop for WindowsSingleInstanceGuard {
    fn drop(&mut self) {
        self.shutdown();
        if self.mutex_handle_raw != 0 {
            unsafe {
                let _ =
                    windows::Win32::Foundation::CloseHandle(windows::Win32::Foundation::HANDLE(
                        self.mutex_handle_raw as *mut core::ffi::c_void,
                    ));
            }
            self.mutex_handle_raw = 0;
        }
    }
}
