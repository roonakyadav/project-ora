use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

use tauri::{
    AppHandle, CloseRequestApi, Emitter, Manager, Rect, Runtime, WebviewUrl, WebviewWindow,
    WebviewWindowBuilder,
};

use crate::platform::present_panel_window;

pub const MAIN_WINDOW_LABEL: &str = "main";
pub const PANEL_TITLE: &str = "Ora";
pub const PANEL_DEFAULT_WIDTH: f64 = 400.0;
pub const PANEL_DEFAULT_HEIGHT: f64 = 540.0;
pub const PANEL_MIN_WIDTH: f64 = 360.0;
pub const PANEL_MIN_HEIGHT: f64 = 460.0;
pub const PANEL_MAX_WIDTH: f64 = 440.0;
pub const PANEL_MAX_HEIGHT: f64 = 600.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PanelIntent {
    #[default]
    Home,
    QuickCapture,
}

impl PanelIntent {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Home => "home",
            Self::QuickCapture => "quick-capture",
        }
    }

    fn merge(self, incoming: Self) -> Self {
        match (self, incoming) {
            (Self::QuickCapture, _) | (_, Self::QuickCapture) => Self::QuickCapture,
            _ => Self::Home,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum PanelLifecycle {
    #[default]
    Idle,
    Creating {
        seq: u64,
        intent: PanelIntent,
        dismiss_after_create: bool,
    },
    Open,
    Destroying {
        reopen: Option<PanelIntent>,
    },
    Quitting,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StateAction {
    None,
    SpawnCreate { seq: u64 },
    FocusExisting { emit_quick_capture: bool },
    DestroyExisting,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CreateCompleteAction {
    ShowAndFocus { intent: PanelIntent },
    DestroyImmediately,
    DestroyAndKeepQuitting,
}

#[derive(Debug, Default)]
struct PanelStateMachine {
    lifecycle: PanelLifecycle,
    next_seq: u64,
    pending_intent: Option<PanelIntent>,
}

impl PanelStateMachine {
    fn request_open(&mut self, incoming: PanelIntent) -> StateAction {
        match &mut self.lifecycle {
            PanelLifecycle::Idle => {
                self.next_seq += 1;
                let seq = self.next_seq;
                self.lifecycle = PanelLifecycle::Creating {
                    seq,
                    intent: incoming,
                    dismiss_after_create: false,
                };
                self.pending_intent = Some(incoming);
                StateAction::SpawnCreate { seq }
            }
            PanelLifecycle::Creating {
                intent,
                dismiss_after_create,
                ..
            } => {
                let merged = intent.merge(incoming);
                *intent = merged;
                *dismiss_after_create = false;
                self.pending_intent = Some(merged);
                StateAction::None
            }
            PanelLifecycle::Open => {
                let emit_quick_capture = incoming == PanelIntent::QuickCapture;
                self.pending_intent = None;
                StateAction::FocusExisting { emit_quick_capture }
            }
            PanelLifecycle::Destroying { reopen } => {
                let merged = reopen.map_or(incoming, |cur| cur.merge(incoming));
                *reopen = Some(merged);
                StateAction::None
            }
            PanelLifecycle::Quitting => StateAction::None,
        }
    }

    fn request_toggle(&mut self, existing_is_focused: bool) -> StateAction {
        match &mut self.lifecycle {
            PanelLifecycle::Idle => self.request_open(PanelIntent::Home),
            PanelLifecycle::Creating {
                dismiss_after_create,
                ..
            } => {
                // Coalesce rapid repeated tray clicks while WebView initialization is underway.
                *dismiss_after_create = false;
                StateAction::None
            }
            PanelLifecycle::Open => {
                if existing_is_focused {
                    self.lifecycle = PanelLifecycle::Destroying { reopen: None };
                    self.pending_intent = None;
                    StateAction::DestroyExisting
                } else {
                    self.pending_intent = None;
                    StateAction::FocusExisting {
                        emit_quick_capture: false,
                    }
                }
            }
            PanelLifecycle::Destroying { reopen } => {
                if reopen.is_none() {
                    *reopen = Some(PanelIntent::Home);
                }
                StateAction::None
            }
            PanelLifecycle::Quitting => StateAction::None,
        }
    }

    fn request_dismiss(&mut self) -> StateAction {
        match &mut self.lifecycle {
            PanelLifecycle::Idle => {
                self.pending_intent = None;
                StateAction::None
            }
            PanelLifecycle::Creating {
                dismiss_after_create,
                ..
            } => {
                *dismiss_after_create = true;
                self.pending_intent = None;
                StateAction::None
            }
            PanelLifecycle::Open => {
                self.lifecycle = PanelLifecycle::Destroying { reopen: None };
                self.pending_intent = None;
                StateAction::DestroyExisting
            }
            PanelLifecycle::Destroying { reopen } => {
                *reopen = None;
                self.pending_intent = None;
                StateAction::None
            }
            PanelLifecycle::Quitting => StateAction::None,
        }
    }

    fn on_close_requested(&mut self) -> (bool, StateAction) {
        match self.lifecycle {
            PanelLifecycle::Quitting | PanelLifecycle::Idle => (false, StateAction::None),
            PanelLifecycle::Creating { .. } | PanelLifecycle::Open => {
                self.lifecycle = PanelLifecycle::Destroying { reopen: None };
                self.pending_intent = None;
                (true, StateAction::DestroyExisting)
            }
            PanelLifecycle::Destroying { .. } => (true, StateAction::None),
        }
    }

    fn on_create_succeeded(&mut self, finished_seq: u64) -> CreateCompleteAction {
        match self.lifecycle {
            PanelLifecycle::Creating {
                seq,
                intent,
                dismiss_after_create,
            } if seq == finished_seq => {
                if dismiss_after_create {
                    self.lifecycle = PanelLifecycle::Destroying { reopen: None };
                    self.pending_intent = None;
                    CreateCompleteAction::DestroyImmediately
                } else {
                    self.lifecycle = PanelLifecycle::Open;
                    self.pending_intent = Some(intent);
                    CreateCompleteAction::ShowAndFocus { intent }
                }
            }
            PanelLifecycle::Quitting => CreateCompleteAction::DestroyAndKeepQuitting,
            _ => CreateCompleteAction::DestroyImmediately,
        }
    }

    fn on_create_failed(&mut self, failed_seq: u64) {
        if let PanelLifecycle::Creating { seq, .. } = self.lifecycle
            && seq == failed_seq
        {
            self.lifecycle = PanelLifecycle::Idle;
            self.pending_intent = None;
        }
    }

    fn on_window_destroyed(&mut self) -> StateAction {
        match self.lifecycle {
            PanelLifecycle::Quitting => StateAction::None,
            PanelLifecycle::Destroying { reopen } => {
                self.lifecycle = PanelLifecycle::Idle;
                if let Some(intent) = reopen {
                    self.request_open(intent)
                } else {
                    self.pending_intent = None;
                    StateAction::None
                }
            }
            PanelLifecycle::Open | PanelLifecycle::Idle => {
                self.lifecycle = PanelLifecycle::Idle;
                self.pending_intent = None;
                StateAction::None
            }
            PanelLifecycle::Creating {
                dismiss_after_create,
                ..
            } => {
                if dismiss_after_create {
                    self.lifecycle = PanelLifecycle::Idle;
                    self.pending_intent = None;
                }
                StateAction::None
            }
        }
    }

    fn on_destroy_failed_and_absent(&mut self) -> StateAction {
        if let PanelLifecycle::Destroying { .. } = self.lifecycle {
            return self.on_window_destroyed();
        }
        StateAction::None
    }

    fn request_quit(&mut self) -> bool {
        let should_destroy_window = matches!(
            self.lifecycle,
            PanelLifecycle::Open | PanelLifecycle::Destroying { .. }
        );
        self.lifecycle = PanelLifecycle::Quitting;
        self.pending_intent = None;
        should_destroy_window
    }

    fn take_pending_intent(&mut self) -> PanelIntent {
        self.pending_intent.take().unwrap_or(PanelIntent::Home)
    }
}

#[derive(Default)]
struct WindowManagerInner {
    machine: PanelStateMachine,
    tray_rect: Option<Rect>,
}

/// Coordinates lazy WebView creation and destruction so idle tray usage avoids keeping WebKit alive.
#[derive(Default)]
pub struct WindowManager {
    inner: Mutex<WindowManagerInner>,
    should_exit: AtomicBool,
}

impl WindowManager {
    pub fn should_exit(&self) -> bool {
        self.should_exit.load(Ordering::Acquire)
    }

    pub fn request_exit_flag(&self) {
        self.should_exit.store(true, Ordering::Release);
    }

    pub fn open_panel<R: Runtime>(
        &self,
        app: &AppHandle<R>,
        intent: PanelIntent,
        tray_rect: Option<Rect>,
    ) {
        if self.should_exit() {
            return;
        }

        let (action, latest_rect) = {
            let mut inner = self.inner.lock().expect("window manager lock poisoned");
            if let Some(rect) = tray_rect {
                inner.tray_rect = Some(rect);
            }
            let action = inner.machine.request_open(intent);
            (action, inner.tray_rect)
        };

        self.execute_action(app, action, latest_rect);
    }

    pub fn toggle_panel<R: Runtime>(&self, app: &AppHandle<R>, tray_rect: Option<Rect>) {
        if self.should_exit() {
            return;
        }

        // Check focus outside the mutex to avoid holding state locks across window IPC queries.
        let existing_is_focused = app
            .get_webview_window(MAIN_WINDOW_LABEL)
            .map(|w| w.is_visible().unwrap_or(false) && w.is_focused().unwrap_or(false))
            .unwrap_or(false);

        let (action, latest_rect) = {
            let mut inner = self.inner.lock().expect("window manager lock poisoned");
            if let Some(rect) = tray_rect {
                inner.tray_rect = Some(rect);
            }
            let action = inner.machine.request_toggle(existing_is_focused);
            (action, inner.tray_rect)
        };

        self.execute_action(app, action, latest_rect);
    }

    pub fn dismiss_panel<R: Runtime>(&self, app: &AppHandle<R>) {
        let (action, latest_rect) = {
            let mut inner = self.inner.lock().expect("window manager lock poisoned");
            let action = inner.machine.request_dismiss();
            (action, inner.tray_rect)
        };

        self.execute_action(app, action, latest_rect);
    }

    pub fn handle_close_requested<R: Runtime>(&self, app: &AppHandle<R>, api: &CloseRequestApi) {
        if self.should_exit() {
            return;
        }

        let (prevent_close, action, latest_rect) = {
            let mut inner = self.inner.lock().expect("window manager lock poisoned");
            let (prevent, action) = inner.machine.on_close_requested();
            (prevent, action, inner.tray_rect)
        };

        if prevent_close {
            api.prevent_close();
        }
        self.execute_action(app, action, latest_rect);
    }

    pub fn handle_window_destroyed<R: Runtime>(&self, app: &AppHandle<R>) {
        let (action, latest_rect) = {
            let mut inner = self.inner.lock().expect("window manager lock poisoned");
            let action = inner.machine.on_window_destroyed();
            (action, inner.tray_rect)
        };

        // Reclaim free allocator pages after destroying the lazy WebView.
        // Never terminate WebKit children or touch live objects; malloc_trim
        // only releases unused glibc heap pages and is safe across threads.
        #[cfg(all(target_os = "linux", target_env = "gnu"))]
        if action == StateAction::None && !self.should_exit() {
            tauri::async_runtime::spawn_blocking(|| unsafe {
                libc::malloc_trim(0);
            });
        }

        self.execute_action(app, action, latest_rect);
    }

    pub fn take_pending_intent(&self) -> PanelIntent {
        let mut inner = self.inner.lock().expect("window manager lock poisoned");
        inner.machine.take_pending_intent()
    }

    pub fn quit<R: Runtime>(&self, app: &AppHandle<R>) {
        self.request_exit_flag();

        let should_destroy_window = {
            let mut inner = self.inner.lock().expect("window manager lock poisoned");
            inner.machine.request_quit()
        };

        if should_destroy_window && let Some(window) = app.get_webview_window(MAIN_WINDOW_LABEL) {
            let _ = window.destroy();
        }

        if let Some(shortcut_service) = app.try_state::<crate::shortcuts::ShortcutService>() {
            shortcut_service.shutdown();
        }

        if let Some(promise_service) = app.try_state::<crate::services::PromiseService>() {
            promise_service.shutdown();
        }

        app.exit(0);
    }

    fn execute_action<R: Runtime>(
        &self,
        app: &AppHandle<R>,
        action: StateAction,
        tray_rect: Option<Rect>,
    ) {
        match action {
            StateAction::None => {}
            StateAction::SpawnCreate { seq } => {
                spawn_create_panel(app.clone(), seq);
            }
            StateAction::FocusExisting { emit_quick_capture } => {
                if let Some(window) = app.get_webview_window(MAIN_WINDOW_LABEL) {
                    present_panel_window(&window, tray_rect);
                    let _ = app.emit_to(MAIN_WINDOW_LABEL, "ora://panel-shown", ());
                    if emit_quick_capture {
                        let _ = app.emit_to(MAIN_WINDOW_LABEL, "ora://open-quick-capture", ());
                    }
                } else {
                    // Recover cleanly if the OS tore down the window before the state update.
                    let retry_action = {
                        let mut inner = self.inner.lock().expect("window manager lock poisoned");
                        let _ = inner.machine.on_window_destroyed();
                        let next_intent = if emit_quick_capture {
                            PanelIntent::QuickCapture
                        } else {
                            PanelIntent::Home
                        };
                        inner.machine.request_open(next_intent)
                    };
                    self.execute_action(app, retry_action, tray_rect);
                }
            }
            StateAction::DestroyExisting => {
                self.dispatch_destroy(app);
            }
        }
    }

    fn dispatch_destroy<R: Runtime>(&self, app: &AppHandle<R>) {
        let destroy_err = match app.get_webview_window(MAIN_WINDOW_LABEL) {
            Some(window) => window.destroy().err(),
            None => None,
        };

        if destroy_err.is_some() || app.get_webview_window(MAIN_WINDOW_LABEL).is_none() {
            let (followup, rect) = {
                let mut inner = self.inner.lock().expect("window manager lock poisoned");
                let action = inner.machine.on_destroy_failed_and_absent();
                (action, inner.tray_rect)
            };
            self.execute_action(app, followup, rect);
        }
    }
}

fn spawn_create_panel<R: Runtime>(app: AppHandle<R>, seq: u64) {
    // Tauri documents a WebView2 deadlock when calling WebviewWindowBuilder::build()
    // synchronously inside tray/window callbacks or sync commands on Windows.
    tauri::async_runtime::spawn(async move {
        let builder_app = app.clone();
        let build_result =
            tauri::async_runtime::spawn_blocking(move || build_main_webview_window(&builder_app))
                .await;

        let window = match build_result {
            Ok(Ok(window)) => window,
            Ok(Err(err)) => {
                eprintln!("[ora] failed to create lazy main panel window: {err}");
                let state = app.state::<crate::AppState>();
                let mut inner = state
                    .window_manager()
                    .inner
                    .lock()
                    .expect("window manager lock poisoned");
                inner.machine.on_create_failed(seq);
                return;
            }
            Err(join_err) => {
                eprintln!("[ora] lazy window build task panicked or canceled: {join_err}");
                let state = app.state::<crate::AppState>();
                let mut inner = state
                    .window_manager()
                    .inner
                    .lock()
                    .expect("window manager lock poisoned");
                inner.machine.on_create_failed(seq);
                return;
            }
        };

        let state = app.state::<crate::AppState>();
        let manager = state.window_manager();
        let (complete_action, latest_rect) = {
            let mut inner = manager.inner.lock().expect("window manager lock poisoned");
            (inner.machine.on_create_succeeded(seq), inner.tray_rect)
        };

        match complete_action {
            CreateCompleteAction::ShowAndFocus { intent } => {
                present_panel_window(&window, latest_rect);
                let _ = app.emit_to(MAIN_WINDOW_LABEL, "ora://panel-shown", ());
                if intent == PanelIntent::QuickCapture {
                    let _ = app.emit_to(MAIN_WINDOW_LABEL, "ora://open-quick-capture", ());
                }
            }
            CreateCompleteAction::DestroyImmediately
            | CreateCompleteAction::DestroyAndKeepQuitting => {
                if window.destroy().is_err() {
                    let mut inner = manager.inner.lock().expect("window manager lock poisoned");
                    let _ = inner.machine.on_destroy_failed_and_absent();
                }
            }
        }
    });
}

fn build_main_webview_window<R: Runtime>(app: &AppHandle<R>) -> tauri::Result<WebviewWindow<R>> {
    let mut builder =
        WebviewWindowBuilder::new(app, MAIN_WINDOW_LABEL, WebviewUrl::App("index.html".into()))
            .title(PANEL_TITLE)
            .inner_size(PANEL_DEFAULT_WIDTH, PANEL_DEFAULT_HEIGHT)
            .min_inner_size(PANEL_MIN_WIDTH, PANEL_MIN_HEIGHT)
            .max_inner_size(PANEL_MAX_WIDTH, PANEL_MAX_HEIGHT)
            .resizable(true)
            .visible(false)
            .center()
            .skip_taskbar(true);

    if let Ok(local_dir) = app.path().app_local_data_dir() {
        builder = builder.data_directory(local_dir.join("webview"));
    }

    builder.build()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn concurrent_open_requests_coalesce_without_duplicate_create() {
        let mut machine = PanelStateMachine::default();

        assert_eq!(
            machine.request_open(PanelIntent::Home),
            StateAction::SpawnCreate { seq: 1 }
        );
        assert_eq!(
            machine.request_open(PanelIntent::QuickCapture),
            StateAction::None
        );
        assert_eq!(machine.request_toggle(false), StateAction::None);

        assert_eq!(
            machine.on_create_succeeded(1),
            CreateCompleteAction::ShowAndFocus {
                intent: PanelIntent::QuickCapture
            }
        );
        assert_eq!(machine.take_pending_intent(), PanelIntent::QuickCapture);
        assert_eq!(machine.take_pending_intent(), PanelIntent::Home);
    }

    #[test]
    fn dismiss_during_create_destroys_on_completion_and_returns_idle() {
        let mut machine = PanelStateMachine::default();

        assert_eq!(
            machine.request_open(PanelIntent::Home),
            StateAction::SpawnCreate { seq: 1 }
        );
        assert_eq!(machine.request_dismiss(), StateAction::None);
        assert_eq!(
            machine.on_create_succeeded(1),
            CreateCompleteAction::DestroyImmediately
        );
        assert_eq!(machine.on_window_destroyed(), StateAction::None);
        assert_eq!(machine.lifecycle, PanelLifecycle::Idle);
    }

    #[test]
    fn open_while_destroying_queues_reopen_after_destroyed_event() {
        let mut machine = PanelStateMachine::default();

        assert_eq!(
            machine.request_open(PanelIntent::Home),
            StateAction::SpawnCreate { seq: 1 }
        );
        assert_eq!(
            machine.on_create_succeeded(1),
            CreateCompleteAction::ShowAndFocus {
                intent: PanelIntent::Home
            }
        );
        assert_eq!(machine.request_dismiss(), StateAction::DestroyExisting);
        assert_eq!(
            machine.request_open(PanelIntent::QuickCapture),
            StateAction::None
        );
        assert_eq!(
            machine.on_window_destroyed(),
            StateAction::SpawnCreate { seq: 2 }
        );
        assert_eq!(
            machine.on_create_succeeded(2),
            CreateCompleteAction::ShowAndFocus {
                intent: PanelIntent::QuickCapture
            }
        );
    }

    #[test]
    fn quit_during_creation_forces_immediate_destruction_without_showing() {
        let mut machine = PanelStateMachine::default();

        assert_eq!(
            machine.request_open(PanelIntent::Home),
            StateAction::SpawnCreate { seq: 1 }
        );
        assert!(!machine.request_quit());
        assert_eq!(
            machine.on_create_succeeded(1),
            CreateCompleteAction::DestroyAndKeepQuitting
        );
        assert_eq!(machine.on_window_destroyed(), StateAction::None);
        assert_eq!(machine.lifecycle, PanelLifecycle::Quitting);
        assert_eq!(machine.request_open(PanelIntent::Home), StateAction::None);
    }

    #[test]
    fn close_requested_prevents_default_close_and_triggers_destroy_lifecycle() {
        let mut machine = PanelStateMachine::default();

        assert_eq!(
            machine.request_open(PanelIntent::Home),
            StateAction::SpawnCreate { seq: 1 }
        );
        assert_eq!(
            machine.on_create_succeeded(1),
            CreateCompleteAction::ShowAndFocus {
                intent: PanelIntent::Home
            }
        );

        assert_eq!(
            machine.on_close_requested(),
            (true, StateAction::DestroyExisting)
        );
        // Duplicate CloseRequested while already destroying does not re-dispatch destroy.
        assert_eq!(machine.on_close_requested(), (true, StateAction::None));
        assert_eq!(machine.on_window_destroyed(), StateAction::None);
        assert_eq!(machine.lifecycle, PanelLifecycle::Idle);
    }

    #[test]
    fn toggle_focus_dismisses_and_toggle_unfocused_focuses() {
        let mut machine = PanelStateMachine::default();

        assert_eq!(
            machine.request_toggle(false),
            StateAction::SpawnCreate { seq: 1 }
        );
        let _ = machine.on_create_succeeded(1);

        assert_eq!(
            machine.request_toggle(false),
            StateAction::FocusExisting {
                emit_quick_capture: false
            }
        );
        assert_eq!(machine.request_toggle(true), StateAction::DestroyExisting);
        assert_eq!(machine.on_window_destroyed(), StateAction::None);
        assert_eq!(
            machine.request_toggle(false),
            StateAction::SpawnCreate { seq: 2 }
        );
    }

    #[test]
    fn quick_capture_shortcut_routes_safely_across_creating_open_and_destroying() {
        let mut machine = PanelStateMachine::default();

        // Activation from Idle spawns one WebView create with QuickCapture intent.
        assert_eq!(
            machine.request_open(PanelIntent::QuickCapture),
            StateAction::SpawnCreate { seq: 1 }
        );

        // Rapid second activation while Creating does NOT spawn a duplicate window.
        assert_eq!(
            machine.request_open(PanelIntent::QuickCapture),
            StateAction::None
        );

        assert_eq!(
            machine.on_create_succeeded(1),
            CreateCompleteAction::ShowAndFocus {
                intent: PanelIntent::QuickCapture
            }
        );
        assert_eq!(machine.take_pending_intent(), PanelIntent::QuickCapture);

        // Activation while Open focuses existing window and emits quick-capture without re-creating.
        assert_eq!(
            machine.request_open(PanelIntent::QuickCapture),
            StateAction::FocusExisting {
                emit_quick_capture: true
            }
        );

        // Activation mid-destroy queues automatic reopen straight into Quick Capture.
        assert_eq!(machine.request_dismiss(), StateAction::DestroyExisting);
        assert_eq!(
            machine.request_open(PanelIntent::QuickCapture),
            StateAction::None
        );
        assert_eq!(
            machine.on_window_destroyed(),
            StateAction::SpawnCreate { seq: 2 }
        );
        assert_eq!(
            machine.on_create_succeeded(2),
            CreateCompleteAction::ShowAndFocus {
                intent: PanelIntent::QuickCapture
            }
        );
        assert_eq!(machine.take_pending_intent(), PanelIntent::QuickCapture);
    }
}
