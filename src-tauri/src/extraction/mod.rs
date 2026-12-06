use sha2::{Digest, Sha256};
use std::path::Path;

use crate::domain::SourceType;
use crate::domain::import::{
    ExtractionCandidate, ExtractionContext, ImportPreviewResult, MAX_EXCERPT_LEN, PromiseExtractor,
};
use crate::domain::promise::{MAX_SOURCE_REF_LEN, resolve_timezone};

pub mod date_parser;
pub mod eml;
pub mod rule_extractor;
pub mod whatsapp;

pub use rule_extractor::{RuleBasedPromiseExtractor, extract_quick_capture_interpretation};

pub const MAX_WHATSAPP_FILE_BYTES: u64 = 10 * 1024 * 1024;
pub const MAX_EML_FILE_BYTES: u64 = 15 * 1024 * 1024;
pub const MAX_EML_FILES: usize = 500;
pub const MAX_IMPORT_MESSAGES: usize = 5_000;

/// Normalizes CRLF/CR line endings and strips unsafe C0 control bytes (keeping `\n` and `\t`).
pub fn normalize_line_endings(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut chars = input.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            '\r' => {
                if chars.peek() == Some(&'\n') {
                    chars.next();
                }
                out.push('\n');
            }
            '\0' => {}
            c if c.is_control() && !matches!(c, '\n' | '\t') => {}
            c => out.push(c),
        }
    }
    out
}

pub fn build_source_excerpt(body: &str) -> String {
    let collapsed = body
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    if collapsed.chars().count() <= MAX_EXCERPT_LEN {
        collapsed
    } else {
        collapsed
            .chars()
            .take(MAX_EXCERPT_LEN - 1)
            .collect::<String>()
            + "…"
    }
}

pub fn sanitize_source_ref(raw: &str) -> String {
    let clean: String = raw
        .chars()
        .filter(|c| !c.is_control())
        .take(MAX_SOURCE_REF_LEN)
        .collect();
    if clean.is_empty() {
        "imported-conversation".to_owned()
    } else {
        clean
    }
}

pub(crate) fn hex_encode(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

pub fn compute_whatsapp_message_fingerprint(
    sender: Option<&str>,
    timestamp_ms: Option<i64>,
    raw_timestamp: Option<&str>,
    body: &str,
    same_key_seq: usize,
) -> String {
    let norm_sender = sender.unwrap_or("").trim().to_ascii_lowercase();
    let ts_part = timestamp_ms
        .map(|v| v.to_string())
        .unwrap_or_else(|| raw_timestamp.unwrap_or("").trim().to_owned());
    let norm_body = normalize_body_for_hash(body);

    let mut hasher = Sha256::new();
    hasher.update(b"wa-msg-v1|");
    hasher.update(norm_sender.as_bytes());
    hasher.update(b"|");
    hasher.update(ts_part.as_bytes());
    hasher.update(b"|");
    hasher.update(same_key_seq.to_string().as_bytes());
    hasher.update(b"|");
    hasher.update(norm_body.as_bytes());
    hex_encode(hasher.finalize().as_slice())
}

pub fn compute_eml_message_fingerprint(
    rfc_message_id: Option<&str>,
    sender: Option<&str>,
    subject: Option<&str>,
    timestamp_ms: Option<i64>,
    body: &str,
    same_key_seq: usize,
) -> String {
    let norm_body = normalize_body_for_hash(body);
    let mut hasher = Sha256::new();
    hasher.update(b"eml-msg-v1|");
    if let Some(mid) = rfc_message_id.map(str::trim).filter(|m| !m.is_empty()) {
        hasher.update(b"id:");
        hasher.update(mid.to_ascii_lowercase().as_bytes());
        hasher.update(b"|");
        hasher.update(norm_body.as_bytes());
    } else {
        hasher.update(b"hdr:");
        hasher.update(sender.unwrap_or("").trim().to_ascii_lowercase().as_bytes());
        hasher.update(b"|");
        hasher.update(subject.unwrap_or("").trim().to_ascii_lowercase().as_bytes());
        hasher.update(b"|");
        hasher.update(
            timestamp_ms
                .map(|v| v.to_string())
                .unwrap_or_default()
                .as_bytes(),
        );
        hasher.update(b"|");
        hasher.update(same_key_seq.to_string().as_bytes());
        hasher.update(b"|");
        hasher.update(norm_body.as_bytes());
    }
    hex_encode(hasher.finalize().as_slice())
}

pub fn compute_candidate_fingerprint(
    message_fingerprint: &str,
    candidate_index: usize,
    action_text: &str,
) -> String {
    let norm_action = normalize_body_for_hash(action_text);
    let mut hasher = Sha256::new();
    hasher.update(b"cand-v1|");
    hasher.update(message_fingerprint.as_bytes());
    hasher.update(b"|");
    hasher.update(candidate_index.to_string().as_bytes());
    hasher.update(b"|");
    hasher.update(norm_action.as_bytes());
    format!("imp_v1_{}", hex_encode(hasher.finalize().as_slice()))
}

fn normalize_body_for_hash(raw: &str) -> String {
    raw.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_ascii_lowercase()
}

/// Imports and extracts promise candidates from a WhatsApp `.txt` file using the default extractor.
pub fn extract_whatsapp_preview(
    path: &Path,
    self_identifiers: &[String],
    timezone: Option<&str>,
) -> Result<ImportPreviewResult, String> {
    let extractor = RuleBasedPromiseExtractor::new();
    extract_whatsapp_preview_with_extractor(path, self_identifiers, timezone, &extractor)
}

/// Imports a WhatsApp `.txt` file using an injected `PromiseExtractor` trait implementation.
pub fn extract_whatsapp_preview_with_extractor(
    path: &Path,
    self_identifiers: &[String],
    timezone: Option<&str>,
    extractor: &dyn PromiseExtractor,
) -> Result<ImportPreviewResult, String> {
    let resolved_tz = resolve_timezone(timezone)?;
    let parsed = whatsapp::parse_whatsapp_export_file(path, &resolved_tz)?;

    let mut candidates: Vec<ExtractionCandidate> = Vec::new();
    let is_one_to_one = parsed.participants.len() == 2;

    for msg in &parsed.messages {
        let default_peer = if is_one_to_one {
            msg.sender.as_deref().and_then(|s| {
                parsed
                    .participants
                    .iter()
                    .find(|p| !p.eq_ignore_ascii_case(s))
                    .cloned()
            })
        } else {
            None
        };

        let ctx = ExtractionContext {
            timezone: resolved_tz.clone(),
            self_identifiers: self_identifiers.to_vec(),
            default_counterparty: default_peer,
        };
        candidates.extend(extractor.extract_from_message(msg, &ctx));
    }

    Ok(ImportPreviewResult {
        source_type: SourceType::Whatsapp,
        source_name: parsed.source_name,
        source_hash: parsed.source_hash,
        total_files: 1,
        skipped_files: 0,
        total_messages: parsed.messages.len(),
        warnings: parsed.warnings,
        candidates,
    })
}

/// Imports and extracts promise candidates from an `.eml` folder using the default extractor.
pub fn extract_eml_folder_preview(
    folder_path: &Path,
    self_identifiers: &[String],
    timezone: Option<&str>,
) -> Result<ImportPreviewResult, String> {
    let extractor = RuleBasedPromiseExtractor::new();
    extract_eml_folder_preview_with_extractor(folder_path, self_identifiers, timezone, &extractor)
}

/// Imports an `.eml` folder using an injected `PromiseExtractor` trait implementation.
pub fn extract_eml_folder_preview_with_extractor(
    folder_path: &Path,
    self_identifiers: &[String],
    timezone: Option<&str>,
    extractor: &dyn PromiseExtractor,
) -> Result<ImportPreviewResult, String> {
    let resolved_tz = resolve_timezone(timezone)?;
    let parsed = eml::parse_eml_folder(folder_path)?;

    let ctx = ExtractionContext {
        timezone: resolved_tz,
        self_identifiers: self_identifiers.to_vec(),
        default_counterparty: None,
    };

    let mut candidates = Vec::new();
    for msg in &parsed.messages {
        candidates.extend(extractor.extract_from_message(msg, &ctx));
    }

    Ok(ImportPreviewResult {
        source_type: SourceType::Email,
        source_name: parsed.source_name,
        source_hash: parsed.source_hash,
        total_files: parsed.total_files,
        skipped_files: parsed.skipped_files,
        total_messages: parsed.messages.len(),
        warnings: parsed.warnings,
        candidates,
    })
}
