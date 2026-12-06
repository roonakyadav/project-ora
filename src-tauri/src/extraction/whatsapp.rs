use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{BufRead, BufReader};
use std::path::Path;
use std::sync::LazyLock;

use jiff::Timestamp;
use jiff::civil::{Date, Time};
use jiff::tz::TimeZone;
use regex::Regex;
use sha2::{Digest, Sha256};

use crate::domain::import::{ConversationSourceType, MessageSourceMetadata, NormalizedMessage};
use crate::domain::promise::resolve_timezone;

use super::{
    MAX_IMPORT_MESSAGES, MAX_WHATSAPP_FILE_BYTES, compute_whatsapp_message_fingerprint,
    normalize_line_endings,
};

static ANDROID_OR_STANDARD_HEADER_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)^([0-9?]{1,2}/[0-9?]{1,2}/[0-9?]{2,4}),\s+([0-9?]{1,2}:[0-9?]{2}(?::[0-9?]{2})?(?:\s*[ap]m)?)\s+-\s+(.+)$")
        .unwrap()
});

static BRACKET_IOS_HEADER_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)^\[([0-9?]{1,2}/[0-9?]{1,2}/[0-9?]{2,4}),\s+([0-9?]{1,2}:[0-9?]{2}(?::[0-9?]{2})?(?:\s*[ap]m)?)\]\s+(.+)$")
        .unwrap()
});

/// Parsed output from a WhatsApp `.txt` export prior to promise extraction.
#[derive(Debug, Clone)]
pub struct WhatsappParseOutput {
    pub source_name: String,
    pub source_hash: String,
    pub messages: Vec<NormalizedMessage>,
    pub participants: Vec<String>,
    pub warnings: Vec<String>,
}

struct DraftMessage {
    line_number: usize,
    raw_timestamp: String,
    timestamp_ms: Option<i64>,
    timestamp_warning: Option<String>,
    sender: Option<String>,
    is_system: bool,
    body: String,
}

/// Validates and streams a WhatsApp `.txt` export without holding duplicate full-file buffers.
pub fn parse_whatsapp_export_file(
    path: &Path,
    timezone_name: &str,
) -> Result<WhatsappParseOutput, String> {
    let meta = std::fs::metadata(path)
        .map_err(|_| "Selected WhatsApp file could not be read or does not exist.".to_owned())?;
    if !meta.is_file() {
        return Err("Selected WhatsApp import path must be a regular .txt file.".to_owned());
    }
    if meta.len() == 0 {
        return Err("Selected WhatsApp export file is empty.".to_owned());
    }
    if meta.len() > MAX_WHATSAPP_FILE_BYTES {
        return Err(format!(
            "WhatsApp export file exceeds maximum allowed size of {} MB.",
            MAX_WHATSAPP_FILE_BYTES / (1024 * 1024)
        ));
    }

    let is_txt = path
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("txt"));
    if !is_txt {
        return Err("WhatsApp import requires a UTF-8 .txt export file.".to_owned());
    }

    let file = File::open(path)
        .map_err(|_| "Unable to open the selected WhatsApp .txt file cleanly.".to_owned())?;
    let source_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .filter(|s| !s.trim().is_empty())
        .unwrap_or("whatsapp-chat.txt")
        .to_owned();

    parse_whatsapp_reader(BufReader::new(file), &source_name, timezone_name)
}

/// Parses an arbitrary UTF-8 stream of WhatsApp chat lines in bounded memory.
pub fn parse_whatsapp_reader<R: BufRead>(
    mut reader: R,
    source_name: &str,
    timezone_name: &str,
) -> Result<WhatsappParseOutput, String> {
    let canonical_tz = resolve_timezone(Some(timezone_name)).unwrap_or_else(|_| "UTC".to_owned());
    let tz = TimeZone::get(&canonical_tz).unwrap_or(TimeZone::UTC);

    let mut hasher = Sha256::new();
    let mut bytes_total: u64 = 0;
    let mut line_buf = Vec::<u8>::with_capacity(512);
    let mut line_number: usize = 0;

    let mut drafts: Vec<DraftMessage> = Vec::new();
    let mut warnings: Vec<String> = Vec::new();
    let mut orphan_lines: usize = 0;

    loop {
        line_buf.clear();
        let read_bytes = reader
            .read_until(b'\n', &mut line_buf)
            .map_err(|_| "Failed while reading WhatsApp export bytes.".to_owned())?;
        if read_bytes == 0 {
            break;
        }
        bytes_total += read_bytes as u64;
        if bytes_total > MAX_WHATSAPP_FILE_BYTES {
            return Err(format!(
                "WhatsApp export stream exceeds maximum allowed size of {} MB.",
                MAX_WHATSAPP_FILE_BYTES / (1024 * 1024)
            ));
        }

        hasher.update(&line_buf);
        line_number += 1;

        let line_str = std::str::from_utf8(&line_buf).map_err(|_| {
            format!(
                "WhatsApp export contains invalid UTF-8 bytes at line {line_number}. Re-export as UTF-8 .txt."
            )
        })?;

        let normalized_line = normalize_line_endings(line_str);
        let stripped = normalized_line.trim_end_matches('\n');
        let cleaned = if line_number == 1 {
            stripped.strip_prefix('\u{feff}').unwrap_or(stripped)
        } else {
            stripped
        };

        if let Some((date_tok, time_tok, remainder)) = match_whatsapp_header(cleaned) {
            if drafts.len() >= MAX_IMPORT_MESSAGES {
                return Err(format!(
                    "WhatsApp export exceeds maximum limit of {MAX_IMPORT_MESSAGES} messages per import."
                ));
            }

            let raw_timestamp = format!("{date_tok}, {time_tok}");
            let (timestamp_ms, timestamp_warning) =
                parse_whatsapp_datetime(&date_tok, &time_tok, &tz);
            if let Some(ref warn) = timestamp_warning
                && warnings.len() < 12
            {
                warnings.push(format!("Line {line_number}: {warn}"));
            }

            let (sender, is_system, body) = split_sender_and_body(remainder);
            drafts.push(DraftMessage {
                line_number,
                raw_timestamp,
                timestamp_ms,
                timestamp_warning,
                sender,
                is_system,
                body,
            });
        } else if let Some(current) = drafts.last_mut() {
            if !current.body.is_empty() || !cleaned.is_empty() {
                current.body.push('\n');
                current.body.push_str(cleaned);
            }
        } else if !cleaned.trim().is_empty() {
            orphan_lines += 1;
        }
    }

    if drafts.is_empty() {
        return Err(
            "No valid WhatsApp messages matched (`DD/MM/YYYY, HH:MM - Sender: Message`). Verify the file is a WhatsApp text export."
                .to_owned(),
        );
    }

    if orphan_lines > 0 {
        warnings.push(format!(
            "Ignored {orphan_lines} leading preamble line(s) before the first timestamped message."
        ));
    }

    let source_hash = super::hex_encode(hasher.finalize().as_slice());

    let mut participant_set = HashSet::new();
    let mut participants = Vec::new();
    let mut duplicate_counters: HashMap<String, usize> = HashMap::new();
    let mut messages = Vec::with_capacity(drafts.len());

    for (idx, draft) in drafts.into_iter().enumerate() {
        let ordinal = idx + 1;
        if let Some(ref sender_name) = draft.sender
            && !draft.is_system
            && participant_set.insert(sender_name.to_ascii_lowercase())
        {
            participants.push(sender_name.clone());
        }

        let trimmed_body = draft.body.trim().to_owned();
        let base_key = format!(
            "{}|{}|{}",
            draft.sender.as_deref().unwrap_or(""),
            draft
                .timestamp_ms
                .map(|v| v.to_string())
                .unwrap_or_else(|| draft.raw_timestamp.clone()),
            trimmed_body
        );
        let seq = duplicate_counters
            .entry(base_key)
            .and_modify(|c| *c += 1)
            .or_insert(0);

        let fingerprint = compute_whatsapp_message_fingerprint(
            draft.sender.as_deref(),
            draft.timestamp_ms,
            Some(&draft.raw_timestamp),
            &trimmed_body,
            *seq,
        );

        messages.push(NormalizedMessage {
            message_id: format!("wa-{ordinal}-{}", &fingerprint[..16.min(fingerprint.len())]),
            sender: draft.sender,
            recipients: Vec::new(),
            subject: None,
            body: trimmed_body,
            timestamp_ms: draft.timestamp_ms,
            source_type: ConversationSourceType::Whatsapp,
            source_metadata: MessageSourceMetadata {
                source_label: source_name.to_owned(),
                message_index: ordinal,
                thread_key: Some(source_name.to_owned()),
                line_number: Some(draft.line_number),
                raw_timestamp: Some(draft.raw_timestamp),
                is_system: draft.is_system,
                timestamp_warning: draft.timestamp_warning,
                message_fingerprint: fingerprint,
            },
        });
    }

    Ok(WhatsappParseOutput {
        source_name: source_name.to_owned(),
        source_hash,
        messages,
        participants,
        warnings,
    })
}

fn match_whatsapp_header(line: &str) -> Option<(String, String, String)> {
    // WhatsApp inserts LTR/RTL marks and U+202F narrow no-break space before am/pm on mobile exports.
    let normalized: String = line
        .chars()
        .filter(|&c| c != '\u{200e}' && c != '\u{200f}' && c != '\u{feff}')
        .map(|c| {
            if matches!(c, '\u{202f}' | '\u{00a0}') {
                ' '
            } else {
                c
            }
        })
        .collect();

    if let Some(cap) = ANDROID_OR_STANDARD_HEADER_RE.captures(&normalized) {
        return Some((cap[1].to_owned(), cap[2].to_owned(), cap[3].to_owned()));
    }
    if let Some(cap) = BRACKET_IOS_HEADER_RE.captures(&normalized) {
        return Some((cap[1].to_owned(), cap[2].to_owned(), cap[3].to_owned()));
    }
    None
}

fn split_sender_and_body(rest: String) -> (Option<String>, bool, String) {
    if let Some(sep_idx) = rest.find(": ") {
        let sender_candidate = rest[..sep_idx].trim();
        let body = rest[sep_idx + 2..].to_owned();
        if !sender_candidate.is_empty()
            && sender_candidate.chars().count() <= 80
            && !looks_like_system_prefix(sender_candidate)
        {
            return (Some(sender_candidate.to_owned()), false, body);
        }
    }

    (None, true, rest)
}

fn looks_like_system_prefix(candidate: &str) -> bool {
    let lower = candidate.to_ascii_lowercase();
    lower.contains("security code")
        || lower.contains("end-to-end encrypted")
        || lower.contains("created group")
        || lower.contains("changed this group")
}

fn parse_whatsapp_datetime(
    date_tok: &str,
    time_tok: &str,
    tz: &TimeZone,
) -> (Option<i64>, Option<String>) {
    let date_parts: Vec<&str> = date_tok.split('/').collect();
    if date_parts.len() != 3 {
        return (
            None,
            Some("Malformed date format in chat timestamp.".to_owned()),
        );
    }

    let Ok(first) = date_parts[0].parse::<i8>() else {
        return (
            None,
            Some("Non-numeric day/month in chat timestamp.".to_owned()),
        );
    };
    let Ok(second) = date_parts[1].parse::<i8>() else {
        return (
            None,
            Some("Non-numeric month/day in chat timestamp.".to_owned()),
        );
    };
    let Ok(raw_year) = date_parts[2].parse::<i16>() else {
        return (None, Some("Non-numeric year in chat timestamp.".to_owned()));
    };
    let year = if date_parts[2].len() <= 2 {
        if raw_year >= 70 {
            1900 + raw_year
        } else {
            2000 + raw_year
        }
    } else {
        raw_year
    };

    // Indian/Android WhatsApp convention defaults to DD/MM/YY(YY), allowing unambiguous MM/DD (>12) fallback.
    let (day, month) = if second > 12 && (1..=12).contains(&first) {
        (second, first)
    } else {
        (first, second)
    };

    let Ok(date) = Date::new(year, month, day) else {
        return (
            None,
            Some(
                "Invalid calendar date in chat timestamp; due-date extraction kept conservative."
                    .to_owned(),
            ),
        );
    };

    let trimmed_time = time_tok.trim();
    let lower_time = trimmed_time.to_ascii_lowercase();
    let (clock_part, am_pm) = if lower_time.ends_with("am") {
        (lower_time.trim_end_matches("am").trim(), Some(false))
    } else if lower_time.ends_with("pm") {
        (lower_time.trim_end_matches("pm").trim(), Some(true))
    } else {
        (lower_time.as_str(), None)
    };

    let t_parts: Vec<&str> = clock_part.split(':').collect();
    if !(t_parts.len() == 2 || t_parts.len() == 3) {
        return (
            None,
            Some("Malformed time format in chat timestamp.".to_owned()),
        );
    }

    let Ok(mut hour) = t_parts[0].parse::<i8>() else {
        return (None, Some("Invalid hour in chat timestamp.".to_owned()));
    };
    let Ok(minute) = t_parts[1].parse::<i8>() else {
        return (None, Some("Invalid minute in chat timestamp.".to_owned()));
    };
    let second_val: i8 = if t_parts.len() == 3 {
        match t_parts[2].parse::<i8>() {
            Ok(s) => s,
            Err(_) => return (None, Some("Invalid second in chat timestamp.".to_owned())),
        }
    } else {
        0
    };

    match am_pm {
        Some(is_pm) => {
            if !(1..=12).contains(&hour) {
                return (
                    None,
                    Some("Invalid 12-hour value in chat timestamp.".to_owned()),
                );
            }
            hour = match (hour, is_pm) {
                (12, false) => 0,
                (12, true) => 12,
                (h, true) => h + 12,
                (h, false) => h,
            };
        }
        None => {
            if !(0..=23).contains(&hour) {
                return (
                    None,
                    Some("Invalid 24-hour value in chat timestamp.".to_owned()),
                );
            }
        }
    }

    let Ok(time) = Time::new(hour, minute, second_val, 0) else {
        return (
            None,
            Some("Out-of-range clock time in chat timestamp.".to_owned()),
        );
    };

    let dt = date.to_datetime(time);
    let ts: Timestamp = match tz.to_ambiguous_timestamp(dt).compatible() {
        Ok(ts) => ts,
        Err(_) => {
            return (
                None,
                Some("Timestamp fell outside valid timezone range.".to_owned()),
            );
        }
    };

    (Some(ts.as_millisecond()), None)
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use super::*;

    #[test]
    fn parses_indian_android_am_pm_multiline_system_emojis_and_bad_timestamps() {
        let sample = "\u{feff}05/12/26, 10:00\u{202f}am - Messages and calls are end-to-end encrypted. Tap to learn more.\r\n\
05/12/2026, 10:05 am - Aarav 🙂: Morning team!\r\n\
Check this link: https://example.com:8443/v2\r\n\
I'll send the revised deck to Priya kal shaam.\r\n\
05/12/2026, 14:30 - Priya: Got it, thanks: very helpful!\r\n\
31/02/2026, 25:00 - Yash: Will send invoice tomorrow\r\n";

        let parsed = parse_whatsapp_reader(
            Cursor::new(sample.as_bytes()),
            "team-chat.txt",
            "Asia/Kolkata",
        )
        .unwrap();

        assert_eq!(parsed.messages.len(), 4);
        assert!(parsed.messages[0].source_metadata.is_system);
        assert_eq!(parsed.messages[0].sender, None);

        assert_eq!(parsed.messages[1].sender.as_deref(), Some("Aarav 🙂"));
        assert!(!parsed.messages[1].source_metadata.is_system);
        assert!(
            parsed.messages[1]
                .body
                .contains("Check this link: https://example.com:8443/v2")
        );
        assert!(parsed.messages[1].body.contains("kal shaam."));

        assert_eq!(parsed.messages[2].sender.as_deref(), Some("Priya"));
        assert_eq!(parsed.messages[2].body, "Got it, thanks: very helpful!");

        // Malformed date/time must NOT crash and must keep timestamp_ms = None with warning.
        assert_eq!(parsed.messages[3].sender.as_deref(), Some("Yash"));
        assert_eq!(parsed.messages[3].timestamp_ms, None);
        assert!(
            parsed.messages[3]
                .source_metadata
                .timestamp_warning
                .is_some()
        );
    }

    #[test]
    fn rejects_invalid_utf8_cleanly() {
        let bad = b"05/12/2026, 10:05 - Aarav: Hello \xff\xfe bad bytes\n";
        let err = parse_whatsapp_reader(Cursor::new(&bad[..]), "bad.txt", "UTC").unwrap_err();
        assert!(err.contains("invalid UTF-8"));
    }
}
