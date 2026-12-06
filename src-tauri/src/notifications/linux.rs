use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};

use zbus::MatchRule;
use zbus::blocking::{Connection, MessageIterator};
use zbus::message::Type as MessageType;
use zbus::zvariant::Value;

use crate::domain::{NotificationActionKind, NotificationCapabilityStatus};

use super::{
    ActionCallbackSlot, NotificationActionCallback, NotificationActionEvent, NotificationBackend,
    NotificationDeliveryError, NotificationDeliveryReceipt, NotificationRequest,
};

const DBUS_NOTIF_DEST: &str = "org.freedesktop.Notifications";
const DBUS_NOTIF_PATH: &str = "/org/freedesktop/Notifications";
const DBUS_NOTIF_IFACE: &str = "org.freedesktop.Notifications";
const ACTION_DONE_ID: &str = "done";
const ACTION_SNOOZE_1H_ID: &str = "snooze_1h";
const EXPIRE_TIMEOUT_MS: i32 = 30_000;

#[derive(Debug, Clone)]
struct TrackedNotification {
    promise_id: String,
    delivery_token: String,
}

#[derive(Default)]
struct LinuxMonitorState {
    connection: Option<Connection>,
    listener_thread: Option<JoinHandle<()>>,
    shown: HashMap<u32, TrackedNotification>,
    last_error: Option<String>,
}

/// Native Linux D-Bus (`org.freedesktop.Notifications`) notification backend with capability
/// verification, synchronous delivery error reporting, and a single shared signal listener.
pub struct LinuxNotificationBackend {
    app_identifier: String,
    bus_destination: String,
    callbacks: Arc<ActionCallbackSlot>,
    state: Arc<Mutex<LinuxMonitorState>>,
    shutdown: Arc<AtomicBool>,
}

impl LinuxNotificationBackend {
    pub fn new(app_identifier: impl Into<String>) -> Self {
        Self::with_bus_destination(app_identifier, DBUS_NOTIF_DEST)
    }

    pub fn with_bus_destination(
        app_identifier: impl Into<String>,
        bus_destination: impl Into<String>,
    ) -> Self {
        Self {
            app_identifier: app_identifier.into(),
            bus_destination: bus_destination.into(),
            callbacks: Arc::new(ActionCallbackSlot::default()),
            state: Arc::new(Mutex::new(LinuxMonitorState::default())),
            shutdown: Arc::new(AtomicBool::new(false)),
        }
    }

    fn ensure_connection(&self) -> Result<Connection, NotificationDeliveryError> {
        if self.shutdown.load(Ordering::Acquire) {
            return Err(NotificationDeliveryError::ServerUnavailable(
                "backend_shutting_down".to_owned(),
            ));
        }

        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);

        if let Some(conn) = guard.connection.as_ref() {
            return Ok(conn.clone());
        }

        let conn = Connection::session().map_err(|err| classify_dbus_connection_error(&err))?;

        let rule = MatchRule::builder()
            .msg_type(MessageType::Signal)
            .path(DBUS_NOTIF_PATH)
            .map_err(|_| {
                NotificationDeliveryError::DeliveryFailed("invalid_match_rule".to_owned())
            })?
            .interface(DBUS_NOTIF_IFACE)
            .map_err(|_| {
                NotificationDeliveryError::DeliveryFailed("invalid_match_rule".to_owned())
            })?
            .build();

        let signals = MessageIterator::for_match_rule(rule, &conn, None)
            .map_err(|err| classify_dbus_connection_error(&err))?;

        let state_ref = Arc::clone(&self.state);
        let callbacks_ref = Arc::clone(&self.callbacks);
        let shutdown_ref = Arc::clone(&self.shutdown);
        let listener_conn = conn.clone();

        let handle = thread::Builder::new()
            .name("ora-notif-dbus".to_owned())
            .spawn(move || {
                for msg_res in signals {
                    if shutdown_ref.load(Ordering::Acquire) {
                        break;
                    }
                    let Ok(msg) = msg_res else {
                        break;
                    };
                    handle_dbus_signal(&state_ref, &callbacks_ref, &listener_conn, &msg);
                }
                if !shutdown_ref.load(Ordering::Acquire)
                    && let Ok(mut guard) = state_ref.lock()
                {
                    guard.connection = None;
                }
            })
            .map_err(|_| {
                NotificationDeliveryError::DeliveryFailed("signal_thread_spawn_failed".to_owned())
            })?;

        guard.connection = Some(conn.clone());
        guard.listener_thread = Some(handle);
        guard.last_error = None;
        Ok(conn)
    }

    fn query_capabilities_on_conn(
        &self,
        conn: &Connection,
    ) -> Result<Vec<String>, NotificationDeliveryError> {
        let reply = conn
            .call_method(
                Some(self.bus_destination.as_str()),
                DBUS_NOTIF_PATH,
                Some(DBUS_NOTIF_IFACE),
                "GetCapabilities",
                &(),
            )
            .map_err(|err| classify_dbus_method_error(&err))?;

        reply.body().deserialize::<Vec<String>>().map_err(|_| {
            NotificationDeliveryError::DeliveryFailed("invalid_capabilities".to_owned())
        })
    }

    fn record_last_error(&self, code: Option<String>) {
        if let Ok(mut guard) = self.state.lock() {
            guard.last_error = code;
        }
    }
}

impl NotificationBackend for LinuxNotificationBackend {
    fn capabilities(&self) -> NotificationCapabilityStatus {
        let last_err = self.state.lock().ok().and_then(|g| g.last_error.clone());

        let conn = match self.ensure_connection() {
            Ok(c) => c,
            Err(err) => {
                let code = err.safe_code();
                self.record_last_error(Some(code.clone()));
                return NotificationCapabilityStatus {
                    backend: "freedesktop-dbus".to_owned(),
                    available: false,
                    actions_supported: false,
                    message: "Linux notification server is unavailable on session D-Bus."
                        .to_owned(),
                    last_error: Some(code),
                };
            }
        };

        match self.query_capabilities_on_conn(&conn) {
            Ok(caps) => evaluate_linux_capabilities(&caps, last_err),
            Err(err) => {
                let code = err.safe_code();
                self.record_last_error(Some(code.clone()));
                NotificationCapabilityStatus {
                    backend: "freedesktop-dbus".to_owned(),
                    available: false,
                    actions_supported: false,
                    message: "Notification server did not respond to GetCapabilities cleanly."
                        .to_owned(),
                    last_error: Some(code),
                }
            }
        }
    }

    fn send(
        &self,
        request: &NotificationRequest,
    ) -> Result<NotificationDeliveryReceipt, NotificationDeliveryError> {
        let conn = self.ensure_connection()?;
        let caps = self.query_capabilities_on_conn(&conn)?;
        if !supports_actions_capability(&caps) {
            let err = NotificationDeliveryError::ActionsUnsupported(
                "server_lacks_actions_capability".to_owned(),
            );
            self.record_last_error(Some(err.safe_code()));
            return Err(err);
        }

        let replaces_id: u32 = request
            .replaces_os_id
            .as_deref()
            .and_then(|s| s.parse::<u32>().ok())
            .unwrap_or(0);

        let actions = [ACTION_DONE_ID, "Done", ACTION_SNOOZE_1H_ID, "Snooze 1 hour"];

        let mut hints: HashMap<&str, Value<'_>> = HashMap::new();
        hints.insert("desktop-entry", Value::from(self.app_identifier.as_str()));
        hints.insert("category", Value::from("reminder"));
        hints.insert("urgency", Value::from(1u8));

        // Hold `shown` across `Notify` + insert so immediate signals arriving right after `Notify`
        // wait until `server_id` is recorded instead of being dropped as unknown.
        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);

        let reply = conn
            .call_method(
                Some(self.bus_destination.as_str()),
                DBUS_NOTIF_PATH,
                Some(DBUS_NOTIF_IFACE),
                "Notify",
                &(
                    "Ora",
                    replaces_id,
                    self.app_identifier.as_str(),
                    request.title.as_str(),
                    request.body.as_str(),
                    actions.as_slice(),
                    hints,
                    EXPIRE_TIMEOUT_MS,
                ),
            )
            .map_err(|err| {
                let mapped = classify_dbus_method_error(&err);
                guard.last_error = Some(mapped.safe_code());
                mapped
            })?;

        let server_id: u32 = reply.body().deserialize().map_err(|_| {
            let mapped =
                NotificationDeliveryError::DeliveryFailed("invalid_notify_reply".to_owned());
            guard.last_error = Some(mapped.safe_code());
            mapped
        })?;

        if replaces_id != 0 && replaces_id != server_id {
            guard.shown.remove(&replaces_id);
        }
        guard.shown.insert(
            server_id,
            TrackedNotification {
                promise_id: request.promise_id.clone(),
                delivery_token: request.delivery_token.clone(),
            },
        );
        guard.last_error = None;

        Ok(NotificationDeliveryReceipt {
            os_notification_id: server_id.to_string(),
        })
    }

    fn dismiss(&self, os_notification_id: &str) {
        let Ok(server_id) = os_notification_id.trim().parse::<u32>() else {
            return;
        };
        let Ok(conn) = self.ensure_connection() else {
            return;
        };
        let _ = conn.call_method(
            Some(self.bus_destination.as_str()),
            DBUS_NOTIF_PATH,
            Some(DBUS_NOTIF_IFACE),
            "CloseNotification",
            &(server_id,),
        );
        if let Ok(mut guard) = self.state.lock() {
            guard.shown.remove(&server_id);
        }
    }

    fn register_action_handler(&self, handler: NotificationActionCallback) {
        self.callbacks.set(handler);
    }

    fn shutdown(&self) {
        self.shutdown.store(true, Ordering::Release);
        if let Ok(mut guard) = self.state.lock() {
            guard.shown.clear();
            guard.connection = None;
            let _ = guard.listener_thread.take();
        }
    }
}

fn handle_dbus_signal(
    state: &Arc<Mutex<LinuxMonitorState>>,
    callbacks: &Arc<ActionCallbackSlot>,
    conn: &Connection,
    msg: &zbus::message::Message,
) {
    let header = msg.header();
    let Some(member) = header.member() else {
        return;
    };

    match member.as_str() {
        "ActionInvoked" => {
            let Ok((server_id, action_key)) = msg.body().deserialize::<(u32, String)>() else {
                return;
            };
            let Some(action) = parse_linux_action_key(&action_key) else {
                return;
            };

            let tracked = {
                let mut guard = state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                guard.shown.remove(&server_id)
            };

            if let Some(meta) = tracked {
                callbacks.emit(NotificationActionEvent {
                    promise_id: meta.promise_id,
                    delivery_token: meta.delivery_token,
                    action,
                    os_notification_id: Some(server_id.to_string()),
                });
                let _ = conn.call_method(
                    Some(DBUS_NOTIF_DEST),
                    DBUS_NOTIF_PATH,
                    Some(DBUS_NOTIF_IFACE),
                    "CloseNotification",
                    &(server_id,),
                );
            }
        }
        "NotificationClosed" => {
            if let Ok((server_id, _reason)) = msg.body().deserialize::<(u32, u32)>()
                && let Ok(mut guard) = state.lock()
            {
                guard.shown.remove(&server_id);
            }
        }
        _ => {}
    }
}

pub fn supports_actions_capability(caps: &[String]) -> bool {
    caps.iter().any(|cap| cap.trim() == "actions")
}

pub fn evaluate_linux_capabilities(
    caps: &[String],
    last_error: Option<String>,
) -> NotificationCapabilityStatus {
    let actions_supported = supports_actions_capability(caps);
    NotificationCapabilityStatus {
        backend: "freedesktop-dbus".to_owned(),
        available: true,
        actions_supported,
        message: if actions_supported {
            "Active (org.freedesktop.Notifications with Done & Snooze 1 hour actions)".to_owned()
        } else {
            "Notification daemon is running without the 'actions' capability; actionable Done/Snooze notifications cannot be delivered cleanly."
                .to_owned()
        },
        last_error,
    }
}

pub fn parse_linux_action_key(raw: &str) -> Option<NotificationActionKind> {
    match raw.trim() {
        ACTION_DONE_ID => Some(NotificationActionKind::Done),
        ACTION_SNOOZE_1H_ID => Some(NotificationActionKind::SnoozeOneHour),
        _ => None,
    }
}

fn classify_dbus_connection_error(err: &zbus::Error) -> NotificationDeliveryError {
    let text = err.to_string().to_ascii_lowercase();
    if text.contains("dbus_session_bus_address")
        || text.contains("address")
        || text.contains("connection refused")
        || text.contains("no such file")
    {
        NotificationDeliveryError::ServerUnavailable("session_dbus_unavailable".to_owned())
    } else {
        NotificationDeliveryError::ServerUnavailable("dbus_connection_error".to_owned())
    }
}

fn classify_dbus_method_error(err: &zbus::Error) -> NotificationDeliveryError {
    match err {
        zbus::Error::MethodError(name, _, _) => {
            let name_str = name.as_str();
            if name_str.contains("ServiceUnknown") || name_str.contains("NameHasNoOwner") {
                NotificationDeliveryError::ServerUnavailable(
                    "notification_daemon_absent".to_owned(),
                )
            } else if name_str.contains("AccessDenied") || name_str.contains("AuthFailed") {
                NotificationDeliveryError::DeliveryFailed("dbus_access_denied".to_owned())
            } else {
                NotificationDeliveryError::DeliveryFailed("dbus_method_error".to_owned())
            }
        }
        zbus::Error::InputOutput(_) => {
            NotificationDeliveryError::ServerUnavailable("dbus_io_error".to_owned())
        }
        _ => NotificationDeliveryError::DeliveryFailed("dbus_call_error".to_owned()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn capability_inspection_distinguishes_actions_present_from_missing() {
        let with_actions = vec![
            "body".to_owned(),
            "actions".to_owned(),
            "persistence".to_owned(),
        ];
        let status = evaluate_linux_capabilities(&with_actions, None);
        assert!(status.available);
        assert!(status.actions_supported);

        let without_actions = vec!["body".to_owned(), "icon-static".to_owned()];
        let missing = evaluate_linux_capabilities(&without_actions, None);
        assert!(missing.available);
        assert!(!missing.actions_supported);
    }

    #[test]
    fn dbus_action_key_parsing_rejects_default_tap_and_unknown_ids() {
        assert_eq!(
            parse_linux_action_key("done"),
            Some(NotificationActionKind::Done)
        );
        assert_eq!(
            parse_linux_action_key("snooze_1h"),
            Some(NotificationActionKind::SnoozeOneHour)
        );
        assert_eq!(parse_linux_action_key("default"), None);
        assert_eq!(parse_linux_action_key(""), None);
        assert_eq!(parse_linux_action_key("other"), None);
    }

    #[test]
    fn dbus_error_classifier_maps_missing_daemon_without_leaking_paths() {
        let missing =
            NotificationBackend::capabilities(&LinuxNotificationBackend::with_bus_destination(
                "ai.projectora.oratray",
                "org.example.NonExistentNotificationsService12345",
            ));
        if missing.available {
            panic!("non-existent service cannot report available");
        }
        assert!(!missing.actions_supported);
        assert!(missing.last_error.is_some());
    }
}
