#[cfg(target_os = "linux")]
pub mod linux;
#[cfg(target_os = "windows")]
pub mod windows;

use std::fmt;
use std::sync::{Arc, Mutex};

use crate::domain::{
    NotificationActionKind, NotificationCapabilityStatus, Promise, parse_promise_id,
};

pub const NOTIFICATION_TITLE: &str = "Ora — Promise due";
const MAX_NOTIFICATION_BODY_LEN: usize = 200;
const PAYLOAD_PREFIX: &str = "ora:v1:";

/// Normalized notification payload delivered to an OS notification backend.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NotificationRequest {
    pub promise_id: String,
    pub delivery_token: String,
    pub replaces_os_id: Option<String>,
    pub title: String,
    pub body: String,
}

/// Server-assigned notification tracking receipt returned on successful OS dispatch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NotificationDeliveryReceipt {
    pub os_notification_id: String,
}

/// Structured, sanitized failure categories from native notification delivery.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NotificationDeliveryError {
    ServerUnavailable(String),
    ActionsUnsupported(String),
    DeliveryFailed(String),
}

impl fmt::Display for NotificationDeliveryError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ServerUnavailable(code) => write!(f, "notification_server_unavailable:{code}"),
            Self::ActionsUnsupported(code) => write!(f, "notification_actions_unsupported:{code}"),
            Self::DeliveryFailed(code) => write!(f, "notification_delivery_failed:{code}"),
        }
    }
}

impl NotificationDeliveryError {
    pub fn safe_code(&self) -> String {
        self.to_string()
    }
}

/// Native notification action triggered by the user clicking Done or Snooze 1 hour.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NotificationActionEvent {
    pub promise_id: String,
    pub delivery_token: String,
    pub action: NotificationActionKind,
    pub os_notification_id: Option<String>,
}

pub type NotificationActionCallback = Arc<dyn Fn(NotificationActionEvent) + Send + Sync>;

/// Clean platform-independent native notification backend interface.
pub trait NotificationBackend: Send + Sync {
    fn capabilities(&self) -> NotificationCapabilityStatus;

    fn send(
        &self,
        request: &NotificationRequest,
    ) -> Result<NotificationDeliveryReceipt, NotificationDeliveryError>;

    fn dismiss(&self, _os_notification_id: &str) {}

    fn register_action_handler(&self, handler: NotificationActionCallback);

    fn shutdown(&self) {}
}

/// Builds restrained, privacy-safe notification title and body from a persisted promise without
/// dumping raw imported message excerpts, file paths, or keyring/database metadata.
pub fn build_notification_content(promise: &Promise) -> (String, String) {
    let clean_action = sanitize_single_line(&promise.action_text);
    let body = match promise
        .counterparty
        .as_deref()
        .map(sanitize_single_line)
        .filter(|c| !c.is_empty())
    {
        Some(cp) if !contains_ascii_case_insensitive(&clean_action, &cp) => {
            format!("{clean_action} · For {cp}")
        }
        _ => clean_action,
    };

    (
        NOTIFICATION_TITLE.to_owned(),
        truncate_chars(&body, MAX_NOTIFICATION_BODY_LEN),
    )
}

fn contains_ascii_case_insensitive(haystack: &str, needle: &str) -> bool {
    let h = haystack.to_ascii_lowercase();
    let n = needle.to_ascii_lowercase();
    h.contains(&n)
}

fn sanitize_single_line(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len().min(MAX_NOTIFICATION_BODY_LEN));
    let mut last_space = true;
    for ch in raw.chars() {
        if ch.is_control() || ch.is_whitespace() {
            if !last_space {
                out.push(' ');
                last_space = true;
            }
        } else {
            out.push(ch);
            last_space = false;
        }
    }
    out.trim().to_owned()
}

fn truncate_chars(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_owned();
    }
    let prefix: String = text.chars().take(max_chars.saturating_sub(1)).collect();
    format!("{}…", prefix.trim_end())
}

/// Encodes opaque non-sensitive action metadata (`done` / `snooze_1h`) for platforms like
/// Windows Toasts whose callbacks carry XML argument strings.
pub fn encode_action_payload(
    action: NotificationActionKind,
    promise_id: &str,
    delivery_token: &str,
) -> String {
    format!(
        "{PAYLOAD_PREFIX}{}:{promise_id}:{delivery_token}",
        action.as_str()
    )
}

/// Validates and parses an opaque Windows toast activation argument payload cleanly.
pub fn decode_action_payload(raw: &str) -> Option<(NotificationActionKind, String, String)> {
    let rest = raw.trim().strip_prefix(PAYLOAD_PREFIX)?;
    let mut parts = rest.split(':');
    let action_raw = parts.next()?;
    let promise_raw = parts.next()?;
    let token_raw = parts.next()?;
    if parts.next().is_some() {
        return None;
    }

    let action = NotificationActionKind::parse(action_raw)?;
    let canonical_id = parse_promise_id(promise_raw).ok()?;
    let token = token_raw.trim();
    if token.is_empty()
        || token.len() > 128
        || !token
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        return None;
    }

    Some((action, canonical_id, token.to_owned()))
}

/// Shared callback registry helper reused across desktop backends and unit tests.
#[derive(Default)]
pub struct ActionCallbackSlot {
    handler: Mutex<Option<NotificationActionCallback>>,
}

impl ActionCallbackSlot {
    pub fn set(&self, cb: NotificationActionCallback) {
        let mut guard = self
            .handler
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *guard = Some(cb);
    }

    pub fn emit(&self, event: NotificationActionEvent) {
        let cb = self
            .handler
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        if let Some(handler) = cb {
            handler(event);
        }
    }
}

/// Explicit unsupported-platform fallback used on targets without native desktop notification support.
#[derive(Default)]
pub struct UnsupportedNotificationBackend {
    callbacks: ActionCallbackSlot,
}

impl NotificationBackend for UnsupportedNotificationBackend {
    fn capabilities(&self) -> NotificationCapabilityStatus {
        NotificationCapabilityStatus {
            backend: "unsupported".to_owned(),
            available: false,
            actions_supported: false,
            message: "Native OS notifications with actions are unavailable on this platform."
                .to_owned(),
            last_error: Some("unsupported_platform".to_owned()),
        }
    }

    fn send(
        &self,
        _request: &NotificationRequest,
    ) -> Result<NotificationDeliveryReceipt, NotificationDeliveryError> {
        Err(NotificationDeliveryError::ServerUnavailable(
            "unsupported_platform".to_owned(),
        ))
    }

    fn register_action_handler(&self, handler: NotificationActionCallback) {
        self.callbacks.set(handler);
    }
}

/// Constructs the native OS notification backend matching the host OS cleanly.
pub fn create_platform_notification_backend(app_identifier: &str) -> Arc<dyn NotificationBackend> {
    #[cfg(target_os = "linux")]
    {
        Arc::new(linux::LinuxNotificationBackend::new(app_identifier))
    }
    #[cfg(target_os = "windows")]
    {
        Arc::new(windows::WindowsNotificationBackend::new(app_identifier))
    }
    #[cfg(not(any(target_os = "linux", target_os = "windows")))]
    {
        let _ = app_identifier;
        Arc::new(UnsupportedNotificationBackend::default())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::{DueConfidence, PromiseOwner, PromiseStatus, SourceType};

    fn sample_promise(action_text: &str, counterparty: Option<&str>) -> Promise {
        Promise {
            id: "01930000-0000-7000-8000-000000000042".to_owned(),
            action_text: action_text.to_owned(),
            counterparty: counterparty.map(str::to_owned),
            owner: PromiseOwner::Me,
            raw_input: "SENSITIVE_EXCERPT: Hi Yash, raw email body should never appear /tmp/db"
                .to_owned(),
            source_type: SourceType::Email,
            source_ref: Some("/home/secret/private.eml".to_owned()),
            due_at_ms: Some(1_765_000_000_000),
            due_has_time: true,
            due_timezone: "UTC".to_owned(),
            due_confidence: DueConfidence::Exact,
            status: PromiseStatus::Open,
            created_at_ms: 1_764_900_000_000,
            updated_at_ms: 1_764_900_000_000,
            completed_at_ms: None,
            snoozed_until_ms: None,
            import_fingerprint: Some("deadbeef".to_owned()),
        }
    }

    #[test]
    fn notification_content_is_restrained_and_never_exposes_raw_excerpts_or_paths() {
        let p = sample_promise("Send the Q4 deck to Yash", Some("Yash"));
        let (title, body) = build_notification_content(&p);
        assert_eq!(title, "Ora — Promise due");
        assert_eq!(body, "Send the Q4 deck to Yash");
        assert!(!body.contains("SENSITIVE_EXCERPT"));
        assert!(!body.contains("private.eml"));

        let p2 = sample_promise("Follow up\non tax\treceipt", Some("Priya"));
        let (_, body2) = build_notification_content(&p2);
        assert_eq!(body2, "Follow up on tax receipt · For Priya");
    }

    #[test]
    fn action_payload_encoding_validates_uuids_tokens_and_rejects_tampering() {
        let pid = "01930000-0000-7000-8000-000000000042";
        let token = "tok_0193_abc";
        let encoded = encode_action_payload(NotificationActionKind::SnoozeOneHour, pid, token);
        let decoded = decode_action_payload(&encoded).expect("valid payload");
        assert_eq!(
            decoded,
            (
                NotificationActionKind::SnoozeOneHour,
                pid.to_owned(),
                token.to_owned()
            )
        );

        assert!(decode_action_payload("ora:v1:done:not-a-uuid:tok").is_none());
        assert!(
            decode_action_payload("ora:v1:unknown:01930000-0000-7000-8000-000000000042:tok")
                .is_none()
        );
        assert!(
            decode_action_payload("ora:v1:done:01930000-0000-7000-8000-000000000042:").is_none()
        );
        assert!(
            decode_action_payload("ora:v1:done:01930000-0000-7000-8000-000000000042:tok:extra")
                .is_none()
        );
    }
}
