use std::str::FromStr;
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

use ashpd::desktop::global_shortcuts::{BindShortcutsOptions, GlobalShortcuts, NewShortcut};
use ashpd::desktop::{CreateSessionOptions, ResponseError};
use ashpd::{AppID, PortalError};
use futures_util::StreamExt;
use tokio::sync::{mpsc as tokio_mpsc, oneshot};

use super::{
    BackendBindingHandle, BackendSignal, BackendStartupFailure, QUICK_CAPTURE_ACTION_ID,
    QUICK_CAPTURE_DESCRIPTION, ShortcutBackend, ShortcutStatusKind, normalize_trigger_description,
};

const APP_ID: &str = "ai.projectora.oratray";
const PORTAL_CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
const PORTAL_CLOSE_TIMEOUT: Duration = Duration::from_millis(450);

/// Linux Wayland backend using `org.freedesktop.portal.GlobalShortcuts` via `ashpd`.
pub struct WaylandShortcutBackend;

impl ShortcutBackend for WaylandShortcutBackend {
    fn platform_label(&self) -> &'static str {
        "linux"
    }

    fn backend_name(&self) -> &'static str {
        "XDG Desktop Portal (GlobalShortcuts)"
    }

    fn start_registration(
        &self,
        preferred_shortcut: &str,
        on_signal: Arc<dyn Fn(BackendSignal) + Send + Sync>,
    ) -> Result<Box<dyn BackendBindingHandle>, BackendStartupFailure> {
        let (cancel_tx, cancel_rx) = oneshot::channel::<()>();
        let (configure_tx, configure_rx) = tokio_mpsc::channel::<()>(2);
        let (done_tx, done_rx) = mpsc::sync_channel::<()>(1);

        let preferred_owned = preferred_shortcut.to_owned();
        tauri::async_runtime::spawn(async move {
            run_portal_session(preferred_owned, on_signal, cancel_rx, configure_rx).await;
            let _ = done_tx.send(());
        });

        Ok(Box::new(WaylandHandle {
            cancel_tx: Mutex::new(Some(cancel_tx)),
            done_rx: Mutex::new(Some(done_rx)),
            configure_tx,
        }))
    }
}

struct WaylandHandle {
    cancel_tx: Mutex<Option<oneshot::Sender<()>>>,
    done_rx: Mutex<Option<mpsc::Receiver<()>>>,
    configure_tx: tokio_mpsc::Sender<()>,
}

impl BackendBindingHandle for WaylandHandle {
    fn configure(&self) -> Result<(), String> {
        self.configure_tx
            .try_send(())
            .map_err(|_| "Shortcut configuration request could not be queued.".to_owned())
    }

    fn shutdown(&self) {
        if let Some(tx) = self
            .cancel_tx
            .lock()
            .expect("wayland cancel lock poisoned")
            .take()
        {
            let _ = tx.send(());
        }
        if let Some(rx) = self
            .done_rx
            .lock()
            .expect("wayland done lock poisoned")
            .take()
        {
            let _ = rx.recv_timeout(PORTAL_CLOSE_TIMEOUT);
        }
    }
}

async fn run_portal_session(
    preferred_shortcut: String,
    on_signal: Arc<dyn Fn(BackendSignal) + Send + Sync>,
    mut cancel_rx: oneshot::Receiver<()>,
    mut configure_rx: tokio_mpsc::Receiver<()>,
) {
    let conn = match tokio::time::timeout(
        PORTAL_CONNECT_TIMEOUT,
        ashpd::zbus::Connection::session(),
    )
    .await
    {
        Ok(Ok(conn)) => conn,
        Ok(Err(err)) => {
            eprintln!("[ora] wayland session bus connection failed ({err})");
            on_signal(BackendSignal::StatusUpdate {
                kind: ShortcutStatusKind::PortalUnavailable,
                active_trigger: None,
                portal_action_id: None,
                can_configure_in_portal: false,
                user_message: None,
            });
            return;
        }
        Err(_) => {
            eprintln!("[ora] wayland session bus connection timed out");
            on_signal(BackendSignal::StatusUpdate {
                kind: ShortcutStatusKind::PortalUnavailable,
                active_trigger: None,
                portal_action_id: None,
                can_configure_in_portal: false,
                user_message: None,
            });
            return;
        }
    };

    // Best-effort host app ID registration so unsandboxed runs map to `ai.projectora.oratray`
    // whenever a matching desktop entry is installed on the host.
    let registered_app_id = register_host_app_best_effort(&conn).await;
    let action_label = if registered_app_id {
        format!("{APP_ID}:{QUICK_CAPTURE_ACTION_ID}")
    } else {
        QUICK_CAPTURE_ACTION_ID.to_owned()
    };

    let portal = match tokio::time::timeout(
        PORTAL_CONNECT_TIMEOUT,
        GlobalShortcuts::with_connection(conn),
    )
    .await
    {
        Ok(Ok(portal)) => portal,
        Ok(Err(err)) => {
            let (kind, code) = classify_ashpd_error(&err);
            eprintln!("[ora] GlobalShortcuts proxy init failed (code={code})");
            on_signal(BackendSignal::StatusUpdate {
                kind,
                active_trigger: None,
                portal_action_id: None,
                can_configure_in_portal: false,
                user_message: None,
            });
            return;
        }
        Err(_) => {
            eprintln!("[ora] GlobalShortcuts proxy init timed out");
            on_signal(BackendSignal::StatusUpdate {
                kind: ShortcutStatusKind::PortalUnavailable,
                active_trigger: None,
                portal_action_id: None,
                can_configure_in_portal: false,
                user_message: None,
            });
            return;
        }
    };

    let portal_version = portal.version();
    let supports_configure = portal_version >= 2;

    let session = match tokio::time::timeout(
        PORTAL_CONNECT_TIMEOUT,
        portal.create_session(CreateSessionOptions::default()),
    )
    .await
    {
        Ok(Ok(session)) => session,
        Ok(Err(err)) => {
            let (kind, code) = classify_ashpd_error(&err);
            eprintln!("[ora] GlobalShortcuts CreateSession failed (code={code})");
            on_signal(BackendSignal::StatusUpdate {
                kind,
                active_trigger: None,
                portal_action_id: None,
                can_configure_in_portal: false,
                user_message: None,
            });
            return;
        }
        Err(_) => {
            eprintln!("[ora] GlobalShortcuts CreateSession timed out");
            on_signal(BackendSignal::StatusUpdate {
                kind: ShortcutStatusKind::PortalUnavailable,
                active_trigger: None,
                portal_action_id: None,
                can_configure_in_portal: false,
                user_message: None,
            });
            return;
        }
    };

    let session_path = serde_json::to_value(&session)
        .ok()
        .and_then(|val| val.as_str().map(str::to_owned));

    // Subscribe to signals before invoking BindShortcuts to eliminate race windows.
    let activated_stream = match portal.receive_activated().await {
        Ok(stream) => stream,
        Err(err) => {
            let (kind, code) = classify_ashpd_error(&err);
            eprintln!("[ora] GlobalShortcuts Activated stream subscribe failed (code={code})");
            on_signal(BackendSignal::StatusUpdate {
                kind,
                active_trigger: None,
                portal_action_id: None,
                can_configure_in_portal: false,
                user_message: None,
            });
            let _ = tokio::time::timeout(PORTAL_CLOSE_TIMEOUT, session.close()).await;
            return;
        }
    };

    let shortcuts_changed_stream = portal.receive_shortcuts_changed().await.ok();
    let session_closed_stream = session.receive_closed().await.ok();

    let preferred_xdg = to_xdg_trigger(&preferred_shortcut);
    let shortcut = NewShortcut::new(QUICK_CAPTURE_ACTION_ID, QUICK_CAPTURE_DESCRIPTION)
        .preferred_trigger(preferred_xdg.as_str());

    let shortcuts_to_bind = [shortcut];

    // Keep parent_window empty (`None`) so headless tray startup never forces eager WebView creation.
    let bind_future = portal.bind_shortcuts(
        &session,
        &shortcuts_to_bind,
        None,
        BindShortcutsOptions::default(),
    );

    let bind_result = tokio::select! {
        res = bind_future => res,
        _ = &mut cancel_rx => {
            let _ = tokio::time::timeout(PORTAL_CLOSE_TIMEOUT, session.close()).await;
            return;
        }
    };

    let response = match bind_result {
        Ok(req) => match req.response() {
            Ok(resp) => resp,
            Err(err) => {
                let (kind, code) = classify_ashpd_error(&err);
                eprintln!("[ora] GlobalShortcuts BindShortcuts response error (code={code})");
                on_signal(BackendSignal::StatusUpdate {
                    kind,
                    active_trigger: None,
                    portal_action_id: None,
                    can_configure_in_portal: false,
                    user_message: None,
                });
                let _ = tokio::time::timeout(PORTAL_CLOSE_TIMEOUT, session.close()).await;
                return;
            }
        },
        Err(err) => {
            let (kind, code) = classify_ashpd_error(&err);
            eprintln!("[ora] GlobalShortcuts BindShortcuts call failed (code={code})");
            on_signal(BackendSignal::StatusUpdate {
                kind,
                active_trigger: None,
                portal_action_id: None,
                can_configure_in_portal: false,
                user_message: None,
            });
            let _ = tokio::time::timeout(PORTAL_CLOSE_TIMEOUT, session.close()).await;
            return;
        }
    };

    let Some(bound) = response
        .shortcuts()
        .iter()
        .find(|s| s.id() == QUICK_CAPTURE_ACTION_ID)
    else {
        eprintln!("[ora] GlobalShortcuts BindShortcuts returned no matching bound shortcut");
        on_signal(BackendSignal::StatusUpdate {
            kind: ShortcutStatusKind::AlreadyInUse,
            active_trigger: None,
            portal_action_id: None,
            can_configure_in_portal: false,
            user_message: Some(
                "Compositor did not bind the shortcut. It may already be in use or left unassigned during authorization.".to_owned(),
            ),
        });
        let _ = tokio::time::timeout(PORTAL_CLOSE_TIMEOUT, session.close()).await;
        return;
    };

    let normalized_trigger = normalize_trigger_description(bound.trigger_description());
    match normalized_trigger {
        Some(trigger) => {
            on_signal(BackendSignal::StatusUpdate {
                kind: ShortcutStatusKind::Active,
                active_trigger: Some(trigger),
                portal_action_id: Some(action_label.clone()),
                can_configure_in_portal: supports_configure,
                user_message: None,
            });
        }
        None => {
            // Compositors such as Hyprland (xdg-desktop-portal-hyprland 1.4.x) register the action
            // cleanly and leave physical key assignment to compositor `global` binds.
            on_signal(BackendSignal::StatusUpdate {
                kind: ShortcutStatusKind::RegisteredUnbound,
                active_trigger: None,
                portal_action_id: Some(action_label.clone()),
                can_configure_in_portal: supports_configure,
                user_message: None,
            });
        }
    }

    tokio::pin!(activated_stream);

    let mut changed_ended = shortcuts_changed_stream.is_none();
    let mut changed_stream_box = shortcuts_changed_stream.map(Box::pin);
    let mut closed_ended = session_closed_stream.is_none();
    let mut closed_stream_box = session_closed_stream.map(Box::pin);

    loop {
        tokio::select! {
            event = activated_stream.next() => {
                match event {
                    Some(act) => {
                        if matches_session(session_path.as_deref(), act.session_handle().as_str())
                            && act.shortcut_id() == QUICK_CAPTURE_ACTION_ID
                        {
                            on_signal(BackendSignal::Activated);
                        }
                    }
                    None => {
                        eprintln!("[ora] Wayland GlobalShortcuts Activated stream ended");
                        on_signal(BackendSignal::StatusUpdate {
                            kind: ShortcutStatusKind::PortalUnavailable,
                            active_trigger: None,
                            portal_action_id: None,
                            can_configure_in_portal: false,
                            user_message: Some("GlobalShortcuts portal connection ended unexpectedly. Retry to reconnect.".to_owned()),
                        });
                        break;
                    }
                }
            }
            event = next_optional(&mut changed_stream_box), if !changed_ended => {
                match event {
                    Some(changed) => {
                        if matches_session(session_path.as_deref(), changed.session_handle().as_str()) {
                            let updated = changed
                                .shortcuts()
                                .iter()
                                .find(|s| s.id() == QUICK_CAPTURE_ACTION_ID);
                            match updated {
                                Some(shortcut_info) => {
                                    on_signal(BackendSignal::ReboundExternally {
                                        new_trigger: shortcut_info.trigger_description().to_owned(),
                                    });
                                }
                                None => {
                                    on_signal(BackendSignal::UnboundExternally {
                                        reason: "Quick Capture shortcut was removed or cleared in compositor settings.".to_owned(),
                                    });
                                }
                            }
                        }
                    }
                    None => {
                        changed_ended = true;
                    }
                }
            }
            closed = next_optional(&mut closed_stream_box), if !closed_ended => {
                match closed {
                    Some(_) => {
                        eprintln!("[ora] GlobalShortcuts portal session closed by desktop portal");
                        on_signal(BackendSignal::StatusUpdate {
                            kind: ShortcutStatusKind::PortalUnavailable,
                            active_trigger: None,
                            portal_action_id: None,
                            can_configure_in_portal: false,
                            user_message: Some("GlobalShortcuts portal session was closed by the desktop environment.".to_owned()),
                        });
                        break;
                    }
                    None => {
                        closed_ended = true;
                    }
                }
            }
            maybe_req = configure_rx.recv() => {
                if maybe_req.is_some()
                    && supports_configure
                    && let Err(err) = portal
                        .configure_shortcuts(&session, None, Default::default())
                        .await
                {
                    let (_kind, code) = classify_ashpd_error(&err);
                    eprintln!("[ora] GlobalShortcuts ConfigureShortcuts failed (code={code})");
                }
            }
            _ = &mut cancel_rx => {
                break;
            }
        }
    }

    let _ = tokio::time::timeout(PORTAL_CLOSE_TIMEOUT, session.close()).await;
}

async fn next_optional<S, T>(stream_opt: &mut Option<std::pin::Pin<Box<S>>>) -> Option<T>
where
    S: futures_util::Stream<Item = T> + ?Sized,
{
    match stream_opt {
        Some(stream) => stream.next().await,
        None => std::future::pending().await,
    }
}

async fn register_host_app_best_effort(conn: &ashpd::zbus::Connection) -> bool {
    let Ok(app_id) = AppID::from_str(APP_ID) else {
        return false;
    };
    ashpd::register_host_app_with_connection(conn.clone(), app_id)
        .await
        .is_ok()
}

fn matches_session(expected: Option<&str>, event_path: &str) -> bool {
    match expected {
        Some(path) => path == event_path,
        None => true,
    }
}

/// Converts a human shortcut like `"Ctrl+Shift+Space"` into Freedesktop Shortcuts Spec syntax
/// (`"CTRL+SHIFT+space"`).
pub fn to_xdg_trigger(shortcut: &str) -> String {
    let parts: Vec<&str> = shortcut
        .split('+')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    let mut out: Vec<String> = Vec::with_capacity(parts.len());

    for (idx, part) in parts.iter().enumerate() {
        let is_last = idx + 1 == parts.len();
        if !is_last {
            let mapped = match part.to_ascii_lowercase().as_str() {
                "ctrl" | "control" => "CTRL",
                "shift" => "SHIFT",
                "alt" => "ALT",
                "super" | "meta" | "logo" | "win" => "LOGO",
                "num" => "NUM",
                _ => part,
            };
            out.push(mapped.to_owned());
        } else {
            let key = match part.to_ascii_lowercase().as_str() {
                "space" => "space".to_owned(),
                "enter" | "return" => "Return".to_owned(),
                "esc" | "escape" => "Escape".to_owned(),
                "backspace" => "BackSpace".to_owned(),
                "tab" => "Tab".to_owned(),
                _ if part.len() == 1 => part.to_ascii_lowercase(),
                _ => (*part).to_owned(),
            };
            out.push(key);
        }
    }

    out.join("+")
}

fn classify_ashpd_error(err: &ashpd::Error) -> (ShortcutStatusKind, &'static str) {
    match err {
        ashpd::Error::Response(ResponseError::Cancelled) => {
            (ShortcutStatusKind::DeniedByUser, "response_cancelled")
        }
        ashpd::Error::Response(ResponseError::Other) => {
            (ShortcutStatusKind::RegistrationFailed, "response_other")
        }
        ashpd::Error::PortalNotFound(_) => {
            (ShortcutStatusKind::PortalUnavailable, "portal_not_found")
        }
        ashpd::Error::Portal(portal_err) => match portal_err {
            PortalError::Cancelled(_) | PortalError::NotAllowed(_) => {
                (ShortcutStatusKind::DeniedByUser, "portal_not_allowed")
            }
            PortalError::Exist(_) => (ShortcutStatusKind::AlreadyInUse, "portal_exists"),
            PortalError::ZBus(zerr) => classify_zbus_str(&zerr.to_string()),
            PortalError::Failed(_)
            | PortalError::InvalidArgument(_)
            | PortalError::NotFound(_)
            | PortalError::WindowDestroyed(_) => {
                (ShortcutStatusKind::RegistrationFailed, "portal_failed")
            }
        },
        ashpd::Error::Zbus(zerr) => classify_zbus_str(&zerr.to_string()),
        ashpd::Error::NoResponse => (ShortcutStatusKind::PortalUnavailable, "portal_no_response"),
        ashpd::Error::RequiresVersion(_, _) => {
            (ShortcutStatusKind::RegistrationFailed, "requires_version")
        }
        _ => (ShortcutStatusKind::RegistrationFailed, "ashpd_error"),
    }
}

fn classify_zbus_str(message: &str) -> (ShortcutStatusKind, &'static str) {
    let lower = message.to_ascii_lowercase();
    if lower.contains("serviceunknown")
        || lower.contains("namehasnoowner")
        || lower.contains("unknowninterface")
        || lower.contains("unknownobject")
        || lower.contains("unknownmethod")
        || lower.contains("no such file")
        || lower.contains("connection refused")
    {
        (ShortcutStatusKind::PortalUnavailable, "dbus_unavailable")
    } else if lower.contains("accessdenied") || lower.contains("notallowed") {
        (ShortcutStatusKind::DeniedByUser, "dbus_denied")
    } else {
        (ShortcutStatusKind::RegistrationFailed, "dbus_error")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn converts_default_shortcut_to_freedesktop_spec_syntax() {
        assert_eq!(to_xdg_trigger("Ctrl+Shift+Space"), "CTRL+SHIFT+space");
        assert_eq!(to_xdg_trigger("Super+Alt+O"), "LOGO+ALT+o");
        assert_eq!(to_xdg_trigger("Ctrl+Return"), "CTRL+Return");
    }

    #[test]
    fn classifies_portal_and_dbus_errors_deterministically() {
        assert_eq!(
            classify_ashpd_error(&ashpd::Error::Response(ResponseError::Cancelled)).0,
            ShortcutStatusKind::DeniedByUser
        );
        assert_eq!(
            classify_ashpd_error(&ashpd::Error::Portal(PortalError::NotAllowed(
                "denied".to_owned()
            )))
            .0,
            ShortcutStatusKind::DeniedByUser
        );
        assert_eq!(
            classify_ashpd_error(&ashpd::Error::Portal(PortalError::Exist(
                "conflict".to_owned()
            )))
            .0,
            ShortcutStatusKind::AlreadyInUse
        );
        assert_eq!(
            classify_zbus_str("org.freedesktop.DBus.Error.UnknownInterface").0,
            ShortcutStatusKind::PortalUnavailable
        );
        assert_eq!(
            classify_zbus_str("org.freedesktop.DBus.Error.ServiceUnknown").0,
            ShortcutStatusKind::PortalUnavailable
        );
    }

    #[test]
    fn session_matching_accepts_expected_and_rejects_foreign_session() {
        assert!(matches_session(
            Some("/org/freedesktop/portal/desktop/session/1_10/ora"),
            "/org/freedesktop/portal/desktop/session/1_10/ora"
        ));
        assert!(!matches_session(
            Some("/org/freedesktop/portal/desktop/session/1_10/ora"),
            "/org/freedesktop/portal/desktop/session/1_99/other"
        ));
        assert!(matches_session(None, "/any/path"));
    }
}
