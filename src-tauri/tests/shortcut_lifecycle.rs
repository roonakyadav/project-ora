use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Barrier, Mutex};
use std::time::Duration;

use ora_tray_lib::shortcuts::{
    BackendBindingHandle, BackendSignal, BackendStartupFailure, DEFAULT_SHORTCUT_DISPLAY,
    LinuxSessionKind, ShortcutBackend, ShortcutCoordinator, ShortcutStatusKind,
    detect_linux_session_from_env, normalize_trigger_description,
};
use ora_tray_lib::window_manager::{PanelIntent, WindowManager};

struct TestHandle {
    closed: Arc<AtomicBool>,
    configure_count: Arc<AtomicUsize>,
}

impl BackendBindingHandle for TestHandle {
    fn configure(&self) -> Result<(), String> {
        self.configure_count.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }

    fn shutdown(&self) {
        self.closed.store(true, Ordering::SeqCst);
    }
}

#[derive(Clone, Copy)]
enum ScriptedOutcome {
    PortalUnavailable,
    DeniedByUser,
    AlreadyInUse,
    RegisteredActive,
    RegisteredUnbound,
}

type SignalCallback = Arc<dyn Fn(BackendSignal) + Send + Sync>;

struct ScriptedBackend {
    outcome: Mutex<ScriptedOutcome>,
    registrations: AtomicUsize,
    configure_calls: Arc<AtomicUsize>,
    handles_closed: Mutex<Vec<Arc<AtomicBool>>>,
    signal_sink: Mutex<Option<SignalCallback>>,
}

impl ScriptedBackend {
    fn new(outcome: ScriptedOutcome) -> Arc<Self> {
        Arc::new(Self {
            outcome: Mutex::new(outcome),
            registrations: AtomicUsize::new(0),
            configure_calls: Arc::new(AtomicUsize::new(0)),
            handles_closed: Mutex::new(Vec::new()),
            signal_sink: Mutex::new(None),
        })
    }

    fn set_outcome(&self, outcome: ScriptedOutcome) {
        *self.outcome.lock().unwrap() = outcome;
    }

    fn emit(&self, signal: BackendSignal) {
        let sink = self.signal_sink.lock().unwrap().clone();
        if let Some(cb) = sink {
            cb(signal);
        }
    }

    fn closed_flags(&self) -> Vec<bool> {
        self.handles_closed
            .lock()
            .unwrap()
            .iter()
            .map(|f| f.load(Ordering::SeqCst))
            .collect()
    }
}

impl ShortcutBackend for ScriptedBackend {
    fn platform_label(&self) -> &'static str {
        "linux"
    }

    fn backend_name(&self) -> &str {
        "Scripted Portal Integration Backend"
    }

    fn start_registration(
        &self,
        preferred_shortcut: &str,
        on_signal: Arc<dyn Fn(BackendSignal) + Send + Sync>,
    ) -> Result<Box<dyn BackendBindingHandle>, BackendStartupFailure> {
        self.registrations.fetch_add(1, Ordering::SeqCst);
        *self.signal_sink.lock().unwrap() = Some(on_signal.clone());

        let outcome = *self.outcome.lock().unwrap();
        match outcome {
            ScriptedOutcome::PortalUnavailable => Err(BackendStartupFailure::new(
                ShortcutStatusKind::PortalUnavailable,
                "portal_unavailable_test",
            )),
            ScriptedOutcome::DeniedByUser => Err(BackendStartupFailure::new(
                ShortcutStatusKind::DeniedByUser,
                "denied_test",
            )),
            ScriptedOutcome::AlreadyInUse => Err(BackendStartupFailure::new(
                ShortcutStatusKind::AlreadyInUse,
                "conflict_test",
            )),
            ScriptedOutcome::RegisteredActive => {
                let flag = Arc::new(AtomicBool::new(false));
                self.handles_closed.lock().unwrap().push(flag.clone());
                on_signal(BackendSignal::StatusUpdate {
                    kind: ShortcutStatusKind::Active,
                    active_trigger: Some(preferred_shortcut.to_owned()),
                    portal_action_id: Some("ai.projectora.oratray:quick-capture".to_owned()),
                    can_configure_in_portal: true,
                    user_message: None,
                });
                Ok(Box::new(TestHandle {
                    closed: flag,
                    configure_count: self.configure_calls.clone(),
                }))
            }
            ScriptedOutcome::RegisteredUnbound => {
                let flag = Arc::new(AtomicBool::new(false));
                self.handles_closed.lock().unwrap().push(flag.clone());
                on_signal(BackendSignal::StatusUpdate {
                    kind: ShortcutStatusKind::RegisteredUnbound,
                    active_trigger: None,
                    portal_action_id: Some("ai.projectora.oratray:quick-capture".to_owned()),
                    can_configure_in_portal: false,
                    user_message: None,
                });
                Ok(Box::new(TestHandle {
                    closed: flag,
                    configure_count: self.configure_calls.clone(),
                }))
            }
        }
    }
}

#[test]
fn concurrent_duplicate_registration_calls_register_exactly_once() {
    let backend = ScriptedBackend::new(ScriptedOutcome::RegisteredActive);
    let coord = ShortcutCoordinator::new(
        backend.clone(),
        DEFAULT_SHORTCUT_DISPLAY,
        Duration::ZERO,
        Arc::new(|| {}),
        Arc::new(|_| {}),
    );

    let barrier = Arc::new(Barrier::new(8));
    let mut threads = Vec::new();
    for _ in 0..8 {
        let c = coord.clone();
        let b = barrier.clone();
        threads.push(std::thread::spawn(move || {
            b.wait();
            c.register_once()
        }));
    }

    let mut saw_active = 0usize;
    for t in threads {
        let status = t.join().expect("thread join");
        assert!(
            matches!(
                status.kind,
                ShortcutStatusKind::Active | ShortcutStatusKind::WaitingForAuthorization
            ),
            "unexpected status from concurrent register_once: {:?}",
            status.kind
        );
        if status.kind == ShortcutStatusKind::Active {
            assert!(status.registered);
            saw_active += 1;
        }
    }

    assert!(saw_active >= 1, "winning caller must observe Active");
    assert_eq!(backend.registrations.load(Ordering::SeqCst), 1);
    let final_status = coord.status();
    assert_eq!(final_status.kind, ShortcutStatusKind::Active);
    assert!(final_status.registered);
    coord.shutdown();
    assert_eq!(backend.closed_flags(), vec![true]);
}

#[test]
fn portal_unavailable_conflict_recovery_and_configure_flow() {
    let backend = ScriptedBackend::new(ScriptedOutcome::PortalUnavailable);
    let statuses = Arc::new(Mutex::new(Vec::<ShortcutStatusKind>::new()));
    let statuses_clone = statuses.clone();

    let coord = ShortcutCoordinator::new(
        backend.clone(),
        DEFAULT_SHORTCUT_DISPLAY,
        Duration::ZERO,
        Arc::new(|| {}),
        Arc::new(move |status| {
            // Confirm user-facing messages never leak paths or D-Bus internals.
            assert!(!status.user_message.contains("/home/"));
            assert!(!status.user_message.contains("org.freedesktop."));
            statuses_clone.lock().unwrap().push(status.kind);
        }),
    );

    let s1 = coord.register_once();
    assert_eq!(s1.kind, ShortcutStatusKind::PortalUnavailable);
    assert!(s1.can_retry);
    assert!(!s1.registered);
    assert!(coord.configure_in_portal().is_err());

    backend.set_outcome(ScriptedOutcome::DeniedByUser);
    let s2 = coord.retry_registration();
    assert_eq!(s2.kind, ShortcutStatusKind::DeniedByUser);
    assert!(s2.can_retry);

    backend.set_outcome(ScriptedOutcome::AlreadyInUse);
    let s3 = coord.retry_registration();
    assert_eq!(s3.kind, ShortcutStatusKind::AlreadyInUse);
    assert!(s3.can_retry);

    backend.set_outcome(ScriptedOutcome::RegisteredActive);
    let s4 = coord.retry_registration();
    assert_eq!(s4.kind, ShortcutStatusKind::Active);
    assert!(s4.registered);
    assert!(s4.can_configure_in_portal);
    assert_eq!(s4.active_trigger.as_deref(), Some("Ctrl+Shift+Space"));

    coord
        .configure_in_portal()
        .expect("configure succeeds when portal v2+ active");
    assert_eq!(backend.configure_calls.load(Ordering::SeqCst), 1);

    // Calling retry_registration while already Active must preserve the working registration.
    let preserved = coord.retry_registration();
    assert_eq!(preserved.kind, ShortcutStatusKind::Active);
    assert_eq!(backend.registrations.load(Ordering::SeqCst), 4);
}

#[test]
fn compositor_unbound_portal_retries_cleanly_and_handles_external_rebind() {
    let backend = ScriptedBackend::new(ScriptedOutcome::RegisteredUnbound);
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
    assert!(!initial.registered);
    assert!(initial.listener_active);
    assert_eq!(initial.active_trigger, None);

    // Activation still routes if compositor triggers the portal action directly.
    backend.emit(BackendSignal::Activated);
    assert_eq!(activations.load(Ordering::SeqCst), 1);

    // External rebind transitions cleanly to ReboundExternally and normalizes display text.
    backend.emit(BackendSignal::ReboundExternally {
        new_trigger: "<Control><Alt>o".to_owned(),
    });
    let rebound = coord.status();
    assert_eq!(rebound.kind, ShortcutStatusKind::ReboundExternally);
    assert!(rebound.registered);
    assert_eq!(rebound.active_trigger.as_deref(), Some("Ctrl+Alt+O"));
}

#[test]
fn quick_capture_activation_respects_window_manager_exit_guard() {
    let manager = Arc::new(WindowManager::default());
    assert_eq!(manager.take_pending_intent(), PanelIntent::Home);

    let backend = ScriptedBackend::new(ScriptedOutcome::RegisteredActive);
    let mgr_for_cb = manager.clone();
    let activations = Arc::new(AtomicUsize::new(0));
    let act_count = activations.clone();

    let coord = ShortcutCoordinator::new(
        backend.clone(),
        DEFAULT_SHORTCUT_DISPLAY,
        Duration::ZERO,
        Arc::new(move || {
            if !mgr_for_cb.should_exit() {
                act_count.fetch_add(1, Ordering::SeqCst);
            }
        }),
        Arc::new(|_| {}),
    );

    coord.register_once();
    backend.emit(BackendSignal::Activated);
    assert_eq!(activations.load(Ordering::SeqCst), 1);

    manager.request_exit_flag();
    backend.emit(BackendSignal::Activated);
    assert_eq!(activations.load(Ordering::SeqCst), 1);
}

#[test]
fn session_selection_and_trigger_formatting_invariants() {
    assert_eq!(
        detect_linux_session_from_env(Some("wayland"), Some("wayland-1"), Some(":0")),
        LinuxSessionKind::Wayland
    );
    assert_eq!(
        detect_linux_session_from_env(Some("x11"), None, Some(":0")),
        LinuxSessionKind::X11
    );
    assert_eq!(
        normalize_trigger_description("CTRL+SHIFT+space"),
        Some("Ctrl+Shift+Space".to_owned())
    );
    assert_eq!(normalize_trigger_description(""), None);
}
