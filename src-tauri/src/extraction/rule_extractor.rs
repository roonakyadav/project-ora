use std::sync::LazyLock;

use regex::Regex;

use crate::domain::import::{
    ConfidenceLevel, ConversationSourceType, ExtractionCandidate, ExtractionContext,
    InterpretedDueExpression, NormalizedMessage, PromiseExtractor, UnresolvedFields,
};
use crate::domain::{DueConfidence, PromiseOwner};

use super::date_parser::analyze_due_expression;
use super::{build_source_excerpt, compute_candidate_fingerprint, sanitize_source_ref};

static SENTENCE_BOUNDARY_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?m)(?:[\n;]+|[.!?]+\s+)").unwrap());
static COMMA_SEP_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i),\s+(?:(?:and|but)\s+)?").unwrap());
static COMMIT_STARTER_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)^(?:i'll|i\s+will|i\s+shall|we'll|we\s+will|will\s+(?:definitely\s+|surely\s+)?(?:send|share|deliver|complete|finish|submit|provide|forward|email|mail|upload|prepare|draft|update|fix|deploy|ship|get\b)|main\s+|kal\s+|parso\s+|aaj\s+|monday\b|tuesday\b|wednesday\b|thursday\b|friday\b|saturday\b|sunday\b)")
        .unwrap()
});

static QUESTION_STARTER_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)^(?:hey\s+\w+\s*,?\s*)?(?:can\s+you|could\s+you|will\s+you|would\s+you|did\s+you|have\s+you|are\s+you|do\s+you|shall\s+i|should\s+i|who\s+will|when\s+will|can\s+[a-z]+\s+(?:send|share|deliver|complete|submit|provide)|could\s+[a-z]+\s+|kya\s+|kab\s+|kaise\s+)\b")
        .unwrap()
});
static HINGLISH_QUESTION_VERB_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\b(?:bhejoge|bhejogi|karoge|karogi|dega\s+kya|kya\s+tum|kya\s+aap)\b").unwrap()
});

static REQUEST_STARTER_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)^(?:(?:hi|hey|hello)\s+[^,]{1,30},\s*)?(?:please|pls|plz|kindly|request\s+you\s+to|could\s+someone|can\s+someone|make\s+sure\s+you|don't\s+forget\s+to|reminder\s+to|remind\s+me\s+to)\b")
        .unwrap()
});
static HINGLISH_REQUEST_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\b(?:bhej\s+do|bhej\s+dena|bhej\s+dijiye|bhej\s+de\b|share\s+kar\s+do|share\s+kar\s+dena|share\s+kar\s+dijiye|complete\s+kar\s+do|kar\s+dena|kar\s+dijiye|kar\s+do\b|de\s+do\b|de\s+dena|bata\s+do|bata\s+dena|bol\s+dena|check\s+kar\s+lo|send\s+kar\s+do)\b")
        .unwrap()
});

static HYPOTHETICAL_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\b(?:maybe|might|probably|possibly|perhaps|hopefully|let's\s+see|lets\s+see|we'll\s+see|not\s+sure\s+if|unsure\s+if|depends\s+on|if\s+i\s+can|if\s+i\s+get\s+time|if\s+time\s+permits|if\s+possible|i'll\s+try|i\s+will\s+try|will\s+try\s+to|try\s+to\s+(?:send|share|deliver|complete|submit|provide)|shayad|shyd|koshish|dekhte\s+hain|dekhunga|dekhungi|agar|ho\s+sakta\s+hai|pakka\s+nahi|would\s+have\s+sent)\b")
        .unwrap()
});

static NEGATION_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\b(?:won't|will\s+not|can't|cannot|couldn't|unable\s+to|not\s+going\s+to|not\s+able\s+to|no\s+longer\s+(?:sending|able)|cancel(?:led|ed|ing)?|decided\s+not\s+to|never\s*mind|ignore\s+my\s+earlier|nahi\s+bhej\w*|nahi\s+kar\s*(?:paunga|paungi|sakta|sakti|payega)|nahi\s+de\s*(?:paunga|paungi)|nahi\s+bhejunga|nahi\s+bhejungi|nahi\s+karunga|nahi\s+karungi|nahi\s+hoga|nahi\s+ho\s+payega|mat\s+bhejo|possible\s+nahi)\b")
        .unwrap()
});

static PAST_TENSE_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\b(?:(?:i|we)(?:'ve|\s+have|\s+already|\s+just)?\s+(?:sent|shared|submitted|completed|finished|provided|delivered|forwarded|emailed|mailed|uploaded|transferred|paid)|already\s+(?:sent|shared|submitted|completed|done|delivered)|was\s+sent|had\s+sent|sent\s+(?:yesterday|earlier|already)|shared\s+(?:yesterday|earlier)|completed\s+yesterday|bhej\s+diya|bhej\s+di\b|bhej\s+chuka|bhej\s+chuki|bhej\s+chuke|bheja\s+tha|bheji\s+thi|share\s+kar\s+diya|kar\s+diya\b|kar\s+di\b|submit\s+kar\s+diya|complete\s+kar\s+diya|de\s+diya\b|kiya\s+tha|ho\s+chuka)\b")
        .unwrap()
});

static HINGLISH_THIRD_PERSON_FUTURE_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\b(?:dega|degi|karega|karegi|bhejega|bhejegi|ayega|aayega|jayega)\b").unwrap()
});

static ENGLISH_EXPLICIT_COMMIT_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\b(?:(i'll|i\s+will|i\s+shall|we'll|we\s+will|i'm\s+going\s+to|i\s+am\s+going\s+to)\s+(?:definitely\s+|surely\s+|certainly\s+|gladly\s+)?(?:send|share|deliver|complete|finish|submit|provide|forward|email|mail|upload|prepare|draft|update|fix|deploy|ship|schedule|arrange|confirm|follow\s+up|revert|get\b.{1,40}?\bdone|take\s+care\s+of|wrap\s+up|hand\s+over|pass\s+along|transfer|pay|settle|review)\b|i\s+(?:promise|commit)\s+to\s+\w+)")
        .unwrap()
});

static ENGLISH_ELIDED_WILL_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)^(?:(?:ok|okay|sure|yes|yeah|yep|yup|noted|got\s+it|alright|cool|great|thanks|thank\s+you)\s*[,:-]?\s*)*\bwill\s+(?:definitely\s+|surely\s+)?(send|share|deliver|complete|finish|submit|provide|forward|email|mail|upload|prepare|draft|update|fix|deploy|ship|schedule|arrange|confirm|get\b.{1,40}?\bdone)\b")
        .unwrap()
});

static ENGLISH_PROGRESSIVE_BY_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\b(?:i'm|i\s+am)\s+(?:sending|sharing|delivering|submitting|uploading|forwarding|completing|preparing)\b")
        .unwrap()
});

static HINGLISH_FIRST_PERSON_COMMIT_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\b(?:(?:bhej|bejh|de|bata|kar|pahuncha|bhijwa)\s+(?:dunga|doonga|dungi|doongi|denge)|(?:share|complete|finish|submit|provide|forward|mail|email|upload|prepare|draft|update|fix|deploy|deliver|ready|finalize|call|ping|check|arrange|schedule|send|review|confirm)\s+kar\s*(?:dunga|doonga|dungi|doongi|denge|unga|oonga|ungi|oongi|enge)|bhejunga|bhejoonga|bhejungi|bhejoongi|bhejenge|karunga|karoonga|karungi|karoongi|karenge|dunga|doonga|dungi|doongi|denge)\b")
        .unwrap()
});

static COUNTERPARTY_ENG_TO_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\b(?:(?i:to|with|for))\s+([A-Z][a-zA-Z]{1,24}(?:\s+[A-Z][a-zA-Z]{1,24})?)\b")
        .unwrap()
});
static COUNTERPARTY_HINGLISH_KO_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\b([A-Z][a-zA-Z]{1,24}(?:\s+[A-Z][a-zA-Z]{1,24})?)\s+(?:ko|ji\s+ko)\b").unwrap()
});
static SECOND_PERSON_YOU_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)\b(?:to\s+you|you|aapko|aap\s+ko|tumhe|tujhe)\b").unwrap());

static LEAD_DISCOURSE_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)^(?:(?:hi|hey|hello)\s+[^,]{1,25},\s*|(?:ok|okay|sure|yes|yeah|yep|noted|got\s+it|alright|thanks|thank\s+you|also)\s*[,:-]\s*)+")
        .unwrap()
});

/// Conservative deterministic rule-based commitment extractor supporting English and Hinglish.
#[derive(Debug, Default)]
pub struct RuleBasedPromiseExtractor;

impl RuleBasedPromiseExtractor {
    pub fn new() -> Self {
        Self
    }
}

impl PromiseExtractor for RuleBasedPromiseExtractor {
    fn name(&self) -> &'static str {
        "DeterministicRuleExtractorV1"
    }

    fn extract_from_message(
        &self,
        message: &NormalizedMessage,
        context: &ExtractionContext,
    ) -> Vec<ExtractionCandidate> {
        if message.source_metadata.is_system {
            return Vec::new();
        }
        let body_trimmed = message.body.trim();
        if body_trimmed.is_empty() {
            return Vec::new();
        }

        let clauses = split_into_clauses(body_trimmed);
        let mut candidates = Vec::new();
        let mut seen_actions = std::collections::HashSet::new();

        for clause in clauses {
            if let Some(candidate) = evaluate_clause(&clause, message, context, candidates.len()) {
                let norm_key = candidate.action_text.to_ascii_lowercase();
                if seen_actions.insert(norm_key) {
                    candidates.push(candidate);
                }
            }
        }

        candidates
    }
}

/// Evaluates Quick Capture plain text using the same deterministic extraction engine against capture time.
pub fn extract_quick_capture_interpretation(
    raw_text: &str,
    capture_timestamp_ms: i64,
    timezone: &str,
) -> (Option<String>, Option<i64>, bool, DueConfidence) {
    let message = NormalizedMessage {
        message_id: "quick-capture".to_owned(),
        sender: Some("self".to_owned()),
        recipients: Vec::new(),
        subject: None,
        body: raw_text.trim().to_owned(),
        timestamp_ms: Some(capture_timestamp_ms),
        source_type: ConversationSourceType::Whatsapp,
        source_metadata: crate::domain::MessageSourceMetadata {
            source_label: "quick-capture".to_owned(),
            message_index: 1,
            thread_key: None,
            line_number: None,
            raw_timestamp: None,
            is_system: false,
            timestamp_warning: None,
            message_fingerprint: "quick-capture".to_owned(),
        },
    };
    let context = ExtractionContext {
        timezone: timezone.to_owned(),
        self_identifiers: vec!["self".to_owned()],
        default_counterparty: None,
    };

    let mut parsed_due = analyze_due_expression(raw_text, Some(capture_timestamp_ms), timezone);
    let candidates = RuleBasedPromiseExtractor::new().extract_from_message(&message, &context);

    if let Some(first) = candidates.into_iter().next() {
        return (
            first.counterparty,
            first.due_at_ms,
            first.due_has_time,
            first.due_confidence,
        );
    }

    // Even for terse Quick Capture phrases like "Deck to Yash tomorrow 5pm" without "I'll",
    // interpret date and explicit named recipients cleanly while retaining raw text.
    let (counterparty, _) = extract_counterparty(raw_text, &message, &context, &[]);
    if let Some(due) = parsed_due.parsed.take() {
        return (
            counterparty,
            due.timestamp_ms,
            due.has_explicit_time,
            due.confidence,
        );
    }
    (counterparty, None, false, DueConfidence::None)
}

fn evaluate_clause(
    clause: &str,
    message: &NormalizedMessage,
    context: &ExtractionContext,
    candidate_index: usize,
) -> Option<ExtractionCandidate> {
    let trimmed = clause.trim();
    if trimmed.chars().count() < 6 || !trimmed.chars().any(char::is_alphabetic) {
        return None;
    }

    // 1. Conservative negative rejection guards BEFORE pattern matching.
    if trimmed.ends_with('?')
        || QUESTION_STARTER_RE.is_match(trimmed)
        || HINGLISH_QUESTION_VERB_RE.is_match(trimmed)
    {
        return None;
    }
    if REQUEST_STARTER_RE.is_match(trimmed) || HINGLISH_REQUEST_RE.is_match(trimmed) {
        return None;
    }
    if HYPOTHETICAL_RE.is_match(trimmed) {
        return None;
    }
    if NEGATION_RE.is_match(trimmed) {
        return None;
    }
    if PAST_TENSE_RE.is_match(trimmed) {
        return None;
    }
    if HINGLISH_THIRD_PERSON_FUTURE_RE.is_match(trimmed) {
        return None;
    }

    // 2. Analyze any date/time expression relative to message timestamp (NEVER wall-clock now).
    let due_analysis = analyze_due_expression(trimmed, message.timestamp_ms, &context.timezone);

    // 3. Match conservative positive commitment rules.
    let (matched_rule, mut confidence, plural_first_person) = if let Some(cap) =
        ENGLISH_EXPLICIT_COMMIT_RE.captures(trimmed)
    {
        let subject_tok = cap
            .get(1)
            .map(|m| m.as_str().to_ascii_lowercase())
            .unwrap_or_default();
        let is_plural = subject_tok.starts_with("we");
        (
            "English explicit first-person commitment (`I'll / I will ...`)",
            ConfidenceLevel::High,
            is_plural,
        )
    } else if let Some(m) = ENGLISH_ELIDED_WILL_RE.find(trimmed) {
        // Confirm word before `will` wasn't a third-person name like "Yash will send...".
        let before = &trimmed[..m.start()];
        if !before.trim().is_empty() && !LEAD_DISCOURSE_RE.is_match(before) {
            return None;
        }
        (
            "English subject-elided commitment (`will <action>`)",
            ConfidenceLevel::Medium,
            false,
        )
    } else if HINGLISH_FIRST_PERSON_COMMIT_RE.is_match(trimmed) {
        // Ensure plural `...denge`/`...karenge` isn't preceded by third-person `"wo log"`.
        let lower = trimmed.to_ascii_lowercase();
        if (lower.contains("vo log")
            || lower.contains("wo log")
            || lower.contains("woh log")
            || lower.contains("clients "))
            && (lower.contains("denge") || lower.contains("karenge") || lower.contains("bhejenge"))
        {
            return None;
        }
        let is_plural =
            lower.contains("denge") || lower.contains("karenge") || lower.contains("bhejenge");
        let strong_stem = lower.contains("bhej")
            || lower.contains("share")
            || lower.contains("complete")
            || lower.contains("submit")
            || lower.contains("deliver")
            || lower.contains("forward")
            || lower.contains("kar dung")
            || lower.contains("de dung");
        (
            "Hinglish first-person commitment (`bhej dunga / kar dunga / share kar dunga ...`)",
            if strong_stem {
                ConfidenceLevel::High
            } else {
                ConfidenceLevel::Medium
            },
            is_plural,
        )
    } else if ENGLISH_PROGRESSIVE_BY_RE.is_match(trimmed) && due_analysis.parsed.is_some() {
        (
            "English deadline-bound progress commitment (`I'm sending ... by <due>`)",
            ConfidenceLevel::Medium,
            false,
        )
    } else {
        return None;
    };

    // 4. Clean action description without fabricating non-existent details.
    let action_text = clean_action_text(trimmed);
    if action_text.chars().count() < 5 {
        return None;
    }

    // 5. Determine owner truthfully (`Me`, `Mutual`, or unresolved when sender is not self-matched).
    let sender_matches_self = matches_self(message.sender.as_deref(), &context.self_identifiers);
    let (owner, owner_unresolved) = if plural_first_person {
        (PromiseOwner::Mutual, !sender_matches_self)
    } else if sender_matches_self {
        (PromiseOwner::Me, false)
    } else {
        // Without configured self identity matching message sender, flag ownership as unresolved for review.
        (PromiseOwner::Me, true)
    };

    // 6. Determine counterparty conservatively.
    let (counterparty, counterparty_unresolved) =
        extract_counterparty(trimmed, message, context, &[]);

    // 7. Build InterpretedDueExpression & confidence metadata cleanly.
    let (
        due_at_ms,
        due_date,
        due_time,
        due_has_time,
        due_confidence,
        due_expression,
        due_unresolved,
        time_unresolved,
    ) = match due_analysis.parsed {
        Some(parsed) => {
            let due_date = parsed.date.map(|d| d.to_string());
            let due_time = parsed
                .time
                .map(|t| format!("{:02}:{:02}", t.hour(), t.minute()));
            let time_unres = !parsed.has_explicit_time;
            let expr = InterpretedDueExpression {
                original_text: parsed.original_text,
                resolved_date: due_date.clone(),
                resolved_time: due_time.clone(),
                due_at_ms: parsed.timestamp_ms,
                due_timezone: parsed.timezone.clone(),
                due_confidence: parsed.confidence,
                has_explicit_time: parsed.has_explicit_time,
                explanation: parsed.explanation,
            };
            if parsed.confidence == DueConfidence::Ambiguous && confidence == ConfidenceLevel::High
            {
                confidence = ConfidenceLevel::Medium;
            }
            (
                parsed.timestamp_ms,
                due_date,
                due_time,
                parsed.has_explicit_time,
                parsed.confidence,
                Some(expr),
                parsed.date.is_none(),
                time_unres,
            )
        }
        None => (
            None,
            None,
            None,
            false,
            DueConfidence::None,
            None,
            due_analysis.has_ambiguous_or_invalid_hint,
            false,
        ),
    };

    let fingerprint = compute_candidate_fingerprint(
        &message.source_metadata.message_fingerprint,
        candidate_index,
        &action_text,
    );

    let source_ref = match message.source_type {
        ConversationSourceType::Whatsapp => sanitize_source_ref(&format!(
            "whatsapp:{}#msg-{}",
            message.source_metadata.source_label, message.source_metadata.message_index
        )),
        ConversationSourceType::Email => {
            let subj_part = message
                .subject
                .as_deref()
                .map(|s| format!(" ({})", s.chars().take(60).collect::<String>()))
                .unwrap_or_default();
            sanitize_source_ref(&format!(
                "email:{}{}",
                message.source_metadata.source_label, subj_part
            ))
        }
    };

    let mut explanation = matched_rule.to_owned();
    if let Some(ref expr) = due_expression {
        explanation.push_str(&format!(
            " · Due '{}': {}",
            expr.original_text, expr.explanation
        ));
    } else if let Some(ref warn) = due_analysis.warning {
        explanation.push_str(&format!(" · {warn}"));
    } else if let Some(ref ts_warn) = message.source_metadata.timestamp_warning {
        explanation.push_str(&format!(" · {ts_warn}"));
    }

    Some(ExtractionCandidate {
        candidate_id: format!(
            "cand-{}-{}",
            message.source_metadata.message_index, candidate_index
        ),
        fingerprint,
        action_text,
        counterparty,
        owner,
        due_at_ms,
        due_date,
        due_time,
        due_has_time,
        due_timezone: context.timezone.clone(),
        due_confidence,
        due_expression,
        confidence,
        explanation,
        unresolved: UnresolvedFields {
            owner_unresolved,
            counterparty_unresolved,
            due_unresolved,
            time_unresolved,
        },
        sender: message.sender.clone(),
        source_type: message.source_type.as_source_type(),
        source_ref,
        source_message_timestamp_ms: message.timestamp_ms,
        source_excerpt: build_source_excerpt(&message.body),
        previously_decided: None,
        already_imported: false,
    })
}

fn split_into_clauses(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    for raw_part in SENTENCE_BOUNDARY_RE.split(text) {
        let trimmed = raw_part.trim();
        if trimmed.is_empty() {
            continue;
        }
        // Split comma-joined compound clauses when followed by a commitment starter or when
        // transitioning from a past update ("Draft bhej diya, final report Monday tak bhej dungi").
        let mut last = 0usize;
        for m in COMMA_SEP_RE.find_iter(trimmed) {
            let slice = trimmed[last..m.start()].trim();
            let rest = &trimmed[m.end()..];
            let is_short_greeting = slice.split_whitespace().count() <= 3
                && slice.split_whitespace().next().is_some_and(|w| {
                    matches!(w.to_ascii_lowercase().as_str(), "hi" | "hey" | "hello")
                });
            let past_then_future = PAST_TENSE_RE.is_match(slice)
                && (HINGLISH_FIRST_PERSON_COMMIT_RE.is_match(rest)
                    || ENGLISH_EXPLICIT_COMMIT_RE.is_match(rest));
            if !slice.is_empty()
                && !is_short_greeting
                && (COMMIT_STARTER_RE.is_match(rest) || past_then_future)
            {
                out.push(slice.to_owned());
                last = m.end();
            }
        }
        let tail = trimmed[last..].trim();
        if !tail.is_empty() {
            out.push(tail.to_owned());
        }
    }
    out
}

fn clean_action_text(clause: &str) -> String {
    let without_lead = LEAD_DISCOURSE_RE.replace(clause.trim(), "");
    let collapsed = without_lead
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    let trimmed = collapsed.trim_end_matches(['.', ',', ';', ' ']).trim();
    if trimmed.chars().count() <= crate::domain::promise::MAX_ACTION_TEXT_LEN {
        trimmed.to_owned()
    } else {
        trimmed
            .chars()
            .take(crate::domain::promise::MAX_ACTION_TEXT_LEN - 1)
            .collect::<String>()
            + "…"
    }
}

fn matches_self(sender: Option<&str>, self_identifiers: &[String]) -> bool {
    let Some(raw_sender) = sender else {
        return false;
    };
    let lower_sender = raw_sender.trim().to_ascii_lowercase();
    if lower_sender == "you" || lower_sender == "me" || lower_sender == "self" {
        return true;
    }
    self_identifiers.iter().any(|ident| {
        let trimmed = ident.trim().to_ascii_lowercase();
        !trimmed.is_empty()
            && (lower_sender == trimmed
                || lower_sender.contains(&format!("<{trimmed}>"))
                || lower_sender.starts_with(&format!("{trimmed} <"))
                || trimmed == extract_display_name(raw_sender).to_ascii_lowercase())
    })
}

fn extract_counterparty(
    clause: &str,
    message: &NormalizedMessage,
    context: &ExtractionContext,
    _extra_hints: &[String],
) -> (Option<String>, bool) {
    // 1. Check Hinglish "<Name> ko" before English "to <Name>", filtering out weekdays/time nouns.
    for cap in COUNTERPARTY_HINGLISH_KO_RE.captures_iter(clause) {
        let candidate = cap[1].trim();
        if is_valid_person_name(candidate) {
            return (Some(candidate.to_owned()), false);
        }
    }

    // 2. Check English "to/for/with <Name>".
    for cap in COUNTERPARTY_ENG_TO_RE.captures_iter(clause) {
        let candidate = trim_trailing_stopword(cap[1].trim());
        if is_valid_person_name(&candidate) {
            return (Some(candidate), false);
        }
    }

    // 3. Conversational addressee fallback (`you` / `aapko` / direct email recipient / 1:1 chat peer).
    if message.source_type == ConversationSourceType::Email {
        if message.recipients.len() == 1 {
            let rec = &message.recipients[0];
            if !matches_self(Some(rec), &context.self_identifiers) {
                return (Some(extract_display_name(rec)), false);
            }
        }
        if let Some(sender) = message.sender.as_deref()
            && !matches_self(Some(sender), &context.self_identifiers)
        {
            return (Some(extract_display_name(sender)), false);
        }
    }

    if let Some(default_peer) = context.default_counterparty.as_deref()
        && let Some(sender) = message.sender.as_deref()
    {
        let sender_name = extract_display_name(sender);
        if !sender_name.eq_ignore_ascii_case(default_peer)
            && (SECOND_PERSON_YOU_RE.is_match(clause) || message.recipients.len() <= 1)
        {
            return (Some(default_peer.to_owned()), false);
        }
        // If speaker IS default_peer in a 1:1 chat, they're talking to the user (`self`) unless another named counterparty existed.
    }

    (None, true)
}

fn extract_display_name(raw: &str) -> String {
    if let Some(idx) = raw.find('<') {
        let name = raw[..idx].trim().trim_matches('"').trim();
        if !name.is_empty() {
            return name.to_owned();
        }
        let email = raw[idx + 1..].trim().trim_end_matches('>').trim();
        return email.split('@').next().unwrap_or(email).to_owned();
    }
    raw.trim().to_owned()
}

fn trim_trailing_stopword(raw: &str) -> String {
    let words: Vec<&str> = raw.split_whitespace().collect();
    if words.len() == 2 && is_non_person_word(words[1]) {
        return words[0].to_owned();
    }
    raw.to_owned()
}

fn is_valid_person_name(raw: &str) -> bool {
    let trimmed = raw.trim();
    if trimmed.len() < 2 || trimmed.len() > 60 {
        return false;
    }
    let words: Vec<&str> = trimmed.split_whitespace().collect();
    if words.is_empty() || words.len() > 3 {
        return false;
    }
    !words.iter().any(|w| is_non_person_word(w))
}

fn is_non_person_word(word: &str) -> bool {
    matches!(
        word.to_ascii_lowercase().as_str(),
        "monday"
            | "tuesday"
            | "wednesday"
            | "thursday"
            | "friday"
            | "saturday"
            | "sunday"
            | "mon"
            | "tue"
            | "wed"
            | "thu"
            | "fri"
            | "sat"
            | "sun"
            | "jan"
            | "january"
            | "feb"
            | "february"
            | "mar"
            | "march"
            | "apr"
            | "april"
            | "may"
            | "jun"
            | "june"
            | "jul"
            | "july"
            | "aug"
            | "august"
            | "sep"
            | "september"
            | "oct"
            | "october"
            | "nov"
            | "november"
            | "dec"
            | "december"
            | "today"
            | "tomorrow"
            | "tonight"
            | "yesterday"
            | "eod"
            | "kal"
            | "parso"
            | "parson"
            | "aaj"
            | "shaam"
            | "subah"
            | "dopahar"
            | "raat"
            | "baje"
            | "tak"
            | "by"
            | "on"
            | "at"
            | "in"
            | "before"
            | "till"
            | "until"
            | "next"
            | "this"
            | "you"
            | "me"
            | "us"
            | "him"
            | "her"
            | "them"
            | "someone"
            | "everyone"
            | "anyone"
            | "team"
            | "client"
            | "clients"
            | "office"
            | "finance"
            | "legal"
            | "hr"
            | "engineering"
            | "design"
            | "product"
            | "management"
            | "review"
            | "test"
            | "testing"
            | "final"
            | "draft"
            | "report"
            | "deck"
            | "slides"
            | "email"
            | "mail"
            | "whatsapp"
            | "slack"
            | "zoom"
            | "google"
            | "drive"
            | "github"
            | "phase"
            | "q1"
            | "q2"
            | "q3"
            | "q4"
            | "ist"
            | "utc"
            | "pm"
            | "am"
    )
}

#[cfg(test)]
mod tests {
    use jiff::civil::Date;
    use jiff::tz::TimeZone;

    use crate::domain::import::MessageSourceMetadata;

    use super::*;

    fn ist_ms(y: i16, m: i8, d: i8, hh: i8, mm: i8) -> i64 {
        let tz = TimeZone::get("Asia/Kolkata").unwrap();
        Date::new(y, m, d)
            .unwrap()
            .at(hh, mm, 0, 0)
            .to_zoned_datetime(tz)
            .unwrap()
            .timestamp()
            .as_millisecond()
    }

    fn make_msg(sender: &str, body: &str, ts: Option<i64>) -> NormalizedMessage {
        NormalizedMessage {
            message_id: "m1".to_owned(),
            sender: Some(sender.to_owned()),
            recipients: Vec::new(),
            subject: None,
            body: body.to_owned(),
            timestamp_ms: ts,
            source_type: ConversationSourceType::Whatsapp,
            source_metadata: MessageSourceMetadata {
                source_label: "chat.txt".to_owned(),
                message_index: 1,
                thread_key: Some("chat.txt".to_owned()),
                line_number: Some(1),
                raw_timestamp: None,
                is_system: false,
                timestamp_warning: None,
                message_fingerprint: "msg-fp-1".to_owned(),
            },
        }
    }

    #[test]
    fn distinguishes_valid_commitments_from_questions_hypotheticals_past_and_third_party() {
        let extractor = RuleBasedPromiseExtractor::new();
        let ref_ms = ist_ms(2026, 12, 5, 10, 0);
        let ctx = ExtractionContext {
            timezone: "Asia/Kolkata".to_owned(),
            self_identifiers: vec!["Aarav".to_owned()],
            default_counterparty: Some("Yash".to_owned()),
        };

        // Valid commitment
        let ok = extractor.extract_from_message(
            &make_msg(
                "Aarav",
                "I'll send the deck to Yash by Friday.",
                Some(ref_ms),
            ),
            &ctx,
        );
        assert_eq!(ok.len(), 1);
        assert_eq!(ok[0].counterparty.as_deref(), Some("Yash"));
        assert_eq!(ok[0].owner, PromiseOwner::Me);
        assert!(!ok[0].unresolved.owner_unresolved);
        assert!(ok[0].due_date.as_deref() == Some("2026-12-11"));
        assert!(!ok[0].due_has_time);

        // Traps that must produce 0 false positives
        for trap in [
            "Can Yash send the deck by Friday?",
            "Maybe I'll send it next week.",
            "I sent the deck yesterday.",
            "Yash will send it to me.",
            "Please send the report by Monday.",
            "I won't be able to share the deck tomorrow.",
            "Shayad kal tak bhej dunga.",
            "Yash ko bol dena bhej de.",
            "Maine deck already bhej diya.",
            "Priya Friday ko bhej degi.",
            "Kal nahi bhej paunga sorry.",
        ] {
            let res = extractor.extract_from_message(&make_msg("Aarav", trap, Some(ref_ms)), &ctx);
            assert!(
                res.is_empty(),
                "trap unexpectedly produced candidate: '{trap}' -> {res:?}"
            );
        }
    }

    #[test]
    fn extracts_hinglish_commitments_without_inventing_friday_as_counterparty() {
        let extractor = RuleBasedPromiseExtractor::new();
        let ref_ms = ist_ms(2026, 12, 5, 10, 0);
        let ctx = ExtractionContext {
            timezone: "Asia/Kolkata".to_owned(),
            self_identifiers: vec![],
            default_counterparty: None,
        };

        let cands = extractor.extract_from_message(
            &make_msg(
                "Meera",
                "Revised budget sheet Friday ko 5 baje share kar dungi.",
                Some(ref_ms),
            ),
            &ctx,
        );
        assert_eq!(cands.len(), 1);
        assert_eq!(cands[0].counterparty, None);
        assert!(cands[0].unresolved.counterparty_unresolved);
        assert!(cands[0].unresolved.owner_unresolved);
        assert_eq!(cands[0].due_date.as_deref(), Some("2026-12-11"));
        assert_eq!(cands[0].due_time.as_deref(), Some("17:00"));
        assert!(cands[0].due_has_time);
    }
}
