use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use jiff::civil::Date;
use mail_parser::{Addr, HeaderValue, Message, MessageParser};
use regex::Regex;
use sha2::{Digest, Sha256};

use crate::domain::import::{ConversationSourceType, MessageSourceMetadata, NormalizedMessage};

use super::{
    MAX_EML_FILE_BYTES, MAX_EML_FILES, MAX_IMPORT_MESSAGES, compute_eml_message_fingerprint,
    normalize_line_endings,
};

static STYLE_SCRIPT_HEAD_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?is)<(?:script|style|head)\b[^>]*>.*?</(?:script|style|head)>").unwrap()
});
static BLOCK_TAG_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)</?(?:br|p|div|li|tr|h[1-6]|blockquote|table|section)\b[^>]*>").unwrap()
});
static ANY_TAG_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?s)<[^>]+>").unwrap());
static NUMERIC_ENTITY_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"&#(x?[0-9a-fA-F]+);").unwrap());
static ON_WROTE_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)^on\s+.{4,120}\bwrote:\s*$").unwrap());
static FORWARD_OR_ORIG_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)^(?:-{3,}\s*(?:original\s+message|forwarded\s+message)\s*-{3,}|begin\s+forwarded\s+message:|from:\s+.+\bsent:|_+)$")
        .unwrap()
});

/// Parsed result across an `.eml` folder scan before promise extraction.
#[derive(Debug, Clone)]
pub struct EmlFolderParseOutput {
    pub source_name: String,
    pub source_hash: String,
    pub total_files: usize,
    pub skipped_files: usize,
    pub messages: Vec<NormalizedMessage>,
    pub warnings: Vec<String>,
}

/// Imports and parses `.eml` files from a user-selected directory completely offline.
pub fn parse_eml_folder(folder_path: &Path) -> Result<EmlFolderParseOutput, String> {
    let meta = fs::metadata(folder_path)
        .map_err(|_| "Selected folder could not be read or does not exist.".to_owned())?;
    if !meta.is_dir() {
        return Err("Selected EML import path must be a folder containing .eml files.".to_owned());
    }

    let entries = fs::read_dir(folder_path)
        .map_err(|_| "Unable to list files inside the selected email folder.".to_owned())?;

    let mut eml_paths: Vec<PathBuf> = Vec::new();
    let mut skipped_files: usize = 0;

    for entry_res in entries {
        let Ok(entry) = entry_res else {
            skipped_files += 1;
            continue;
        };
        let path = entry.path();
        let Ok(file_type) = entry.file_type() else {
            skipped_files += 1;
            continue;
        };
        if !file_type.is_file() {
            continue;
        }
        let is_eml = path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|ext| ext.eq_ignore_ascii_case("eml"));
        if is_eml {
            eml_paths.push(path);
        } else {
            skipped_files += 1;
        }
    }

    if eml_paths.is_empty() {
        return Err("No .eml files were found in the selected folder.".to_owned());
    }

    eml_paths.sort_by(|a, b| a.file_name().cmp(&b.file_name()));
    if eml_paths.len() > MAX_EML_FILES {
        return Err(format!(
            "Folder contains {} .eml files, exceeding the safety limit of {MAX_EML_FILES} emails per import.",
            eml_paths.len()
        ));
    }

    let source_name = folder_path
        .file_name()
        .and_then(|n| n.to_str())
        .filter(|s| !s.trim().is_empty())
        .unwrap_or("eml-folder")
        .to_owned();

    let total_files = eml_paths.len();
    let mut warnings = Vec::new();
    let mut folder_hasher = Sha256::new();
    let mut messages = Vec::new();
    let mut seen_msg_keys: HashSet<String> = HashSet::new();
    let mut dup_seq: HashMap<String, usize> = HashMap::new();

    for (idx, path) in eml_paths.into_iter().enumerate() {
        if messages.len() >= MAX_IMPORT_MESSAGES {
            warnings.push(format!(
                "Reached maximum limit of {MAX_IMPORT_MESSAGES} imported messages; remaining files skipped."
            ));
            break;
        }

        let filename = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("email.eml")
            .to_owned();

        let file_meta = match fs::metadata(&path) {
            Ok(m) => m,
            Err(_) => {
                skipped_files += 1;
                warnings.push(format!("{filename}: unreadable file metadata; skipped."));
                continue;
            }
        };
        if file_meta.len() > MAX_EML_FILE_BYTES {
            skipped_files += 1;
            warnings.push(format!(
                "{filename}: exceeds maximum email file size ({} MB); skipped.",
                MAX_EML_FILE_BYTES / (1024 * 1024)
            ));
            continue;
        }
        if file_meta.len() == 0 {
            skipped_files += 1;
            warnings.push(format!("{filename}: empty file; skipped."));
            continue;
        }

        let raw_bytes = match fs::read(&path) {
            Ok(b) => b,
            Err(_) => {
                skipped_files += 1;
                warnings.push(format!("{filename}: failed reading email bytes; skipped."));
                continue;
            }
        };

        let mut file_hasher = Sha256::new();
        file_hasher.update(&raw_bytes);
        folder_hasher.update(file_hasher.finalize());

        match parse_single_eml_bytes(&raw_bytes, &filename, idx + 1, &mut dup_seq) {
            Ok((msg, warn)) => {
                if let Some(w) = warn
                    && warnings.len() < 15
                {
                    warnings.push(format!("{filename}: {w}"));
                }
                if !seen_msg_keys.insert(msg.source_metadata.message_fingerprint.clone()) {
                    skipped_files += 1;
                    continue;
                }
                messages.push(msg);
            }
            Err(err) => {
                skipped_files += 1;
                if warnings.len() < 15 {
                    warnings.push(format!("{filename}: {err}"));
                }
            }
        }
    }

    if messages.is_empty() {
        return Err("No readable .eml emails could be parsed in the selected folder.".to_owned());
    }

    let source_hash = super::hex_encode(folder_hasher.finalize().as_slice());

    Ok(EmlFolderParseOutput {
        source_name,
        source_hash,
        total_files,
        skipped_files,
        messages,
        warnings,
    })
}

/// Parses a single RFC 5322 / MIME `.eml` payload completely offline.
pub fn parse_eml_bytes(
    raw_bytes: &[u8],
    source_label: &str,
    ordinal: usize,
) -> Result<(NormalizedMessage, Option<String>), String> {
    let mut seq = HashMap::new();
    parse_single_eml_bytes(raw_bytes, source_label, ordinal, &mut seq)
}

fn parse_single_eml_bytes(
    raw_bytes: &[u8],
    source_label: &str,
    ordinal: usize,
    dup_seq: &mut HashMap<String, usize>,
) -> Result<(NormalizedMessage, Option<String>), String> {
    let parser = MessageParser::default();
    let message = parser
        .parse(raw_bytes)
        .ok_or_else(|| "Malformed RFC 5322 email structure.".to_owned())?;

    let sender = extract_first_sender(&message);
    let recipients = extract_recipients(&message);
    let subject = message
        .subject()
        .map(normalize_whitespace)
        .filter(|s| !s.is_empty());

    let (timestamp_ms, raw_timestamp, timestamp_warning) = extract_email_timestamp(&message);
    let body_raw = extract_clean_body(&message);
    let clean_body = strip_quoted_replies_and_signatures(&body_raw);

    if clean_body.trim().is_empty() && subject.is_none() {
        return Err("Email contains no readable text content.".to_owned());
    }

    let rfc_message_id = message
        .message_id()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned);

    let thread_key = extract_thread_key(&message)
        .or_else(|| rfc_message_id.clone())
        .or_else(|| subject.clone());

    let dedup_key = format!(
        "{}|{}|{}|{}",
        rfc_message_id.as_deref().unwrap_or(""),
        sender.as_deref().unwrap_or(""),
        timestamp_ms.map(|v| v.to_string()).unwrap_or_default(),
        clean_body
    );
    let seq = dup_seq
        .entry(dedup_key)
        .and_modify(|c| *c += 1)
        .or_insert(0);

    let fingerprint = compute_eml_message_fingerprint(
        rfc_message_id.as_deref(),
        sender.as_deref(),
        subject.as_deref(),
        timestamp_ms,
        &clean_body,
        *seq,
    );

    let message_id = rfc_message_id.clone().unwrap_or_else(|| {
        format!(
            "eml-{ordinal}-{}",
            &fingerprint[..16.min(fingerprint.len())]
        )
    });

    Ok((
        NormalizedMessage {
            message_id,
            sender,
            recipients,
            subject,
            body: clean_body,
            timestamp_ms,
            source_type: ConversationSourceType::Email,
            source_metadata: MessageSourceMetadata {
                source_label: source_label.to_owned(),
                message_index: ordinal,
                thread_key,
                line_number: None,
                raw_timestamp,
                is_system: false,
                timestamp_warning: timestamp_warning.clone(),
                message_fingerprint: fingerprint,
            },
        },
        timestamp_warning,
    ))
}

fn format_addr(addr: &Addr<'_>) -> Option<String> {
    let name = addr.name().map(str::trim).filter(|n| !n.is_empty());
    let address = addr.address().map(str::trim).filter(|a| !a.is_empty());
    match (name, address) {
        (Some(n), Some(a)) => Some(format!("{n} <{a}>")),
        (Some(n), None) => Some(n.to_owned()),
        (None, Some(a)) => Some(a.to_owned()),
        (None, None) => None,
    }
}

fn extract_first_sender(message: &Message<'_>) -> Option<String> {
    message
        .from()
        .and_then(|addr| addr.first())
        .and_then(format_addr)
        .or_else(|| {
            message
                .sender()
                .and_then(|addr| addr.first())
                .and_then(format_addr)
        })
}

fn extract_recipients(message: &Message<'_>) -> Vec<String> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();

    for addr_opt in [message.to(), message.cc()] {
        let Some(addr) = addr_opt else {
            continue;
        };
        for item in addr.iter() {
            if let Some(formatted) = format_addr(item)
                && seen.insert(formatted.to_ascii_lowercase())
            {
                out.push(formatted);
            }
        }
    }

    out
}

fn extract_thread_key(message: &Message<'_>) -> Option<String> {
    match message.in_reply_to() {
        HeaderValue::Text(t) if !t.trim().is_empty() => Some(t.trim().to_owned()),
        HeaderValue::TextList(list) => list.first().map(|s| s.trim().to_owned()),
        _ => match message.references() {
            HeaderValue::Text(t) if !t.trim().is_empty() => Some(t.trim().to_owned()),
            HeaderValue::TextList(list) => list.first().map(|s| s.trim().to_owned()),
            _ => None,
        },
    }
}

fn extract_email_timestamp(message: &Message<'_>) -> (Option<i64>, Option<String>, Option<String>) {
    let Some(dt) = message.date() else {
        return (
            None,
            None,
            Some("Missing Date header; relative deadlines will not be guessed.".to_owned()),
        );
    };
    let raw_repr = dt.to_rfc3339();
    if !dt.is_valid() || Date::new(dt.year as i16, dt.month as i8, dt.day as i8).is_err() {
        return (
            None,
            Some(raw_repr),
            Some("Invalid calendar Date header; relative deadlines skipped.".to_owned()),
        );
    }

    let ts_ms = dt.to_timestamp().saturating_mul(1000);
    if ts_ms < 0 {
        return (
            None,
            Some(raw_repr),
            Some("Pre-epoch email Date header ignored.".to_owned()),
        );
    }

    (Some(ts_ms), Some(raw_repr), None)
}

fn extract_clean_body(message: &Message<'_>) -> String {
    // Prefer plain-text MIME bodies when non-empty.
    for idx in 0..message.text_body_count() {
        if let Some(txt) = message.body_text(idx) {
            let norm = normalize_line_endings(&txt);
            if !norm.trim().is_empty() {
                return norm;
            }
        }
    }

    // Fall back to sanitized plain-text extraction for HTML-only emails.
    for idx in 0..message.html_body_count() {
        if let Some(html) = message.body_html(idx) {
            let text = strip_html_safely(&html);
            if !text.trim().is_empty() {
                return text;
            }
        }
    }

    String::new()
}

/// Safely extracts readable text from HTML-only emails without executing scripts or keeping markup.
pub fn strip_html_safely(html: &str) -> String {
    let without_blocks = STYLE_SCRIPT_HEAD_RE.replace_all(html, " ");
    let with_newlines = BLOCK_TAG_RE.replace_all(&without_blocks, "\n");
    let stripped = ANY_TAG_RE.replace_all(&with_newlines, " ");
    let decoded = decode_html_entities(&stripped);
    normalize_line_endings(&decoded)
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect::<Vec<_>>()
        .join("\n")
}

fn decode_html_entities(input: &str) -> String {
    let basic = input
        .replace("&nbsp;", " ")
        .replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&apos;", "'");

    NUMERIC_ENTITY_RE
        .replace_all(&basic, |caps: &regex::Captures<'_>| {
            let raw = &caps[1];
            let code_opt =
                if let Some(hex) = raw.strip_prefix('x').or_else(|| raw.strip_prefix('X')) {
                    u32::from_str_radix(hex, 16).ok()
                } else {
                    raw.parse::<u32>().ok()
                };
            code_opt
                .and_then(char::from_u32)
                .map(|c| c.to_string())
                .unwrap_or_default()
        })
        .into_owned()
}

/// Strips quoted thread replies, forwarded email chains, and standard `-- ` signatures
/// so repeated thread history does not generate duplicate promise candidates.
pub fn strip_quoted_replies_and_signatures(body: &str) -> String {
    let normalized = normalize_line_endings(body);
    let mut kept = Vec::new();
    let lines: Vec<&str> = normalized.lines().collect();
    let mut i = 0;

    while i < lines.len() {
        let line = lines[i];
        let trimmed = line.trim();

        // Standard RFC 3676 signature separator.
        if line == "-- " || trimmed == "--" {
            break;
        }

        // Standard quote markers.
        if trimmed.starts_with('>') {
            i += 1;
            continue;
        }

        // Outlook / Gmail reply or forward boundaries terminate historical quoted thread.
        if ON_WROTE_RE.is_match(trimmed) || FORWARD_OR_ORIG_RE.is_match(trimmed) {
            break;
        }

        // Two-line wrapped "On <date>, <person>\nwrote:" Gmail header.
        if trimmed.to_ascii_lowercase().starts_with("on ")
            && i + 1 < lines.len()
            && lines[i + 1].trim().eq_ignore_ascii_case("wrote:")
        {
            break;
        }

        // Outlook multi-line header block ("From: ...\nSent: ..." or "From: ...\nDate: ...")
        if trimmed.to_ascii_lowercase().starts_with("from:")
            && i + 1 < lines.len()
            && (lines[i + 1]
                .trim()
                .to_ascii_lowercase()
                .starts_with("sent:")
                || lines[i + 1]
                    .trim()
                    .to_ascii_lowercase()
                    .starts_with("date:"))
        {
            break;
        }

        kept.push(trimmed);
        i += 1;
    }

    kept.join("\n").trim().to_owned()
}

fn normalize_whitespace(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_encoded_headers_multipart_and_strips_quoted_replies() {
        let raw = concat!(
            "From: =?UTF-8?Q?Aarav_Mehta?= <aarav@example.com>\r\n",
            "To: Priya Sharma <priya@example.com>\r\n",
            "Subject: =?UTF-8?B?UTQgRmluYW5jZSBEZWNrICYgQWN0aW9ucw==?=\r\n",
            "Date: Fri, 05 Dec 2025 10:30:00 +0530\r\n",
            "Message-ID: <msg-abc-123@example.com>\r\n",
            "MIME-Version: 1.0\r\n",
            "Content-Type: multipart/alternative; boundary=\"b1\"\r\n",
            "\r\n",
            "--b1\r\n",
            "Content-Type: text/plain; charset=\"utf-8\"\r\n",
            "\r\n",
            "Hi Priya,\r\n",
            "I'll share the revised budget sheet tomorrow morning.\r\n",
            "\r\n",
            "On Thu, 04 Dec 2025 at 18:00 Priya Sharma <priya@example.com> wrote:\r\n",
            "> I'll send my feedback Friday 5pm.\r\n",
            "--b1\r\n",
            "Content-Type: text/html; charset=\"utf-8\"\r\n",
            "\r\n",
            "<html><body><p>HTML copy</p></body></html>\r\n",
            "--b1--\r\n",
        );

        let (msg, warn) = parse_eml_bytes(raw.as_bytes(), "q4.eml", 1).unwrap();
        assert!(warn.is_none());
        assert_eq!(
            msg.sender.as_deref(),
            Some("Aarav Mehta <aarav@example.com>")
        );
        assert_eq!(msg.recipients, vec!["Priya Sharma <priya@example.com>"]);
        assert_eq!(msg.subject.as_deref(), Some("Q4 Finance Deck & Actions"));
        assert!(
            msg.body
                .contains("I'll share the revised budget sheet tomorrow morning.")
        );
        assert!(
            !msg.body.contains("feedback Friday 5pm"),
            "quoted reply content must be stripped cleanly"
        );
    }

    #[test]
    fn handles_html_only_email_safely_and_missing_headers_gracefully() {
        let raw = concat!(
            "From: rohan@example.com\r\n",
            "Subject: Followup\r\n",
            "Content-Type: text/html; charset=\"utf-8\"\r\n",
            "\r\n",
            "<html><head><style>p{color:red}</style><script>alert(1)</script></head>",
            "<body><div>Hi team,&nbsp;I will deliver the API spec by Monday.</div>",
            "<div>&amp; notes</div></body></html>\r\n",
        );

        let (msg, warn) = parse_eml_bytes(raw.as_bytes(), "html-only.eml", 1).unwrap();
        assert!(warn.is_some()); // missing Date header
        assert_eq!(msg.timestamp_ms, None);
        assert!(!msg.body.contains("alert(1)"));
        assert!(!msg.body.contains("color:red"));
        assert!(msg.body.contains("I will deliver the API spec by Monday."));
    }
}
