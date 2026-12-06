use serde::{Deserialize, Serialize};

use super::promise::{DueConfidence, Promise, PromiseOwner, SourceType};

pub const MAX_FINGERPRINT_LEN: usize = 128;
pub const MAX_EXCERPT_LEN: usize = 420;

/// Supported external conversation input channels.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConversationSourceType {
    Whatsapp,
    Email,
}

impl ConversationSourceType {
    pub fn as_source_type(self) -> SourceType {
        match self {
            Self::Whatsapp => SourceType::Whatsapp,
            Self::Email => SourceType::Email,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Whatsapp => "whatsapp",
            Self::Email => "email",
        }
    }
}

/// Traceability metadata retained alongside each normalized message without leaking private OS paths.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MessageSourceMetadata {
    pub source_label: String,
    pub message_index: usize,
    pub thread_key: Option<String>,
    pub line_number: Option<usize>,
    pub raw_timestamp: Option<String>,
    pub is_system: bool,
    pub timestamp_warning: Option<String>,
    pub message_fingerprint: String,
}

/// Platform- and format-independent conversation message passed to any `PromiseExtractor`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NormalizedMessage {
    pub message_id: String,
    pub sender: Option<String>,
    pub recipients: Vec<String>,
    pub subject: Option<String>,
    pub body: String,
    pub timestamp_ms: Option<i64>,
    pub source_type: ConversationSourceType,
    pub source_metadata: MessageSourceMetadata,
}

/// Candidate confidence tier derived from linguistic cue strength and uncertainty guards.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConfidenceLevel {
    High,
    Medium,
    Low,
}

/// Flags fields that lacked sufficient evidence so the review UI never silently guesses.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UnresolvedFields {
    pub owner_unresolved: bool,
    pub counterparty_unresolved: bool,
    pub due_unresolved: bool,
    pub time_unresolved: bool,
}

/// Preserves exact user-facing explanation of an interpreted date/time expression.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InterpretedDueExpression {
    pub original_text: String,
    pub resolved_date: Option<String>,
    pub resolved_time: Option<String>,
    pub due_at_ms: Option<i64>,
    pub due_timezone: String,
    pub due_confidence: DueConfidence,
    pub has_explicit_time: bool,
    pub explanation: String,
}

/// Persisted review decision returned from encrypted SQLite deduplication lookups.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PreviousDecision {
    Accepted,
    Rejected,
}

/// Structured promise candidate staged for mandatory user review before saving.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExtractionCandidate {
    pub candidate_id: String,
    pub fingerprint: String,
    pub action_text: String,
    pub counterparty: Option<String>,
    pub owner: PromiseOwner,
    pub due_at_ms: Option<i64>,
    pub due_date: Option<String>,
    pub due_time: Option<String>,
    pub due_has_time: bool,
    pub due_timezone: String,
    pub due_confidence: DueConfidence,
    pub due_expression: Option<InterpretedDueExpression>,
    pub confidence: ConfidenceLevel,
    pub explanation: String,
    pub unresolved: UnresolvedFields,
    pub sender: Option<String>,
    pub source_type: SourceType,
    pub source_ref: String,
    pub source_message_timestamp_ms: Option<i64>,
    pub source_excerpt: String,
    pub previously_decided: Option<PreviousDecision>,
    pub already_imported: bool,
}

/// Contextual configuration supplied to an extractor invocation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExtractionContext {
    pub timezone: String,
    pub self_identifiers: Vec<String>,
    pub default_counterparty: Option<String>,
}

/// Common interface enabling future local AI/LLM extractors without changing importers or storage.
pub trait PromiseExtractor: Send + Sync {
    fn name(&self) -> &'static str;

    fn extract_from_message(
        &self,
        message: &NormalizedMessage,
        context: &ExtractionContext,
    ) -> Vec<ExtractionCandidate>;
}

/// Preview payload returned from WhatsApp or EML folder imports before any promise is saved.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportPreviewResult {
    pub source_type: SourceType,
    pub source_name: String,
    pub source_hash: String,
    pub total_files: usize,
    pub skipped_files: usize,
    pub total_messages: usize,
    pub warnings: Vec<String>,
    pub candidates: Vec<ExtractionCandidate>,
}

/// User-reviewed decision submitted for transactional persistence in encrypted SQLCipher storage.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReviewedCandidateDecision {
    pub fingerprint: String,
    pub accept: bool,
    pub action_text: String,
    #[serde(default)]
    pub counterparty: Option<String>,
    #[serde(default)]
    pub owner: Option<PromiseOwner>,
    #[serde(default)]
    pub raw_input: Option<String>,
    #[serde(default)]
    pub source_ref: Option<String>,
    #[serde(default)]
    pub due_at_ms: Option<i64>,
    #[serde(default)]
    pub due_has_time: Option<bool>,
    #[serde(default)]
    pub due_timezone: Option<String>,
    #[serde(default)]
    pub due_confidence: Option<DueConfidence>,
}

/// Batch commit request holding reviewed accept/reject choices for an imported source.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CommitImportRequest {
    pub source_type: SourceType,
    pub source_name: String,
    pub source_hash: String,
    pub total_messages: usize,
    pub candidate_count: usize,
    pub decisions: Vec<ReviewedCandidateDecision>,
}

/// Transactional summary returned after persisting accepted promises and recording decisions.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CommitImportResult {
    pub batch_id: String,
    pub created_promises: Vec<Promise>,
    pub accepted_count: usize,
    pub rejected_count: usize,
    pub skipped_duplicates: usize,
}
