use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Emitter, Runtime};

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "linux")]
mod wayland;
#[cfg(target_os = "linux")]
mod x11;

#[cfg(target_os = "windows")]
mod windows;

pub const QUICK_CAPTURE_ACTION_ID: &str = "quick-capture";
pub const QUICK_CAPTURE_DESCRIPTION: &str = "Open Ora Quick Capture";
pub const DEFAULT_SHORTCUT_DISPLAY: &str = "Ctrl+Shift+Space";
pub const DEFAULT_XDG_TRIGGER: &str = "CTRL+SHIFT+space";
pub const SHORTCUT_STATUS_EVENT: &str = "ora://shortcut-status-changed";

const DEFAULT_ACTIVATION_DEBOUNCE: Duration = Duration::from_millis(150);

/// High-level lifecycle and health state for Ora's system-wide Quick Capture shortcut.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum ShortcutStatusKind {
    /// Registration has not run or was shut down cleanly.
    Inactive,
    /// Waiting for compositor authorization / shortcut approval prompt.
    WaitingForAuthorization,
    /// Shortcut registered with an active OS or compositor key trigger.
    Active,
    /// Action registered in the Wayland portal session, but compositor assigned no key trigger yet.
    RegisteredUnbound,
    /// Compositor externally updated the shortcut trigger (`ShortcutsChanged`).
    ReboundExternally,
    /// User cancelled or denied compositor authorization.
    DeniedByUser,
    /// Desktop portal / session bus is unavailable in this environment.
    PortalUnavailable,
    /// Preferred shortcut is already bound by another application or system handler.
    AlreadyInUse,
    /// Backend shortcut registration failed.
    RegistrationFailed,
    /// Current OS or display session does not have a supported global shortcut backend.
    UnsupportedPlatform,
}

impl ShortcutStatusKind {
    /// Returns true only when an actual keyboard trigger is confirmed bound and active.
    pub fn has_active_trigger(self) -> bool {
        matches!(self, Self::Active | Self::ReboundExternally)
    }

    /// Returns true while a backend session/listener can still deliver activations or changes.
    pub fn is_session_alive(self) -> bool {
        matches!(
            self,
            Self::Active | Self::RegisteredUnbound | Self::ReboundExternally
        )
    }

    /// Returns true while a registration call is already active or awaiting user consent.
    pub fn is_registered_or_in_flight(self) -> bool {
        self.is_session_alive() || matches!(self, Self::WaitingForAuthorization)
    }

    /// Returns whether manual retry should be offered to the user for this status.
    pub fn allows_retry(self) -> bool {
        matches!(
            self,
            Self::Inactive
                | Self::RegisteredUnbound
                | Self::DeniedByUser
                | Self::PortalUnavailable
                | Self::AlreadyInUse
                | Self::RegistrationFailed
        )
    }
}

/// Sanitized, frontend-safe global shortcut status snapshot.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ShortcutStatus {
    pub kind: ShortcutStatusKind,
    pub registered: bool,
    pub listener_active: bool,
    pub can_configure_in_portal: bool,
    pub can_retry: bool,
    pub platform: &'static str,
    pub backend: String,
    pub preferred_shortcut: String,
    pub active_trigger: Option<String>,
    pub portal_action_id: Option<String>,
    pub user_message: String,
}

impl ShortcutStatus {
    fn for_backend(
        platform: &'static str,
        backend: &str,
        preferred_shortcut: &str,
        kind: ShortcutStatusKind,
    ) -> Self {
        Self {
            kind,
            registered: kind.has_active_trigger(),
            listener_active: kind.is_session_alive(),
            can_configure_in_portal: false,
            can_retry: kind.allows_retry(),
            platform,
            backend: backend.to_owned(),
            preferred_shortcut: preferred_shortcut.to_owned(),
            active_trigger: None,
            portal_action_id: None,
            user_message: default_message_for_kind(kind, None, None, preferred_shortcut),
        }
    }

    fn apply_transition(
        &mut self,
        kind: ShortcutStatusKind,
        active_trigger: Option<String>,
        portal_action_id: Option<String>,
        can_configure_in_portal: bool,
        custom_message: Option<String>,
    ) {
        self.kind = kind;
        self.registered = kind.has_active_trigger();
        self.listener_active = kind.is_session_alive();
        self.can_retry = kind.allows_retry();
        self.can_configure_in_portal = can_configure_in_portal && self.listener_active;
        self.active_trigger = active_trigger;
        if portal_action_id.is_some() {
            self.portal_action_id = portal_action_id;
        } else if !self.listener_active {
            self.portal_action_id = None;
        }
        self.user_message = custom_message.unwrap_or_else(|| {
            default_message_for_kind(
                kind,
                self.active_trigger.as_deref(),
                self.portal_action_id.as_deref(),
                &self.preferred_shortcut,
            )
        });
    }
}

fn default_message_for_kind(
    kind: ShortcutStatusKind,
    active_trigger: Option<&str>,
    portal_action_id: Option<&str>,
    preferred_shortcut: &str,
) -> String {
    match kind {
        ShortcutStatusKind::Inactive => "System-wide Quick Capture shortcut is inactive.".to_owned(),
        ShortcutStatusKind::WaitingForAuthorization => format!(
            "Waiting for desktop compositor approval for {preferred_shortcut}."
        ),
        ShortcutStatusKind::Active => format!(
            "Global shortcut active ({}). Press anywhere to open Quick Capture.",
            active_trigger.unwrap_or(preferred_shortcut)
        ),
        ShortcutStatusKind::RegisteredUnbound => {
            let action = portal_action_id.unwrap_or(QUICK_CAPTURE_ACTION_ID);
            format!(
                "Registered Quick Capture action ({action}) in compositor portal, but no key combination is assigned yet. Bind it to {preferred_shortcut} in your compositor settings if needed."
            )
        }
        ShortcutStatusKind::ReboundExternally => format!(
            "Global shortcut updated by compositor settings to {}.",
            active_trigger.unwrap_or(preferred_shortcut)
        ),
        ShortcutStatusKind::DeniedByUser => {
            "Desktop compositor authorization was denied or cancelled. Retry when ready to grant shortcut permission.".to_owned()
        }
        ShortcutStatusKind::PortalUnavailable => {
            "Desktop GlobalShortcuts portal is unavailable on this session. Quick Capture remains accessible from the system tray.".to_owned()
        }
        ShortcutStatusKind::AlreadyInUse => format!(
            "{preferred_shortcut} is already claimed by another shortcut or application."
        ),
        ShortcutStatusKind::RegistrationFailed => {
            "Could not register the system-wide Quick Capture shortcut on this session.".to_owned()
        }
        ShortcutStatusKind::UnsupportedPlatform => {
            "System-wide Quick Capture shortcuts are not supported on this platform or session type.".to_owned()
        }
    }
}

/// Detected Linux graphical session type for explicit backend routing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LinuxSessionKind {
    Wayland,
    X11,
    Unsupported(&'static str),
}

/// Pure, unit-testable Linux session selector inspecting standard XDG & display env variables.
pub fn detect_linux_session_from_env(
    xdg_session_type: Option<&str>,
    wayland_display: Option<&str>,
    display: Option<&str>,
) -> LinuxSessionKind {
    if let Some(session_raw) = xdg_session_type
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        if session_raw.eq_ignore_ascii_case("wayland") {
            return LinuxSessionKind::Wayland;
        }
        if session_raw.eq_ignore_ascii_case("x11") {
            return LinuxSessionKind::X11;
        }
        return LinuxSessionKind::Unsupported("non-graphical or unsupported XDG session");
    }

    if wayland_display.is_some_and(|v| !v.trim().is_empty()) {
        return LinuxSessionKind::Wayland;
    }
    if display.is_some_and(|v| !v.trim().is_empty()) {
        return LinuxSessionKind::X11;
    }

    LinuxSessionKind::Unsupported("no graphical Wayland or X11 display detected")
}

/// Converts XDG portal / GTK / compositor trigger descriptions (such as `"CTRL+SHIFT+space"` or
/// `"<Control><Shift>space"`) into clean human-readable display text when non-empty.
pub fn normalize_trigger_description(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }

    // Handle GTK-style `<Ctrl><Shift>space` syntax if emitted by GNOME/GTK portals.
    if trimmed.contains('<') && trimmed.contains('>') {
        let mut tokens: Vec<String> = Vec::new();
        let mut rest = trimmed;
        while let Some(start) = rest.find('<') {
            if let Some(end_rel) = rest[start + 1..].find('>') {
                let mod_name = &rest[start + 1..start + 1 + end_rel];
                tokens.push(format_modifier_or_key(mod_name));
                rest = &rest[start + 1 + end_rel + 1..];
            } else {
                break;
            }
        }
        if !rest.trim().is_empty() {
            tokens.push(format_modifier_or_key(rest.trim()));
        }
        if !tokens.is_empty() {
            return Some(tokens.join("+"));
        }
    }

    // Handle `+`-separated XDG shortcuts spec syntax (`CTRL+SHIFT+space`, `LOGO+o`, etc.).
    if trimmed.contains('+') {
        let mut parts: Vec<String> = Vec::new();
        for piece in trimmed.split('+') {
            let p = piece.trim();
            if p.is_empty() {
                continue;
            }
            parts.push(format_modifier_or_key(p));
        }
        if !parts.is_empty() {
            return Some(parts.join("+"));
        }
    }

    Some(format_modifier_or_key(trimmed))
}

fn format_modifier_or_key(token: &str) -> String {
    match token.to_ascii_lowercase().as_str() {
        "ctrl" | "control" => "Ctrl".to_owned(),
        "shift" => "Shift".to_owned(),
        "alt" | "mod1" => "Alt".to_owned(),
        "logo" | "super" | "meta" | "win" | "mod4" => "Super".to_owned(),
        "num" | "numlock" => "Num".to_owned(),
        "space" => "Space".to_owned(),
        "return" | "enter" => "Enter".to_owned(),
        "escape" | "esc" => "Esc".to_owned(),
        "backspace" => "Backspace".to_owned(),
        "tab" => "Tab".to_owned(),
        other => {
            let mut chars = other.chars();
            match chars.next() {
                Some(first) if chars.next().is_none() && first.is_ascii_alphabetic() => {
                    first.to_ascii_uppercase().to_string()
                }
                _ => token.to_owned(),
            }
        }
    }
}

/// Active backend lifecycle handle dropped/closed when unregistering or shutting down.
pub trait BackendBindingHandle: Send + Sync {
    fn configure(&self) -> Result<(), String> {
        Err("Interactive portal shortcut configuration is unavailable on this backend.".to_owned())
    }

    fn shutdown(&self);
}

/// Asynchronous or synchronous events emitted by a platform shortcut backend.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BackendSignal {
    StatusUpdate {
        kind: ShortcutStatusKind,
        active_trigger: Option<String>,
        portal_action_id: Option<String>,
        can_configure_in_portal: bool,
        user_message: Option<String>,
    },
    Activated,
    ReboundExternally {
        new_trigger: String,
    },
    UnboundExternally {
        reason: String,
    },
}

/// Typed synchronous failure starting a platform shortcut backend.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BackendStartupFailure {
    pub kind: ShortcutStatusKind,
    pub user_message: Option<String>,
    pub reason_code: &'static str,
}

impl BackendStartupFailure {
    pub fn new(kind: ShortcutStatusKind, reason_code: &'static str) -> Self {
        Self {
            kind,
            user_message: None,
            reason_code,
        }
    }

    pub fn with_message(
        kind: ShortcutStatusKind,
        reason_code: &'static str,
        user_message: impl Into<String>,
    ) -> Self {
        Self {
            kind,
            user_message: Some(user_message.into()),
            reason_code,
        }
    }
}

/// Platform abstraction boundary for global shortcut backends (Wayland, X11, Windows, or mock).
pub trait ShortcutBackend: Send + Sync {
    fn platform_label(&self) -> &'static str;
    fn backend_name(&self) -> &str;
    fn initial_can_retry(&self) -> bool {
        true
    }
    fn start_registration(
        &self,
        preferred_shortcut: &str,
        on_signal: Arc<dyn Fn(BackendSignal) + Send + Sync>,
    ) -> Result<Box<dyn BackendBindingHandle>, BackendStartupFailure>;
}

#[cfg(any(test, not(target_os = "windows")))]
struct UnsupportedBackend {
    platform: &'static str,
    backend: String,
    user_message: String,
}

#[cfg(any(test, not(target_os = "windows")))]
impl ShortcutBackend for UnsupportedBackend {
    fn platform_label(&self) -> &'static str {
        self.platform
    }

    fn backend_name(&self) -> &str {
        &self.backend
    }

    fn initial_can_retry(&self) -> bool {
        false
    }

    fn start_registration(
        &self,
        _preferred_shortcut: &str,
        _on_signal: Arc<dyn Fn(BackendSignal) + Send + Sync>,
    ) -> Result<Box<dyn BackendBindingHandle>, BackendStartupFailure> {
        Err(BackendStartupFailure::with_message(
            ShortcutStatusKind::UnsupportedPlatform,
            "unsupported_platform",
            self.user_message.clone(),
        ))
    }
}

struct CoordinatorInner {
    generation: u64,
    status: ShortcutStatus,
    handle: Option<Arc<dyn BackendBindingHandle>>,
    shutting_down: bool,
    last_activated_at: Option<Instant>,
}

/// Thread-safe, testable coordinator managing shortcut registration, retry, deduplication,
/// rapid activation coalescing, external rebinds, and clean shutdown.
pub struct ShortcutCoordinator {
    inner: Arc<Mutex<CoordinatorInner>>,
    backend: Arc<dyn ShortcutBackend>,
    min_activation_interval: Duration,
    on_activate: Arc<dyn Fn() + Send + Sync>,
    on_status_change: Arc<dyn Fn(&ShortcutStatus) + Send + Sync>,
}

impl ShortcutCoordinator {
    pub fn new(
        backend: Arc<dyn ShortcutBackend>,
        preferred_shortcut: impl Into<String>,
        min_activation_interval: Duration,
        on_activate: Arc<dyn Fn() + Send + Sync>,
        on_status_change: Arc<dyn Fn(&ShortcutStatus) + Send + Sync>,
    ) -> Arc<Self> {
        let preferred_shortcut = preferred_shortcut.into();
        let initial_kind = if backend.initial_can_retry() {
            ShortcutStatusKind::Inactive
        } else {
            ShortcutStatusKind::UnsupportedPlatform
        };
        let mut status = ShortcutStatus::for_backend(
            backend.platform_label(),
            backend.backend_name(),
            &preferred_shortcut,
            initial_kind,
        );
        status.can_retry = backend.initial_can_retry();

        Arc::new(Self {
            inner: Arc::new(Mutex::new(CoordinatorInner {
                generation: 0,
                status,
                handle: None,
                shutting_down: false,
                last_activated_at: None,
            })),
            backend,
            min_activation_interval,
            on_activate,
            on_status_change,
        })
    }

    pub fn status(&self) -> ShortcutStatus {
        self.inner
            .lock()
            .expect("shortcut coordinator lock poisoned")
            .status
            .clone()
    }

    /// Registers the shortcut once; duplicate calls while active or awaiting consent return the
    /// existing status without starting a second registration.
    pub fn register_once(self: &Arc<Self>) -> ShortcutStatus {
        enum RegistrationPlan {
            ReturnCurrent(ShortcutStatus),
            RunUnsupported {
                expected_gen: u64,
                preferred: String,
            },
            Start {
                expected_gen: u64,
                preferred: String,
                waiting_status: ShortcutStatus,
            },
        }

        let plan = {
            let mut inner = self
                .inner
                .lock()
                .expect("shortcut coordinator lock poisoned");
            if inner.shutting_down || inner.status.kind.is_registered_or_in_flight() {
                RegistrationPlan::ReturnCurrent(inner.status.clone())
            } else if !self.backend.initial_can_retry()
                && inner.status.kind == ShortcutStatusKind::UnsupportedPlatform
            {
                inner.generation += 1;
                RegistrationPlan::RunUnsupported {
                    expected_gen: inner.generation,
                    preferred: inner.status.preferred_shortcut.clone(),
                }
            } else {
                inner.generation += 1;
                let expected_gen = inner.generation;
                let preferred = inner.status.preferred_shortcut.clone();
                inner.status.apply_transition(
                    ShortcutStatusKind::WaitingForAuthorization,
                    None,
                    None,
                    false,
                    None,
                );
                RegistrationPlan::Start {
                    expected_gen,
                    preferred,
                    waiting_status: inner.status.clone(),
                }
            }
        };

        match plan {
            RegistrationPlan::ReturnCurrent(status) => status,
            RegistrationPlan::RunUnsupported {
                expected_gen,
                preferred,
            } => self.execute_backend_registration(None, expected_gen, preferred, None),
            RegistrationPlan::Start {
                expected_gen,
                preferred,
                waiting_status,
            } => self.execute_backend_registration(
                None,
                expected_gen,
                preferred,
                Some(waiting_status),
            ),
        }
    }

    /// Retries registration when in a recoverable error/denied/unbound state, tearing down any
    /// previous session handle cleanly first. Preserves already-active trigger bindings.
    pub fn retry_registration(self: &Arc<Self>) -> ShortcutStatus {
        let retry_setup = {
            let mut inner = self
                .inner
                .lock()
                .expect("shortcut coordinator lock poisoned");
            if inner.shutting_down
                || inner.status.kind.has_active_trigger()
                || !inner.status.can_retry
            {
                return inner.status.clone();
            }

            let old_handle = inner.handle.take();
            inner.generation += 1;
            let expected_gen = inner.generation;
            let preferred = inner.status.preferred_shortcut.clone();
            inner.status.apply_transition(
                ShortcutStatusKind::WaitingForAuthorization,
                None,
                None,
                false,
                None,
            );
            (old_handle, expected_gen, preferred, inner.status.clone())
        };

        let (old_handle, expected_gen, preferred, waiting_status) = retry_setup;
        self.execute_backend_registration(old_handle, expected_gen, preferred, Some(waiting_status))
    }

    /// Opens compositor shortcut configuration UI when the active backend supports it (portal v2+).
    pub fn configure_in_portal(&self) -> Result<(), String> {
        let handle = {
            let inner = self
                .inner
                .lock()
                .expect("shortcut coordinator lock poisoned");
            if inner.shutting_down {
                return Err("Application is shutting down.".to_owned());
            }
            if !inner.status.can_configure_in_portal {
                return Err(
                    "Compositor interactive shortcut configuration is not available on this portal version."
                        .to_owned(),
                );
            }
            inner.handle.clone()
        };

        match handle {
            Some(active_handle) => active_handle.configure(),
            None => Err("No active shortcut session is available to configure.".to_owned()),
        }
    }

    /// Shuts down the active backend handle cleanly and ignores any subsequent stale signals.
    pub fn shutdown(&self) {
        let (old_handle, updated_status) = {
            let mut inner = self
                .inner
                .lock()
                .expect("shortcut coordinator lock poisoned");
            if inner.shutting_down {
                return;
            }
            inner.shutting_down = true;
            inner.generation += 1;
            let handle = inner.handle.take();
            inner
                .status
                .apply_transition(ShortcutStatusKind::Inactive, None, None, false, None);
            (handle, inner.status.clone())
        };

        if let Some(handle) = old_handle {
            handle.shutdown();
        }
        (self.on_status_change)(&updated_status);
    }

    fn execute_backend_registration(
        self: &Arc<Self>,
        old_handle: Option<Arc<dyn BackendBindingHandle>>,
        expected_gen: u64,
        preferred: String,
        waiting_status: Option<ShortcutStatus>,
    ) -> ShortcutStatus {
        if let Some(prev) = old_handle {
            prev.shutdown();
        }

        if let Some(waiting) = waiting_status {
            (self.on_status_change)(&waiting);
        }

        let weak = Arc::downgrade(self);
        let callback: Arc<dyn Fn(BackendSignal) + Send + Sync> = Arc::new(move |signal| {
            if let Some(coord) = weak.upgrade() {
                coord.handle_signal(expected_gen, signal);
            }
        });

        match self.backend.start_registration(&preferred, callback) {
            Ok(boxed_handle) => {
                let handle: Arc<dyn BackendBindingHandle> = Arc::from(boxed_handle);
                let (accepted, current_status) = {
                    let mut inner = self
                        .inner
                        .lock()
                        .expect("shortcut coordinator lock poisoned");
                    if inner.generation == expected_gen && !inner.shutting_down {
                        inner.handle = Some(Arc::clone(&handle));
                        (true, inner.status.clone())
                    } else {
                        (false, inner.status.clone())
                    }
                };

                if !accepted {
                    handle.shutdown();
                }
                current_status
            }
            Err(failure) => {
                eprintln!(
                    "[ora] global shortcut setup ended (reason={})",
                    failure.reason_code
                );
                let mut emit_status: Option<ShortcutStatus> = None;
                let current_status = {
                    let mut inner = self
                        .inner
                        .lock()
                        .expect("shortcut coordinator lock poisoned");
                    if inner.generation == expected_gen && !inner.shutting_down {
                        inner.status.apply_transition(
                            failure.kind,
                            None,
                            None,
                            false,
                            failure.user_message,
                        );
                        if !self.backend.initial_can_retry() {
                            inner.status.can_retry = false;
                        }
                        emit_status = Some(inner.status.clone());
                    }
                    inner.status.clone()
                };

                if let Some(updated) = emit_status {
                    (self.on_status_change)(&updated);
                }
                current_status
            }
        }
    }

    fn handle_signal(&self, expected_gen: u64, signal: BackendSignal) {
        enum PostAction {
            None,
            EmitStatus(ShortcutStatus),
            TriggerActivate,
        }

        let post = {
            let mut inner = self
                .inner
                .lock()
                .expect("shortcut coordinator lock poisoned");
            if inner.shutting_down || inner.generation != expected_gen {
                return;
            }

            match signal {
                BackendSignal::StatusUpdate {
                    kind,
                    active_trigger,
                    portal_action_id,
                    can_configure_in_portal,
                    user_message,
                } => {
                    let clean_trigger = active_trigger
                        .as_deref()
                        .and_then(normalize_trigger_description);
                    inner.status.apply_transition(
                        kind,
                        clean_trigger,
                        portal_action_id,
                        can_configure_in_portal,
                        user_message,
                    );
                    PostAction::EmitStatus(inner.status.clone())
                }
                BackendSignal::Activated => {
                    if !inner.status.kind.is_session_alive() {
                        PostAction::None
                    } else {
                        let now = Instant::now();
                        let too_soon = inner.last_activated_at.is_some_and(|prev| {
                            now.saturating_duration_since(prev) < self.min_activation_interval
                        });
                        if too_soon {
                            PostAction::None
                        } else {
                            inner.last_activated_at = Some(now);
                            PostAction::TriggerActivate
                        }
                    }
                }
                BackendSignal::ReboundExternally { new_trigger } => {
                    let normalized = normalize_trigger_description(&new_trigger);
                    let action_id = inner.status.portal_action_id.clone();
                    let can_configure = inner.status.can_configure_in_portal;
                    match normalized {
                        Some(trigger) => {
                            inner.status.apply_transition(
                                ShortcutStatusKind::ReboundExternally,
                                Some(trigger),
                                action_id,
                                can_configure,
                                None,
                            );
                        }
                        None => {
                            inner.status.apply_transition(
                                ShortcutStatusKind::RegisteredUnbound,
                                None,
                                action_id,
                                can_configure,
                                None,
                            );
                        }
                    }
                    PostAction::EmitStatus(inner.status.clone())
                }
                BackendSignal::UnboundExternally { reason } => {
                    let action_id = inner.status.portal_action_id.clone();
                    let can_configure = inner.status.can_configure_in_portal;
                    inner.status.apply_transition(
                        ShortcutStatusKind::RegisteredUnbound,
                        None,
                        action_id,
                        can_configure,
                        Some(reason),
                    );
                    PostAction::EmitStatus(inner.status.clone())
                }
            }
        };

        match post {
            PostAction::None => {}
            PostAction::EmitStatus(status) => (self.on_status_change)(&status),
            PostAction::TriggerActivate => (self.on_activate)(),
        }
    }
}

/// Application-level Tauri service owning the global Quick Capture shortcut coordinator.
#[derive(Clone)]
pub struct ShortcutService {
    coordinator: Arc<ShortcutCoordinator>,
}

impl ShortcutService {
    /// Initializes the platform-appropriate global shortcut backend for this Tauri application.
    pub fn for_app<R: Runtime>(app: &AppHandle<R>) -> Self {
        let backend = create_platform_backend(app);
        let activate_app = app.clone();
        let on_activate: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
            let handle = activate_app.clone();
            tauri::async_runtime::spawn(async move {
                crate::platform::show_quick_capture_panel(&handle, None);
            });
        });

        let status_app = app.clone();
        let on_status_change: Arc<dyn Fn(&ShortcutStatus) + Send + Sync> =
            Arc::new(move |status| {
                let _ = status_app.emit(SHORTCUT_STATUS_EVENT, status.clone());
                crate::platform::tray::update_quick_capture_shortcut_label(
                    &status_app,
                    status.active_trigger.as_deref(),
                    status.registered,
                );
            });

        let coordinator = ShortcutCoordinator::new(
            backend,
            DEFAULT_SHORTCUT_DISPLAY,
            DEFAULT_ACTIVATION_DEBOUNCE,
            on_activate,
            on_status_change,
        );

        Self { coordinator }
    }

    pub fn register_if_inactive(&self) -> ShortcutStatus {
        self.coordinator.register_once()
    }

    pub fn retry_registration(&self) -> ShortcutStatus {
        self.coordinator.retry_registration()
    }

    pub fn configure_in_portal(&self) -> Result<(), String> {
        self.coordinator.configure_in_portal()
    }

    pub fn status(&self) -> ShortcutStatus {
        self.coordinator.status()
    }

    pub fn shutdown(&self) {
        self.coordinator.shutdown();
    }
}

fn create_platform_backend<R: Runtime>(app: &AppHandle<R>) -> Arc<dyn ShortcutBackend> {
    #[cfg(target_os = "linux")]
    {
        let _ = app;
        linux::create_linux_backend()
    }

    #[cfg(target_os = "windows")]
    {
        windows::create_windows_backend(app.clone())
    }

    #[cfg(not(any(target_os = "linux", target_os = "windows")))]
    {
        let _ = app;
        Arc::new(UnsupportedBackend {
            platform: std::env::consts::OS,
            backend: "None".to_owned(),
            user_message:
                "System-wide Quick Capture shortcuts are not implemented on this operating system."
                    .to_owned(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    struct MockHandle {
        shutdown_called: Arc<AtomicBool>,
        configure_calls: Arc<AtomicUsize>,
    }

    impl BackendBindingHandle for MockHandle {
        fn configure(&self) -> Result<(), String> {
            self.configure_calls.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }

        fn shutdown(&self) {
            self.shutdown_called.store(true, Ordering::SeqCst);
        }
    }

    type SignalCallback = Arc<dyn Fn(BackendSignal) + Send + Sync>;

    struct MockScriptedBackend {
        start_calls: AtomicUsize,
        mode: Mutex<MockMode>,
        signals_tx: Mutex<Option<SignalCallback>>,
        last_handle_shutdown: Mutex<Option<Arc<AtomicBool>>>,
        configure_calls: Arc<AtomicUsize>,
    }

    #[derive(Clone, Copy)]
    enum MockMode {
        AsyncPending,
        ImmediateActive,
        ImmediateUnbound,
        FailAlreadyInUse,
        FailDenied,
    }

    impl MockScriptedBackend {
        fn new(mode: MockMode) -> Arc<Self> {
            Arc::new(Self {
                start_calls: AtomicUsize::new(0),
                mode: Mutex::new(mode),
                signals_tx: Mutex::new(None),
                last_handle_shutdown: Mutex::new(None),
                configure_calls: Arc::new(AtomicUsize::new(0)),
            })
        }

        fn set_mode(&self, mode: MockMode) {
            *self.mode.lock().unwrap() = mode;
        }

        fn emit(&self, signal: BackendSignal) {
            let cb = self.signals_tx.lock().unwrap().clone();
            if let Some(cb) = cb {
                cb(signal);
            }
        }

        fn was_last_handle_shut_down(&self) -> bool {
            self.last_handle_shutdown
                .lock()
                .unwrap()
                .as_ref()
                .is_some_and(|flag| flag.load(Ordering::SeqCst))
        }
    }

    impl ShortcutBackend for MockScriptedBackend {
        fn platform_label(&self) -> &'static str {
            "linux"
        }

        fn backend_name(&self) -> &'static str {
            "Mock Wayland GlobalShortcuts Portal"
        }

        fn start_registration(
            &self,
            preferred_shortcut: &str,
            on_signal: Arc<dyn Fn(BackendSignal) + Send + Sync>,
        ) -> Result<Box<dyn BackendBindingHandle>, BackendStartupFailure> {
            self.start_calls.fetch_add(1, Ordering::SeqCst);
            *self.signals_tx.lock().unwrap() = Some(on_signal.clone());

            let mode = *self.mode.lock().unwrap();
            match mode {
                MockMode::FailAlreadyInUse => Err(BackendStartupFailure::new(
                    ShortcutStatusKind::AlreadyInUse,
                    "mock_conflict",
                )),
                MockMode::FailDenied => Err(BackendStartupFailure::new(
                    ShortcutStatusKind::DeniedByUser,
                    "mock_denied",
                )),
                MockMode::AsyncPending => {
                    let flag = Arc::new(AtomicBool::new(false));
                    *self.last_handle_shutdown.lock().unwrap() = Some(flag.clone());
                    Ok(Box::new(MockHandle {
                        shutdown_called: flag,
                        configure_calls: self.configure_calls.clone(),
                    }))
                }
                MockMode::ImmediateActive => {
                    let flag = Arc::new(AtomicBool::new(false));
                    *self.last_handle_shutdown.lock().unwrap() = Some(flag.clone());
                    on_signal(BackendSignal::StatusUpdate {
                        kind: ShortcutStatusKind::Active,
                        active_trigger: Some(preferred_shortcut.to_owned()),
                        portal_action_id: Some("ai.projectora.oratray:quick-capture".to_owned()),
                        can_configure_in_portal: true,
                        user_message: None,
                    });
                    Ok(Box::new(MockHandle {
                        shutdown_called: flag,
                        configure_calls: self.configure_calls.clone(),
                    }))
                }
                MockMode::ImmediateUnbound => {
                    let flag = Arc::new(AtomicBool::new(false));
                    *self.last_handle_shutdown.lock().unwrap() = Some(flag.clone());
                    on_signal(BackendSignal::StatusUpdate {
                        kind: ShortcutStatusKind::RegisteredUnbound,
                        active_trigger: None,
                        portal_action_id: Some("ai.projectora.oratray:quick-capture".to_owned()),
                        can_configure_in_portal: false,
                        user_message: None,
                    });
                    Ok(Box::new(MockHandle {
                        shutdown_called: flag,
                        configure_calls: self.configure_calls.clone(),
                    }))
                }
            }
        }
    }

    #[test]
    fn linux_session_detection_distinguishes_wayland_x11_and_unsupported() {
        // Explicit XDG_SESSION_TYPE overrides DISPLAY presence (important for XWayland!).
        assert_eq!(
            detect_linux_session_from_env(Some("wayland"), Some("wayland-1"), Some(":0")),
            LinuxSessionKind::Wayland
        );
        assert_eq!(
            detect_linux_session_from_env(Some("  Wayland "), None, Some(":0")),
            LinuxSessionKind::Wayland
        );
        assert_eq!(
            detect_linux_session_from_env(Some("x11"), Some("wayland-0"), Some(":0")),
            LinuxSessionKind::X11
        );
        assert_eq!(
            detect_linux_session_from_env(Some("tty"), None, None),
            LinuxSessionKind::Unsupported("non-graphical or unsupported XDG session")
        );

        // Fallback when XDG_SESSION_TYPE is unset or blank
        assert_eq!(
            detect_linux_session_from_env(None, Some("wayland-0"), Some(":0")),
            LinuxSessionKind::Wayland
        );
        assert_eq!(
            detect_linux_session_from_env(Some(""), None, Some(":1")),
            LinuxSessionKind::X11
        );
        assert_eq!(
            detect_linux_session_from_env(None, None, None),
            LinuxSessionKind::Unsupported("no graphical Wayland or X11 display detected")
        );
    }

    #[test]
    fn trigger_normalization_handles_xdg_gtk_and_empty_triggers() {
        assert_eq!(normalize_trigger_description(""), None);
        assert_eq!(normalize_trigger_description("   "), None);
        assert_eq!(
            normalize_trigger_description("CTRL+SHIFT+space"),
            Some("Ctrl+Shift+Space".to_owned())
        );
        assert_eq!(
            normalize_trigger_description("<Control><Shift>space"),
            Some("Ctrl+Shift+Space".to_owned())
        );
        assert_eq!(
            normalize_trigger_description("LOGO+o"),
            Some("Super+O".to_owned())
        );
        assert_eq!(
            normalize_trigger_description("Ctrl+Alt+Return"),
            Some("Ctrl+Alt+Enter".to_owned())
        );
    }

    #[test]
    fn duplicate_registration_is_ignored_while_active_or_waiting() {
        let backend = MockScriptedBackend::new(MockMode::AsyncPending);
        let activations = Arc::new(AtomicUsize::new(0));
        let statuses = Arc::new(Mutex::new(Vec::<ShortcutStatusKind>::new()));

        let act = activations.clone();
        let st = statuses.clone();
        let coord = ShortcutCoordinator::new(
            backend.clone(),
            DEFAULT_SHORTCUT_DISPLAY,
            Duration::ZERO,
            Arc::new(move || {
                act.fetch_add(1, Ordering::SeqCst);
            }),
            Arc::new(move |status| {
                st.lock().unwrap().push(status.kind);
            }),
        );

        let first = coord.register_once();
        assert_eq!(first.kind, ShortcutStatusKind::WaitingForAuthorization);
        assert_eq!(backend.start_calls.load(Ordering::SeqCst), 1);

        // Repeated calls while WaitingForAuthorization do not re-register.
        let second = coord.register_once();
        assert_eq!(second.kind, ShortcutStatusKind::WaitingForAuthorization);
        assert_eq!(backend.start_calls.load(Ordering::SeqCst), 1);

        // Simulate portal granting consent.
        backend.emit(BackendSignal::StatusUpdate {
            kind: ShortcutStatusKind::Active,
            active_trigger: Some("CTRL+SHIFT+space".to_owned()),
            portal_action_id: Some("ai.projectora.oratray:quick-capture".to_owned()),
            can_configure_in_portal: true,
            user_message: None,
        });

        let third = coord.register_once();
        assert_eq!(third.kind, ShortcutStatusKind::Active);
        assert!(third.registered);
        assert_eq!(third.active_trigger.as_deref(), Some("Ctrl+Shift+Space"));
        assert_eq!(backend.start_calls.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn retry_recovers_after_denial_and_ignores_stale_generation_signals() {
        let backend = MockScriptedBackend::new(MockMode::AsyncPending);
        let activations = Arc::new(AtomicUsize::new(0));
        let statuses = Arc::new(Mutex::new(Vec::<ShortcutStatus>::new()));

        let act = activations.clone();
        let st = statuses.clone();
        let coord = ShortcutCoordinator::new(
            backend.clone(),
            DEFAULT_SHORTCUT_DISPLAY,
            Duration::ZERO,
            Arc::new(move || {
                act.fetch_add(1, Ordering::SeqCst);
            }),
            Arc::new(move |status| {
                st.lock().unwrap().push(status.clone());
            }),
        );

        coord.register_once();
        let stale_cb = backend.signals_tx.lock().unwrap().clone().unwrap();

        // User denies initial dialog.
        stale_cb(BackendSignal::StatusUpdate {
            kind: ShortcutStatusKind::DeniedByUser,
            active_trigger: None,
            portal_action_id: None,
            can_configure_in_portal: false,
            user_message: None,
        });
        assert!(!coord.status().registered);
        assert!(coord.status().can_retry);

        // Synchronous denial error on retry keeps can_retry=true cleanly.
        backend.set_mode(MockMode::FailDenied);
        let denied = coord.retry_registration();
        assert_eq!(denied.kind, ShortcutStatusKind::DeniedByUser);
        assert!(denied.can_retry);

        // Retry with conflict first, then recover to Active.
        backend.set_mode(MockMode::FailAlreadyInUse);
        let conflict = coord.retry_registration();
        assert_eq!(conflict.kind, ShortcutStatusKind::AlreadyInUse);
        assert!(conflict.can_retry);

        // Late activation from superseded generation must be ignored!
        stale_cb(BackendSignal::Activated);
        assert_eq!(activations.load(Ordering::SeqCst), 0);

        backend.set_mode(MockMode::ImmediateActive);
        let recovered = coord.retry_registration();
        assert_eq!(recovered.kind, ShortcutStatusKind::Active);
        assert!(recovered.registered);
        assert_eq!(backend.start_calls.load(Ordering::SeqCst), 4);

        // Still reject stale gen signals after retry.
        stale_cb(BackendSignal::Activated);
        assert_eq!(activations.load(Ordering::SeqCst), 0);

        // Current generation activates cleanly.
        backend.emit(BackendSignal::Activated);
        assert_eq!(activations.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn rapid_activations_coalesce_within_debounce_window_and_allow_repeats_later() {
        let backend = MockScriptedBackend::new(MockMode::ImmediateActive);
        let activations = Arc::new(AtomicUsize::new(0));
        let act = activations.clone();

        let coord = ShortcutCoordinator::new(
            backend.clone(),
            DEFAULT_SHORTCUT_DISPLAY,
            Duration::from_millis(80),
            Arc::new(move || {
                act.fetch_add(1, Ordering::SeqCst);
            }),
            Arc::new(|_| {}),
        );

        let status = coord.register_once();
        assert_eq!(status.kind, ShortcutStatusKind::Active);

        // Burst of 5 back-to-back signals coalesces to 1 activation.
        for _ in 0..5 {
            backend.emit(BackendSignal::Activated);
        }
        assert_eq!(activations.load(Ordering::SeqCst), 1);

        // After debounce interval elapses, another activation fires cleanly.
        std::thread::sleep(Duration::from_millis(95));
        backend.emit(BackendSignal::Activated);
        assert_eq!(activations.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn unbound_compositor_state_does_not_claim_active_and_handles_external_rebind() {
        let backend = MockScriptedBackend::new(MockMode::ImmediateUnbound);
        let activations = Arc::new(AtomicUsize::new(0));
        let act = activations.clone();

        let coord = ShortcutCoordinator::new(
            backend.clone(),
            DEFAULT_SHORTCUT_DISPLAY,
            Duration::ZERO,
            Arc::new(move || {
                act.fetch_add(1, Ordering::SeqCst);
            }),
            Arc::new(|_| {}),
        );

        let initial = coord.register_once();
        assert_eq!(initial.kind, ShortcutStatusKind::RegisteredUnbound);
        assert!(
            !initial.registered,
            "must never claim shortcut is active when trigger_description is empty"
        );
        assert!(initial.listener_active);
        assert_eq!(initial.active_trigger, None);

        // Compositor-dispatched activation still reaches Ora when session is alive.
        backend.emit(BackendSignal::Activated);
        assert_eq!(activations.load(Ordering::SeqCst), 1);

        // User binds key combo in compositor settings -> ShortcutsChanged updates state cleanly.
        backend.emit(BackendSignal::ReboundExternally {
            new_trigger: "LOGO+o".to_owned(),
        });
        let rebound = coord.status();
        assert_eq!(rebound.kind, ShortcutStatusKind::ReboundExternally);
        assert!(rebound.registered);
        assert_eq!(rebound.active_trigger.as_deref(), Some("Super+O"));

        // External removal/clearing transitions back to unbound rather than keeping stale trigger.
        backend.emit(BackendSignal::ReboundExternally {
            new_trigger: String::new(),
        });
        let cleared = coord.status();
        assert_eq!(cleared.kind, ShortcutStatusKind::RegisteredUnbound);
        assert!(!cleared.registered);
        assert_eq!(cleared.active_trigger, None);
    }

    #[test]
    fn shutdown_closes_handle_idempotently_and_blocks_subsequent_activations() {
        let backend = MockScriptedBackend::new(MockMode::ImmediateActive);
        let activations = Arc::new(AtomicUsize::new(0));
        let act = activations.clone();

        let coord = ShortcutCoordinator::new(
            backend.clone(),
            DEFAULT_SHORTCUT_DISPLAY,
            Duration::ZERO,
            Arc::new(move || {
                act.fetch_add(1, Ordering::SeqCst);
            }),
            Arc::new(|_| {}),
        );

        coord.register_once();
        assert!(!backend.was_last_handle_shut_down());

        coord.shutdown();
        coord.shutdown();
        assert!(backend.was_last_handle_shut_down());
        assert_eq!(coord.status().kind, ShortcutStatusKind::Inactive);
        assert!(!coord.status().registered);

        backend.emit(BackendSignal::Activated);
        assert_eq!(activations.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn unsupported_backend_reports_unsupported_and_never_retries_blindly() {
        let backend = Arc::new(UnsupportedBackend {
            platform: "linux",
            backend: "None".to_owned(),
            user_message: "No supported display server.".to_owned(),
        });
        let coord = ShortcutCoordinator::new(
            backend,
            DEFAULT_SHORTCUT_DISPLAY,
            Duration::ZERO,
            Arc::new(|| {}),
            Arc::new(|_| {}),
        );

        let st = coord.register_once();
        assert_eq!(st.kind, ShortcutStatusKind::UnsupportedPlatform);
        assert!(!st.registered);
        assert!(!st.can_retry);
        assert!(!st.user_message.contains("/home/"));
    }
}
