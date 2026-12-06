use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use uuid::Uuid;

pub const MAX_ACTION_TEXT_LEN: usize = 1_000;
pub const MAX_RAW_INPUT_LEN: usize = 4_000;
pub const MAX_COUNTERPARTY_LEN: usize = 200;
pub const MAX_SOURCE_REF_LEN: usize = 512;
pub const MAX_TIMEZONE_LEN: usize = 64;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PromiseOwner {
    #[default]
    Me,
    Other,
    Mutual,
}

impl PromiseOwner {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Me => "me",
            Self::Other => "other",
            Self::Mutual => "mutual",
        }
    }

    pub fn parse(raw: &str) -> Result<Self, String> {
        match raw.trim() {
            "me" => Ok(Self::Me),
            "other" => Ok(Self::Other),
            "mutual" => Ok(Self::Mutual),
            other => Err(format!("invalid promise owner '{other}'")),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SourceType {
    #[default]
    Manual,
    QuickCapture,
    Whatsapp,
    Email,
}

impl SourceType {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Manual => "manual",
            Self::QuickCapture => "quick_capture",
            Self::Whatsapp => "whatsapp",
            Self::Email => "email",
        }
    }

    pub fn parse(raw: &str) -> Result<Self, String> {
        match raw.trim() {
            "manual" => Ok(Self::Manual),
            "quick_capture" => Ok(Self::QuickCapture),
            "whatsapp" => Ok(Self::Whatsapp),
            "email" => Ok(Self::Email),
            other => Err(format!("invalid source_type '{other}'")),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DueConfidence {
    Exact,
    Inferred,
    Ambiguous,
    #[default]
    None,
}

impl DueConfidence {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Exact => "exact",
            Self::Inferred => "inferred",
            Self::Ambiguous => "ambiguous",
            Self::None => "none",
        }
    }

    pub fn parse(raw: &str) -> Result<Self, String> {
        match raw.trim() {
            "exact" => Ok(Self::Exact),
            "inferred" => Ok(Self::Inferred),
            "ambiguous" => Ok(Self::Ambiguous),
            "none" => Ok(Self::None),
            other => Err(format!("invalid due_confidence '{other}'")),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PromiseStatus {
    #[default]
    Open,
    Done,
    Cancelled,
}

impl PromiseStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Open => "open",
            Self::Done => "done",
            Self::Cancelled => "cancelled",
        }
    }

    pub fn parse(raw: &str) -> Result<Self, String> {
        match raw.trim() {
            "open" => Ok(Self::Open),
            "done" => Ok(Self::Done),
            "cancelled" => Ok(Self::Cancelled),
            other => Err(format!("invalid promise status '{other}'")),
        }
    }
}

/// Persisted promise entity returned by the repository and serialized across Tauri IPC.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Promise {
    pub id: String,
    pub action_text: String,
    pub counterparty: Option<String>,
    pub owner: PromiseOwner,
    pub raw_input: String,
    pub source_type: SourceType,
    pub source_ref: Option<String>,
    pub due_at_ms: Option<i64>,
    pub due_has_time: bool,
    pub due_timezone: String,
    pub due_confidence: DueConfidence,
    pub status: PromiseStatus,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
    pub completed_at_ms: Option<i64>,
    pub snoozed_until_ms: Option<i64>,
    #[serde(default)]
    pub import_fingerprint: Option<String>,
}

/// Payload for creating a new promise record.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreatePromiseInput {
    pub action_text: String,
    #[serde(default)]
    pub counterparty: Option<String>,
    #[serde(default)]
    pub owner: Option<PromiseOwner>,
    #[serde(default)]
    pub raw_input: Option<String>,
    #[serde(default)]
    pub source_type: Option<SourceType>,
    #[serde(default)]
    pub source_ref: Option<String>,
    #[serde(default)]
    pub due_at_ms: Option<i64>,
    #[serde(default)]
    pub due_timezone: Option<String>,
    #[serde(default)]
    pub due_confidence: Option<DueConfidence>,
}

fn deserialize_double_option<'de, T, D>(deserializer: D) -> Result<Option<Option<T>>, D::Error>
where
    T: Deserialize<'de>,
    D: serde::Deserializer<'de>,
{
    Ok(Some(Option::<T>::deserialize(deserializer)?))
}

/// Payload for modifying an existing promise record.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdatePromiseInput {
    pub id: String,
    #[serde(default)]
    pub action_text: Option<String>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    pub counterparty: Option<Option<String>>,
    #[serde(default)]
    pub owner: Option<PromiseOwner>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    pub due_at_ms: Option<Option<i64>>,
    #[serde(default)]
    pub due_timezone: Option<String>,
    #[serde(default)]
    pub due_confidence: Option<DueConfidence>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    pub snoozed_until_ms: Option<Option<i64>>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ListPromisesQuery {
    #[serde(default)]
    pub status: Option<PromiseStatus>,
}

/// Returns current wall-clock time as UTC Unix milliseconds.
pub fn now_unix_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
        .unwrap_or(0)
}

/// Validates that an ID string is a syntactically valid UUID and returns canonical lowercase hyphenated form.
pub fn parse_promise_id(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("promise id cannot be empty".to_owned());
    }
    Uuid::parse_str(trimmed)
        .map(|u| u.hyphenated().to_string())
        .map_err(|_| "promise id must be a valid UUID".to_owned())
}

pub fn normalize_required_text(field: &str, raw: &str, max_len: usize) -> Result<String, String> {
    if contains_disallowed_control(raw, false) {
        return Err(format!("{field} contains disallowed control characters"));
    }
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(format!("{field} cannot be empty"));
    }
    if !trimmed.chars().any(char::is_alphanumeric) {
        return Err(format!("{field} must contain readable characters"));
    }
    if trimmed.chars().count() > max_len {
        return Err(format!(
            "{field} exceeds maximum length of {max_len} characters"
        ));
    }
    Ok(trimmed.to_owned())
}

pub fn normalize_raw_input(raw: &str, max_len: usize) -> Result<String, String> {
    if contains_disallowed_control(raw, true) {
        return Err("raw_input contains disallowed control characters".to_owned());
    }
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("raw_input cannot be empty".to_owned());
    }
    if !trimmed.chars().any(char::is_alphanumeric) {
        return Err("raw_input must contain readable characters".to_owned());
    }
    if trimmed.chars().count() > max_len {
        return Err(format!(
            "raw_input exceeds maximum length of {max_len} characters"
        ));
    }
    Ok(trimmed.to_owned())
}

pub fn normalize_optional_text(
    field: &str,
    raw: Option<&str>,
    max_len: usize,
) -> Result<Option<String>, String> {
    match raw {
        None => Ok(None),
        Some(value) => {
            if contains_disallowed_control(value, false) {
                return Err(format!("{field} contains disallowed control characters"));
            }
            let trimmed = value.trim();
            if trimmed.is_empty() {
                return Ok(None);
            }
            if !trimmed.chars().any(char::is_alphanumeric) {
                return Err(format!("{field} must contain valid name characters"));
            }
            if trimmed.chars().count() > max_len {
                return Err(format!(
                    "{field} exceeds maximum length of {max_len} characters"
                ));
            }
            Ok(Some(trimmed.to_owned()))
        }
    }
}

fn contains_disallowed_control(input: &str, allow_multiline_whitespace: bool) -> bool {
    input.chars().any(|ch| {
        if ch == '\0' {
            return true;
        }
        if allow_multiline_whitespace && matches!(ch, '\n' | '\r' | '\t') {
            return false;
        }
        ch.is_control()
    })
}

/// Validates explicit timezone names against the bundled IANA Time Zone Database (`jiff-tzdb`),
/// or resolves and canonicalizes the host system timezone when omitted.
pub fn resolve_timezone(raw: Option<&str>) -> Result<String, String> {
    if let Some(tz) = raw {
        if contains_disallowed_control(tz, false) {
            return Err("due_timezone contains disallowed characters".to_owned());
        }
        let trimmed = tz.trim();
        if !trimmed.is_empty() {
            if trimmed.chars().count() > MAX_TIMEZONE_LEN {
                return Err("due_timezone exceeds maximum length".to_owned());
            }
            if let Some((canonical, _)) = jiff_tzdb::get(trimmed) {
                return Ok(canonical.to_owned());
            }
            return Err("due_timezone must be a valid IANA timezone identifier".to_owned());
        }
    }

    if let Ok(system_tz) = iana_time_zone::get_timezone()
        && let Some((canonical, _)) = jiff_tzdb::get(system_tz.trim())
    {
        return Ok(canonical.to_owned());
    }

    Ok("UTC".to_owned())
}

pub fn validate_due_ms(ms: Option<i64>) -> Result<Option<i64>, String> {
    if let Some(val) = ms
        && val < 0
    {
        return Err("due timestamp must be non-negative UTC milliseconds".to_owned());
    }
    Ok(ms)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn promise_id_rejects_malformed_and_normalizes_uuid() {
        let id = Uuid::now_v7().to_string();
        assert_eq!(
            parse_promise_id(&format!("  {}  ", id.to_uppercase())),
            Ok(id)
        );
        assert!(parse_promise_id("").is_err());
        assert!(parse_promise_id("not-a-uuid").is_err());
    }

    #[test]
    fn status_and_source_reject_unknown_values() {
        assert_eq!(PromiseStatus::parse("open"), Ok(PromiseStatus::Open));
        assert_eq!(PromiseStatus::parse("done"), Ok(PromiseStatus::Done));
        assert_eq!(
            PromiseStatus::parse("cancelled"),
            Ok(PromiseStatus::Cancelled)
        );
        assert!(PromiseStatus::parse("snoozed").is_err());

        assert_eq!(
            SourceType::parse("quick_capture"),
            Ok(SourceType::QuickCapture)
        );
        assert!(SourceType::parse("slack").is_err());
    }

    #[test]
    fn text_hygiene_rejects_nul_and_c0_control_while_preserving_indian_and_hinglish_unicode() {
        assert!(normalize_required_text("action_text", "Send\0deck", 100).is_err());
        assert!(normalize_required_text("action_text", "Call\x07Meera", 100).is_err());
        assert!(normalize_required_text("action_text", "   ", 100).is_err());
        assert!(normalize_required_text("action_text", "---", 100).is_err());

        assert!(normalize_optional_text("counterparty", Some("Aarav\x1b[31m"), 100).is_err());
        assert!(normalize_optional_text("counterparty", Some("???"), 100).is_err());
        assert_eq!(
            normalize_optional_text("counterparty", Some("   "), 100).unwrap(),
            None
        );

        assert_eq!(
            normalize_required_text(
                "action_text",
                "Yash को Friday 5pm तक revised deck भेजना है",
                200
            )
            .unwrap(),
            "Yash को Friday 5pm तक revised deck भेजना है"
        );
        assert_eq!(
            normalize_optional_text("counterparty", Some("आरव मेहता"), 100).unwrap(),
            Some("आरव मेहता".to_owned())
        );
        assert_eq!(
            normalize_raw_input("line1\nline2\tnotes", 200).unwrap(),
            "line1\nline2\tnotes"
        );
        assert!(normalize_raw_input("line1\0line2", 200).is_err());
    }

    #[test]
    fn timezone_validation_accepts_canonical_iana_and_rejects_arbitrary_strings() {
        assert_eq!(
            resolve_timezone(Some("asia/kolkata")).unwrap(),
            "Asia/Kolkata"
        );
        assert_eq!(resolve_timezone(Some("utc")).unwrap(), "UTC");
        assert!(resolve_timezone(Some("Mars/Olympus")).is_err());
        assert!(resolve_timezone(Some("IST+Fake")).is_err());
        assert!(resolve_timezone(Some("UTC\0evil")).is_err());
    }

    #[test]
    fn update_promise_input_distinguishes_omitted_vs_explicit_null_for_clearable_fields() {
        let omitted: UpdatePromiseInput =
            serde_json::from_str(r#"{"id":"01960000-0000-7000-8000-000000000001"}"#).unwrap();
        assert_eq!(omitted.counterparty, None);
        assert_eq!(omitted.due_at_ms, None);
        assert_eq!(omitted.snoozed_until_ms, None);

        let cleared: UpdatePromiseInput = serde_json::from_str(
            r#"{"id":"01960000-0000-7000-8000-000000000001","counterparty":null,"dueAtMs":null,"snoozedUntilMs":null}"#,
        )
        .unwrap();
        assert_eq!(cleared.counterparty, Some(None));
        assert_eq!(cleared.due_at_ms, Some(None));
        assert_eq!(cleared.snoozed_until_ms, Some(None));

        let set_vals: UpdatePromiseInput = serde_json::from_str(
            r#"{"id":"01960000-0000-7000-8000-000000000001","counterparty":"Yash","dueAtMs":1800000000000}"#,
        )
        .unwrap();
        assert_eq!(set_vals.counterparty, Some(Some("Yash".to_owned())));
        assert_eq!(set_vals.due_at_ms, Some(Some(1_800_000_000_000)));
        assert_eq!(set_vals.snoozed_until_ms, None);
    }
}
