use std::collections::HashMap;

use rusqlite::{Connection, OptionalExtension, Row, TransactionBehavior, params};
use uuid::Uuid;

use crate::domain::import::{
    CommitImportRequest, CommitImportResult, MAX_FINGERPRINT_LEN, PreviousDecision,
};
use crate::domain::promise::{
    MAX_ACTION_TEXT_LEN, MAX_COUNTERPARTY_LEN, MAX_RAW_INPUT_LEN, MAX_SOURCE_REF_LEN,
    normalize_optional_text, normalize_raw_input, normalize_required_text, resolve_timezone,
    validate_due_ms,
};
use crate::domain::{
    CreatePromiseInput, DueConfidence, EligibleReminderRecord, ListPromisesQuery,
    NotificationActionOutcome, Promise, PromiseOwner, PromiseReminderState, PromiseStatus,
    SourceType, UpdatePromiseInput, now_unix_ms, parse_promise_id,
};

use crate::domain::VersionVector;
use crate::sync::crypto::LocalSyncIdentity;

use super::error::StorageError;
use super::sync_repository;

pub(crate) const PROMISE_COLUMNS: &str = "\
    id, action_text, counterparty, owner, raw_input, source_type, source_ref, \
    due_at_ms, due_timezone, due_confidence, status, created_at_ms, updated_at_ms, \
    completed_at_ms, snoozed_until_ms, due_has_time, import_fingerprint";

const MAX_DELIVERY_ERROR_LEN: usize = 240;

pub(crate) fn map_promise_row(row: &Row<'_>) -> rusqlite::Result<Promise> {
    let owner_raw: String = row.get(3)?;
    let source_raw: String = row.get(5)?;
    let confidence_raw: String = row.get(9)?;
    let status_raw: String = row.get(10)?;
    let due_has_time_int: i64 = row.get(15)?;

    let owner = PromiseOwner::parse(&owner_raw).map_err(|msg| {
        rusqlite::Error::FromSqlConversionFailure(
            3,
            rusqlite::types::Type::Text,
            Box::new(std::io::Error::new(std::io::ErrorKind::InvalidData, msg)),
        )
    })?;
    let source_type = SourceType::parse(&source_raw).map_err(|msg| {
        rusqlite::Error::FromSqlConversionFailure(
            5,
            rusqlite::types::Type::Text,
            Box::new(std::io::Error::new(std::io::ErrorKind::InvalidData, msg)),
        )
    })?;
    let due_confidence = DueConfidence::parse(&confidence_raw).map_err(|msg| {
        rusqlite::Error::FromSqlConversionFailure(
            9,
            rusqlite::types::Type::Text,
            Box::new(std::io::Error::new(std::io::ErrorKind::InvalidData, msg)),
        )
    })?;
    let status = PromiseStatus::parse(&status_raw).map_err(|msg| {
        rusqlite::Error::FromSqlConversionFailure(
            10,
            rusqlite::types::Type::Text,
            Box::new(std::io::Error::new(std::io::ErrorKind::InvalidData, msg)),
        )
    })?;

    Ok(Promise {
        id: row.get(0)?,
        action_text: row.get(1)?,
        counterparty: row.get(2)?,
        owner,
        raw_input: row.get(4)?,
        source_type,
        source_ref: row.get(6)?,
        due_at_ms: row.get(7)?,
        due_has_time: due_has_time_int != 0,
        due_timezone: row.get(8)?,
        due_confidence,
        status,
        created_at_ms: row.get(11)?,
        updated_at_ms: row.get(12)?,
        completed_at_ms: row.get(13)?,
        snoozed_until_ms: row.get(14)?,
        import_fingerprint: row.get(16)?,
    })
}

fn insert_promise_in_tx(
    tx: &rusqlite::Transaction<'_>,
    input: CreatePromiseInput,
    due_has_time: bool,
    import_fingerprint: Option<String>,
    sync_actor: Option<&LocalSyncIdentity>,
) -> Result<Promise, StorageError> {
    let action_text =
        normalize_required_text("action_text", &input.action_text, MAX_ACTION_TEXT_LEN)
            .map_err(StorageError::InvalidInput)?;

    let raw_input = match input.raw_input.as_deref() {
        Some(raw) if !raw.trim().is_empty() => {
            normalize_raw_input(raw, MAX_RAW_INPUT_LEN).map_err(StorageError::InvalidInput)?
        }
        Some(raw)
            if raw.contains('\0')
                || raw
                    .chars()
                    .any(|c| c.is_control() && !matches!(c, '\n' | '\r' | '\t')) =>
        {
            return Err(StorageError::InvalidInput(
                "raw_input contains disallowed control characters".to_owned(),
            ));
        }
        _ => action_text.clone(),
    };

    let counterparty = normalize_optional_text(
        "counterparty",
        input.counterparty.as_deref(),
        MAX_COUNTERPARTY_LEN,
    )
    .map_err(StorageError::InvalidInput)?;

    let source_ref = normalize_optional_text(
        "source_ref",
        input.source_ref.as_deref(),
        MAX_SOURCE_REF_LEN,
    )
    .map_err(StorageError::InvalidInput)?;

    let normalized_fingerprint = normalize_optional_text(
        "import_fingerprint",
        import_fingerprint.as_deref(),
        MAX_FINGERPRINT_LEN,
    )
    .map_err(StorageError::InvalidInput)?;

    let source_type = input.source_type.unwrap_or(SourceType::Manual);
    let owner = input.owner.unwrap_or(PromiseOwner::Me);
    let due_at_ms = validate_due_ms(input.due_at_ms).map_err(StorageError::InvalidInput)?;
    let due_timezone =
        resolve_timezone(input.due_timezone.as_deref()).map_err(StorageError::InvalidInput)?;

    if due_at_ms.is_none()
        && let Some(explicit) = input.due_confidence
        && explicit != DueConfidence::None
    {
        return Err(StorageError::InvalidInput(
            "due_confidence must be 'none' when due_at_ms is not set".to_owned(),
        ));
    }

    let (final_due_at_ms, due_confidence) =
        if source_type == SourceType::QuickCapture && due_at_ms.is_none() {
            (None, DueConfidence::None)
        } else if let Some(explicit) = input.due_confidence {
            (due_at_ms, explicit)
        } else if due_at_ms.is_some() {
            (due_at_ms, DueConfidence::Exact)
        } else {
            (None, DueConfidence::None)
        };

    let effective_due_has_time = final_due_at_ms.is_some() && due_has_time;
    let now = now_unix_ms();
    let promise = Promise {
        id: Uuid::now_v7().hyphenated().to_string(),
        action_text,
        counterparty,
        owner,
        raw_input,
        source_type,
        source_ref,
        due_at_ms: final_due_at_ms,
        due_has_time: effective_due_has_time,
        due_timezone,
        due_confidence,
        status: PromiseStatus::Open,
        created_at_ms: now,
        updated_at_ms: now,
        completed_at_ms: None,
        snoozed_until_ms: None,
        import_fingerprint: normalized_fingerprint,
    };

    tx.execute(
        "INSERT INTO promises (
            id, action_text, counterparty, owner, raw_input, source_type, source_ref,
            due_at_ms, due_timezone, due_confidence, status, created_at_ms, updated_at_ms,
            completed_at_ms, snoozed_until_ms, due_has_time, import_fingerprint
        ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17)",
        params![
            &promise.id,
            &promise.action_text,
            &promise.counterparty,
            promise.owner.as_str(),
            &promise.raw_input,
            promise.source_type.as_str(),
            &promise.source_ref,
            promise.due_at_ms,
            &promise.due_timezone,
            promise.due_confidence.as_str(),
            promise.status.as_str(),
            promise.created_at_ms,
            promise.updated_at_ms,
            promise.completed_at_ms,
            promise.snoozed_until_ms,
            i64::from(promise.due_has_time),
            &promise.import_fingerprint,
        ],
    )?;

    sync_repository::record_local_promise_change_in_tx(tx, &promise, sync_actor)?;

    Ok(promise)
}

pub fn create_promise(
    conn: &mut Connection,
    input: CreatePromiseInput,
) -> Result<Promise, StorageError> {
    create_promise_with_details_sync(conn, input, true, None, None)
}

pub fn create_promise_with_details(
    conn: &mut Connection,
    input: CreatePromiseInput,
    due_has_time: bool,
    import_fingerprint: Option<String>,
) -> Result<Promise, StorageError> {
    create_promise_with_details_sync(conn, input, due_has_time, import_fingerprint, None)
}

pub fn create_promise_with_details_sync(
    conn: &mut Connection,
    input: CreatePromiseInput,
    due_has_time: bool,
    import_fingerprint: Option<String>,
    sync_actor: Option<&LocalSyncIdentity>,
) -> Result<Promise, StorageError> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let promise = insert_promise_in_tx(&tx, input, due_has_time, import_fingerprint, sync_actor)?;
    tx.commit()?;
    Ok(promise)
}

pub fn get_promise(conn: &Connection, id: &str) -> Result<Promise, StorageError> {
    let canonical_id = parse_promise_id(id).map_err(StorageError::InvalidInput)?;
    let sql = format!("SELECT {PROMISE_COLUMNS} FROM promises WHERE id = ?1");
    let found = conn
        .query_row(&sql, params![&canonical_id], map_promise_row)
        .optional()?;
    found.ok_or(StorageError::NotFound(canonical_id))
}

pub fn list_promises(
    conn: &Connection,
    query: ListPromisesQuery,
) -> Result<Vec<Promise>, StorageError> {
    match query.status {
        Some(PromiseStatus::Open) => {
            let sql = format!(
                "SELECT {PROMISE_COLUMNS} FROM promises \
                 WHERE status = 'open' \
                 ORDER BY CASE WHEN due_at_ms IS NULL THEN 1 ELSE 0 END ASC, \
                          due_at_ms ASC, created_at_ms DESC, id ASC"
            );
            let mut stmt = conn.prepare(&sql)?;
            let rows = stmt.query_map([], map_promise_row)?;
            rows.collect::<rusqlite::Result<Vec<_>>>()
                .map_err(Into::into)
        }
        Some(status @ (PromiseStatus::Done | PromiseStatus::Cancelled)) => {
            let sql = format!(
                "SELECT {PROMISE_COLUMNS} FROM promises \
                 WHERE status = ?1 \
                 ORDER BY COALESCE(completed_at_ms, updated_at_ms) DESC, id ASC"
            );
            let mut stmt = conn.prepare(&sql)?;
            let rows = stmt.query_map(params![status.as_str()], map_promise_row)?;
            rows.collect::<rusqlite::Result<Vec<_>>>()
                .map_err(Into::into)
        }
        None => {
            let sql = format!(
                "SELECT {PROMISE_COLUMNS} FROM promises \
                 ORDER BY CASE status WHEN 'open' THEN 0 WHEN 'done' THEN 1 ELSE 2 END ASC, \
                          CASE WHEN due_at_ms IS NULL THEN 1 ELSE 0 END ASC, \
                          due_at_ms ASC, updated_at_ms DESC, id ASC"
            );
            let mut stmt = conn.prepare(&sql)?;
            let rows = stmt.query_map([], map_promise_row)?;
            rows.collect::<rusqlite::Result<Vec<_>>>()
                .map_err(Into::into)
        }
    }
}

fn load_open_promise(
    tx: &rusqlite::Transaction<'_>,
    canonical_id: &str,
    action_verb: &str,
) -> Result<Promise, StorageError> {
    let select_sql = format!("SELECT {PROMISE_COLUMNS} FROM promises WHERE id = ?1");
    let promise = tx
        .query_row(&select_sql, params![canonical_id], map_promise_row)
        .optional()?
        .ok_or_else(|| StorageError::NotFound(canonical_id.to_owned()))?;

    if promise.status != PromiseStatus::Open {
        return Err(StorageError::InvalidStateTransition(format!(
            "Only open promises can be {action_verb}; promise is already '{}'.",
            promise.status.as_str()
        )));
    }
    Ok(promise)
}

pub fn update_promise(
    conn: &mut Connection,
    input: UpdatePromiseInput,
) -> Result<Promise, StorageError> {
    update_promise_with_due_flag_sync(conn, input, None, None)
}

pub fn update_promise_with_due_flag(
    conn: &mut Connection,
    input: UpdatePromiseInput,
    due_has_time_override: Option<bool>,
) -> Result<Promise, StorageError> {
    update_promise_with_due_flag_sync(conn, input, due_has_time_override, None)
}

pub fn update_promise_with_due_flag_sync(
    conn: &mut Connection,
    input: UpdatePromiseInput,
    due_has_time_override: Option<bool>,
    sync_actor: Option<&LocalSyncIdentity>,
) -> Result<Promise, StorageError> {
    let canonical_id = parse_promise_id(&input.id).map_err(StorageError::InvalidInput)?;

    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let mut promise = load_open_promise(&tx, &canonical_id, "edited")?;
    let prev_action_text = promise.action_text.clone();
    let prev_counterparty = promise.counterparty.clone();
    let prev_owner = promise.owner;
    let prev_due_at_ms = promise.due_at_ms;
    let prev_due_has_time = promise.due_has_time;
    let prev_due_timezone = promise.due_timezone.clone();
    let prev_due_confidence = promise.due_confidence;
    let prev_snoozed_until_ms = promise.snoozed_until_ms;

    if let Some(action_text) = input.action_text {
        promise.action_text =
            normalize_required_text("action_text", &action_text, MAX_ACTION_TEXT_LEN)
                .map_err(StorageError::InvalidInput)?;
    }

    if let Some(counterparty_opt) = input.counterparty {
        promise.counterparty = normalize_optional_text(
            "counterparty",
            counterparty_opt.as_deref(),
            MAX_COUNTERPARTY_LEN,
        )
        .map_err(StorageError::InvalidInput)?;
    }

    if let Some(owner) = input.owner {
        promise.owner = owner;
    }

    if let Some(due_opt) = input.due_at_ms {
        promise.due_at_ms = validate_due_ms(due_opt).map_err(StorageError::InvalidInput)?;
        if promise.due_at_ms.is_none() && input.due_confidence.is_none() {
            promise.due_confidence = DueConfidence::None;
        } else if promise.due_at_ms.is_some()
            && input.due_confidence.is_none()
            && promise.due_confidence == DueConfidence::None
        {
            promise.due_confidence = DueConfidence::Exact;
        }
        if promise.due_at_ms.is_some() && due_has_time_override.is_none() {
            promise.due_has_time = true;
        }
    }

    if let Some(explicit_has_time) = due_has_time_override {
        promise.due_has_time = promise.due_at_ms.is_some() && explicit_has_time;
    } else if promise.due_at_ms.is_none() {
        promise.due_has_time = false;
    }

    if let Some(due_confidence) = input.due_confidence {
        promise.due_confidence = due_confidence;
    }

    if promise.due_at_ms.is_none() && promise.due_confidence != DueConfidence::None {
        return Err(StorageError::InvalidInput(
            "due_confidence must be 'none' when due_at_ms is not set".to_owned(),
        ));
    }

    if let Some(due_timezone) = input.due_timezone {
        if due_timezone.trim().is_empty() {
            return Err(StorageError::InvalidInput(
                "due_timezone cannot be empty".to_owned(),
            ));
        }
        promise.due_timezone =
            resolve_timezone(Some(&due_timezone)).map_err(StorageError::InvalidInput)?;
    }

    // Domain rule: snoozing records deferment metadata locally without mutating open lifecycle or sync state.
    if let Some(snooze_opt) = input.snoozed_until_ms {
        promise.snoozed_until_ms =
            validate_due_ms(snooze_opt).map_err(StorageError::InvalidInput)?;
    }

    let now = now_unix_ms().max(promise.created_at_ms);
    promise.updated_at_ms = now;

    let affected = tx.execute(
        "UPDATE promises SET
            action_text = ?2,
            counterparty = ?3,
            owner = ?4,
            due_at_ms = ?5,
            due_timezone = ?6,
            due_confidence = ?7,
            snoozed_until_ms = ?8,
            updated_at_ms = ?9,
            due_has_time = ?10
         WHERE id = ?1 AND status = 'open'",
        params![
            &promise.id,
            &promise.action_text,
            &promise.counterparty,
            promise.owner.as_str(),
            promise.due_at_ms,
            &promise.due_timezone,
            promise.due_confidence.as_str(),
            promise.snoozed_until_ms,
            promise.updated_at_ms,
            i64::from(promise.due_has_time),
        ],
    )?;
    if affected == 0 {
        return Err(StorageError::InvalidStateTransition(
            "Only open promises can be edited.".to_owned(),
        ));
    }

    let schedule_changed = promise.due_at_ms != prev_due_at_ms
        || promise.due_has_time != prev_due_has_time
        || promise.due_timezone != prev_due_timezone
        || promise.snoozed_until_ms != prev_snoozed_until_ms;
    if schedule_changed {
        tx.execute(
            "DELETE FROM promise_reminders WHERE promise_id = ?1",
            params![&promise.id],
        )?;
    }

    let sync_fields_changed = promise.action_text != prev_action_text
        || promise.counterparty != prev_counterparty
        || promise.owner != prev_owner
        || promise.due_at_ms != prev_due_at_ms
        || promise.due_has_time != prev_due_has_time
        || promise.due_timezone != prev_due_timezone
        || promise.due_confidence != prev_due_confidence;
    if sync_fields_changed {
        sync_repository::record_local_promise_change_in_tx(&tx, &promise, sync_actor)?;
    }

    tx.commit()?;

    Ok(promise)
}

pub fn complete_promise(conn: &mut Connection, id: &str) -> Result<Promise, StorageError> {
    complete_promise_sync(conn, id, None)
}

pub fn complete_promise_sync(
    conn: &mut Connection,
    id: &str,
    sync_actor: Option<&LocalSyncIdentity>,
) -> Result<Promise, StorageError> {
    let canonical_id = parse_promise_id(id).map_err(StorageError::InvalidInput)?;
    let now = now_unix_ms();

    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let mut promise = load_open_promise(&tx, &canonical_id, "completed")?;

    let updated_at = now.max(promise.created_at_ms);

    promise.status = PromiseStatus::Done;
    promise.completed_at_ms = Some(updated_at);
    promise.snoozed_until_ms = None;
    promise.updated_at_ms = updated_at;

    let affected = tx.execute(
        "UPDATE promises
         SET status = 'done',
             completed_at_ms = ?2,
             snoozed_until_ms = NULL,
             updated_at_ms = ?2
         WHERE id = ?1 AND status = 'open'",
        params![&promise.id, updated_at],
    )?;
    if affected == 0 {
        return Err(StorageError::InvalidStateTransition(
            "Only open promises can be completed.".to_owned(),
        ));
    }
    tx.execute(
        "DELETE FROM promise_reminders WHERE promise_id = ?1",
        params![&promise.id],
    )?;
    sync_repository::record_local_promise_change_in_tx(&tx, &promise, sync_actor)?;
    tx.commit()?;

    Ok(promise)
}

pub fn cancel_promise(conn: &mut Connection, id: &str) -> Result<Promise, StorageError> {
    cancel_promise_sync(conn, id, None)
}

pub fn cancel_promise_sync(
    conn: &mut Connection,
    id: &str,
    sync_actor: Option<&LocalSyncIdentity>,
) -> Result<Promise, StorageError> {
    let canonical_id = parse_promise_id(id).map_err(StorageError::InvalidInput)?;
    let now = now_unix_ms();

    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let mut promise = load_open_promise(&tx, &canonical_id, "cancelled")?;

    let updated_at = now.max(promise.created_at_ms);

    promise.status = PromiseStatus::Cancelled;
    promise.completed_at_ms = None;
    promise.snoozed_until_ms = None;
    promise.updated_at_ms = updated_at;

    let affected = tx.execute(
        "UPDATE promises
         SET status = 'cancelled',
             completed_at_ms = NULL,
             snoozed_until_ms = NULL,
             updated_at_ms = ?2
         WHERE id = ?1 AND status = 'open'",
        params![&promise.id, updated_at],
    )?;
    if affected == 0 {
        return Err(StorageError::InvalidStateTransition(
            "Only open promises can be cancelled.".to_owned(),
        ));
    }
    tx.execute(
        "DELETE FROM promise_reminders WHERE promise_id = ?1",
        params![&promise.id],
    )?;
    sync_repository::record_local_promise_change_in_tx(&tx, &promise, sync_actor)?;
    tx.commit()?;

    Ok(promise)
}

pub fn delete_promise(conn: &mut Connection, id: &str) -> Result<(), StorageError> {
    delete_promise_sync(conn, id, None)
}

pub fn delete_promise_sync(
    conn: &mut Connection,
    id: &str,
    sync_actor: Option<&LocalSyncIdentity>,
) -> Result<(), StorageError> {
    let canonical_id = parse_promise_id(id).map_err(StorageError::InvalidInput)?;

    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let existing_vv_raw: Option<String> = tx
        .query_row(
            "SELECT sync_version FROM promises WHERE id = ?1",
            params![&canonical_id],
            |r| r.get(0),
        )
        .optional()?;
    let Some(vv_raw) = existing_vv_raw else {
        return Err(StorageError::NotFound(canonical_id));
    };
    let existing_vv = VersionVector::parse_json(&vv_raw).map_err(StorageError::InvalidInput)?;

    let affected = tx.execute("DELETE FROM promises WHERE id = ?1", params![&canonical_id])?;
    if affected == 0 {
        return Err(StorageError::NotFound(canonical_id));
    }
    sync_repository::record_local_tombstone_in_tx(
        &tx,
        &canonical_id,
        &existing_vv,
        now_unix_ms(),
        sync_actor,
    )?;
    tx.commit()?;
    Ok(())
}

/// Checks persistent encrypted history to detect already accepted or previously rejected fingerprints.
pub fn lookup_import_decisions(
    conn: &Connection,
    fingerprints: &[String],
) -> Result<HashMap<String, PreviousDecision>, StorageError> {
    let mut results = HashMap::new();
    if fingerprints.is_empty() {
        return Ok(results);
    }

    let mut decision_stmt =
        conn.prepare("SELECT decision FROM import_fingerprints WHERE fingerprint = ?1")?;
    let mut promise_stmt =
        conn.prepare("SELECT id FROM promises WHERE import_fingerprint = ?1 LIMIT 1")?;

    for fp in fingerprints {
        let trimmed = fp.trim();
        if trimmed.is_empty() {
            continue;
        }
        let existing_promise: Option<String> = promise_stmt
            .query_row(params![trimmed], |r| r.get(0))
            .optional()?;
        if existing_promise.is_some() {
            results.insert(trimmed.to_owned(), PreviousDecision::Accepted);
            continue;
        }

        let decision_raw: Option<String> = decision_stmt
            .query_row(params![trimmed], |r| r.get(0))
            .optional()?;
        if let Some(raw) = decision_raw {
            match raw.as_str() {
                "accepted" => {
                    results.insert(trimmed.to_owned(), PreviousDecision::Accepted);
                }
                "rejected" => {
                    results.insert(trimmed.to_owned(), PreviousDecision::Rejected);
                }
                _ => {}
            }
        }
    }

    Ok(results)
}

/// Persists reviewed import decisions atomically inside a single SQLCipher transaction.
/// Accepted candidates create validated promises with persistent dedup fingerprints;
/// rejected candidates record rejection decisions only and NEVER create promise rows.
pub fn commit_import_review(
    conn: &mut Connection,
    req: CommitImportRequest,
) -> Result<CommitImportResult, StorageError> {
    commit_import_review_sync(conn, req, None)
}

pub fn commit_import_review_sync(
    conn: &mut Connection,
    req: CommitImportRequest,
    sync_actor: Option<&LocalSyncIdentity>,
) -> Result<CommitImportResult, StorageError> {
    if !matches!(req.source_type, SourceType::Whatsapp | SourceType::Email) {
        return Err(StorageError::InvalidInput(
            "import batch source_type must be 'whatsapp' or 'email'".to_owned(),
        ));
    }

    let source_name = normalize_required_text("source_name", &req.source_name, MAX_SOURCE_REF_LEN)
        .map_err(StorageError::InvalidInput)?;
    let source_hash = normalize_required_text("source_hash", &req.source_hash, MAX_FINGERPRINT_LEN)
        .map_err(StorageError::InvalidInput)?;

    let total_messages = i64::try_from(req.total_messages)
        .map_err(|_| StorageError::InvalidInput("total_messages exceeds limit".to_owned()))?;
    let candidate_count = i64::try_from(req.candidate_count)
        .map_err(|_| StorageError::InvalidInput("candidate_count exceeds limit".to_owned()))?;

    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let batch_id = Uuid::now_v7().hyphenated().to_string();
    let now = now_unix_ms();

    tx.execute(
        "INSERT INTO import_batches (
            id, source_type, source_name, source_hash, total_messages,
            candidate_count, accepted_count, rejected_count, imported_at_ms
        ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, 0, 0, ?7)",
        params![
            &batch_id,
            req.source_type.as_str(),
            &source_name,
            &source_hash,
            total_messages,
            candidate_count,
            now,
        ],
    )?;

    let mut created_promises = Vec::new();
    let mut accepted_count = 0usize;
    let mut rejected_count = 0usize;
    let mut skipped_duplicates = 0usize;
    let mut seen_in_batch = std::collections::HashSet::new();

    for decision in req.decisions {
        let fingerprint =
            normalize_required_text("fingerprint", &decision.fingerprint, MAX_FINGERPRINT_LEN)
                .map_err(StorageError::InvalidInput)?;

        if !seen_in_batch.insert(fingerprint.clone()) {
            skipped_duplicates += 1;
            continue;
        }

        let source_ref = normalize_optional_text(
            "source_ref",
            decision.source_ref.as_deref(),
            MAX_SOURCE_REF_LEN,
        )
        .map_err(StorageError::InvalidInput)?;

        let existing_promise: Option<String> = tx
            .query_row(
                "SELECT id FROM promises WHERE import_fingerprint = ?1 LIMIT 1",
                params![&fingerprint],
                |r| r.get(0),
            )
            .optional()?;
        let existing_decision: Option<String> = tx
            .query_row(
                "SELECT decision FROM import_fingerprints WHERE fingerprint = ?1 LIMIT 1",
                params![&fingerprint],
                |r| r.get(0),
            )
            .optional()?;

        if decision.accept {
            if existing_promise.is_some() || existing_decision.as_deref() == Some("accepted") {
                skipped_duplicates += 1;
                continue;
            }

            let created = insert_promise_in_tx(
                &tx,
                CreatePromiseInput {
                    action_text: decision.action_text,
                    counterparty: decision.counterparty,
                    owner: decision.owner,
                    raw_input: decision.raw_input,
                    source_type: Some(req.source_type),
                    source_ref: source_ref.clone(),
                    due_at_ms: decision.due_at_ms,
                    due_timezone: decision.due_timezone,
                    due_confidence: decision.due_confidence,
                },
                decision.due_has_time.unwrap_or(false),
                Some(fingerprint.clone()),
                sync_actor,
            )?;

            tx.execute(
                "INSERT INTO import_fingerprints (
                    fingerprint, batch_id, source_type, source_ref, decision, promise_id, decided_at_ms
                ) VALUES (?1, ?2, ?3, ?4, 'accepted', ?5, ?6)
                ON CONFLICT(fingerprint) DO UPDATE SET
                    batch_id = excluded.batch_id,
                    source_ref = excluded.source_ref,
                    decision = 'accepted',
                    promise_id = excluded.promise_id,
                    decided_at_ms = excluded.decided_at_ms",
                params![
                    &fingerprint,
                    &batch_id,
                    req.source_type.as_str(),
                    &source_ref,
                    &created.id,
                    now,
                ],
            )?;

            created_promises.push(created);
            accepted_count += 1;
        } else {
            // Do not overwrite an already-accepted promise record with a rejection.
            if existing_promise.is_some() || existing_decision.as_deref() == Some("accepted") {
                skipped_duplicates += 1;
                continue;
            }

            tx.execute(
                "INSERT INTO import_fingerprints (
                    fingerprint, batch_id, source_type, source_ref, decision, promise_id, decided_at_ms
                ) VALUES (?1, ?2, ?3, ?4, 'rejected', NULL, ?5)
                ON CONFLICT(fingerprint) DO UPDATE SET
                    batch_id = excluded.batch_id,
                    source_ref = excluded.source_ref,
                    decision = 'rejected',
                    promise_id = NULL,
                    decided_at_ms = excluded.decided_at_ms",
                params![
                    &fingerprint,
                    &batch_id,
                    req.source_type.as_str(),
                    &source_ref,
                    now,
                ],
            )?;
            rejected_count += 1;
        }
    }

    tx.execute(
        "UPDATE import_batches
         SET accepted_count = ?2, rejected_count = ?3
         WHERE id = ?1",
        params![
            &batch_id,
            i64::try_from(accepted_count).unwrap_or(i64::MAX),
            i64::try_from(rejected_count).unwrap_or(i64::MAX),
        ],
    )?;

    tx.commit()?;

    Ok(CommitImportResult {
        batch_id,
        created_promises,
        accepted_count,
        rejected_count,
        skipped_duplicates,
    })
}

const REMINDER_COLUMNS: &str = "\
    promise_id, reminder_presented, presented_due_ms, last_notified_at_ms, \
    delivery_attempts, next_retry_at_ms, last_delivery_error, active_delivery_token, \
    os_notification_id, updated_at_ms";

fn map_reminder_state_at(row: &Row<'_>, offset: usize) -> rusqlite::Result<PromiseReminderState> {
    let presented_int: i64 = row.get(offset + 1)?;
    let attempts_int: i64 = row.get(offset + 4)?;
    Ok(PromiseReminderState {
        promise_id: row.get(offset)?,
        reminder_presented: presented_int != 0,
        presented_due_ms: row.get(offset + 2)?,
        last_notified_at_ms: row.get(offset + 3)?,
        delivery_attempts: u32::try_from(attempts_int.max(0)).unwrap_or(u32::MAX),
        next_retry_at_ms: row.get(offset + 5)?,
        last_delivery_error: row.get(offset + 6)?,
        active_delivery_token: row.get(offset + 7)?,
        os_notification_id: row.get(offset + 8)?,
        updated_at_ms: row.get(offset + 9)?,
    })
}

fn load_reminder_in_conn(
    conn: &Connection,
    canonical_id: &str,
) -> Result<Option<PromiseReminderState>, StorageError> {
    let sql = format!("SELECT {REMINDER_COLUMNS} FROM promise_reminders WHERE promise_id = ?1");
    conn.query_row(&sql, params![canonical_id], |row| {
        map_reminder_state_at(row, 0)
    })
    .optional()
    .map_err(Into::into)
}

fn sanitize_delivery_text(raw: &str, max_len: usize) -> String {
    let cleaned: String = raw
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    let trimmed = cleaned.trim();
    if trimmed.chars().count() <= max_len {
        trimmed.to_owned()
    } else {
        trimmed.chars().take(max_len).collect()
    }
}

/// Lists only open promises with a scheduled due date or pending snooze along with persistent reminder state.
pub fn list_eligible_reminders(
    conn: &Connection,
) -> Result<Vec<EligibleReminderRecord>, StorageError> {
    let sql = "\
        SELECT \
            p.id, p.action_text, p.counterparty, p.owner, p.raw_input, p.source_type, p.source_ref, \
            p.due_at_ms, p.due_timezone, p.due_confidence, p.status, p.created_at_ms, p.updated_at_ms, \
            p.completed_at_ms, p.snoozed_until_ms, p.due_has_time, p.import_fingerprint, \
            pr.promise_id, pr.reminder_presented, pr.presented_due_ms, pr.last_notified_at_ms, \
            pr.delivery_attempts, pr.next_retry_at_ms, pr.last_delivery_error, pr.active_delivery_token, \
            pr.os_notification_id, pr.updated_at_ms \
        FROM promises p \
        LEFT JOIN promise_reminders pr ON pr.promise_id = p.id \
        WHERE p.status = 'open' AND (p.due_at_ms IS NOT NULL OR p.snoozed_until_ms IS NOT NULL) \
        ORDER BY COALESCE(p.snoozed_until_ms, p.due_at_ms) ASC, p.created_at_ms ASC, p.id ASC";

    let mut stmt = conn.prepare(sql)?;
    let rows = stmt.query_map([], |row| {
        let promise = map_promise_row(row)?;
        let maybe_pid: Option<String> = row.get(17)?;
        let reminder = if maybe_pid.is_some() {
            Some(map_reminder_state_at(row, 17)?)
        } else {
            None
        };
        Ok(EligibleReminderRecord { promise, reminder })
    })?;

    rows.collect::<rusqlite::Result<Vec<_>>>()
        .map_err(Into::into)
}

/// Fetches persisted reminder tracking metadata for a given promise UUID, if any.
pub fn get_reminder_state(
    conn: &Connection,
    id: &str,
) -> Result<Option<PromiseReminderState>, StorageError> {
    let canonical_id = parse_promise_id(id).map_err(StorageError::InvalidInput)?;
    load_reminder_in_conn(conn, &canonical_id)
}

/// Optimistically claims an eligible due reminder before invoking the OS notification backend so
/// fast user action clicks immediately observe the active delivery token without race conditions,
/// while returning any prior OS notification ID so duplicates can be replaced cleanly.
pub fn claim_due_reminder_dispatch(
    conn: &mut Connection,
    promise_id: &str,
    target_due_ms: i64,
    now_ms: i64,
    delivery_token: &str,
) -> Result<Option<Option<String>>, StorageError> {
    let canonical_id = parse_promise_id(promise_id).map_err(StorageError::InvalidInput)?;
    let token = normalize_required_text("delivery_token", delivery_token, MAX_FINGERPRINT_LEN)
        .map_err(StorageError::InvalidInput)?;
    if target_due_ms < 0 || now_ms < 0 {
        return Err(StorageError::InvalidInput(
            "dispatch timestamps must be non-negative".to_owned(),
        ));
    }

    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let select_sql = format!("SELECT {PROMISE_COLUMNS} FROM promises WHERE id = ?1");
    let Some(promise) = tx
        .query_row(&select_sql, params![&canonical_id], map_promise_row)
        .optional()?
    else {
        return Ok(None);
    };

    if promise.status != PromiseStatus::Open
        || (promise.due_at_ms.is_none() && promise.snoozed_until_ms.is_none())
    {
        return Ok(None);
    }

    if let Some(snoozed_until) = promise.snoozed_until_ms
        && snoozed_until != target_due_ms
    {
        return Ok(None);
    }

    let existing = load_reminder_in_conn(&tx, &canonical_id)?;
    if let Some(ref cur) = existing {
        if cur.reminder_presented && cur.presented_due_ms == Some(target_due_ms) {
            return Ok(None);
        }
        if cur
            .next_retry_at_ms
            .is_some_and(|retry_at| now_ms < retry_at)
        {
            return Ok(None);
        }
    }

    let next_attempts = existing
        .as_ref()
        .map_or(1, |cur| cur.delivery_attempts.saturating_add(1));
    let prev_os_id = existing.and_then(|cur| cur.os_notification_id);

    tx.execute(
        "INSERT INTO promise_reminders (
            promise_id, reminder_presented, presented_due_ms, last_notified_at_ms,
            delivery_attempts, next_retry_at_ms, last_delivery_error, active_delivery_token,
            os_notification_id, updated_at_ms
        ) VALUES (?1, 1, ?2, ?3, ?4, NULL, NULL, ?5, ?6, ?3)
        ON CONFLICT(promise_id) DO UPDATE SET
            reminder_presented = 1,
            presented_due_ms = excluded.presented_due_ms,
            last_notified_at_ms = excluded.last_notified_at_ms,
            delivery_attempts = excluded.delivery_attempts,
            next_retry_at_ms = NULL,
            last_delivery_error = NULL,
            active_delivery_token = excluded.active_delivery_token,
            updated_at_ms = excluded.updated_at_ms",
        params![
            &canonical_id,
            target_due_ms,
            now_ms,
            i64::from(next_attempts),
            &token,
            &prev_os_id,
        ],
    )?;

    tx.commit()?;
    Ok(Some(prev_os_id))
}

/// Records the outcome of calling the OS notification API for a previously claimed token.
/// If delivery failed, resets `reminder_presented = 0` and records bounded retry backoff while
/// never overwriting an intervening user `Done` or `Snooze` click that already consumed the token.
pub fn record_reminder_delivery_result(
    conn: &mut Connection,
    promise_id: &str,
    delivery_token: &str,
    os_notification_id: Option<&str>,
    error_summary: Option<&str>,
    now_ms: i64,
    next_retry_at_ms: Option<i64>,
) -> Result<(), StorageError> {
    let canonical_id = parse_promise_id(promise_id).map_err(StorageError::InvalidInput)?;
    let token = normalize_required_text("delivery_token", delivery_token, MAX_FINGERPRINT_LEN)
        .map_err(StorageError::InvalidInput)?;

    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    if let Some(err_raw) = error_summary {
        let sanitized_err = sanitize_delivery_text(err_raw, MAX_DELIVERY_ERROR_LEN);
        tx.execute(
            "UPDATE promise_reminders
             SET reminder_presented = 0,
                 presented_due_ms = NULL,
                 next_retry_at_ms = ?3,
                 last_delivery_error = ?4,
                 active_delivery_token = NULL,
                 updated_at_ms = ?5
             WHERE promise_id = ?1 AND active_delivery_token = ?2",
            params![
                &canonical_id,
                &token,
                next_retry_at_ms,
                sanitized_err,
                now_ms
            ],
        )?;
    } else {
        let sanitized_os_id = os_notification_id
            .map(|id| sanitize_delivery_text(id, MAX_SOURCE_REF_LEN))
            .filter(|id| !id.is_empty());
        tx.execute(
            "UPDATE promise_reminders
             SET os_notification_id = COALESCE(?3, os_notification_id),
                 last_delivery_error = NULL,
                 updated_at_ms = ?4
             WHERE promise_id = ?1 AND active_delivery_token = ?2",
            params![&canonical_id, &token, sanitized_os_id, now_ms],
        )?;
    }
    tx.commit()?;
    Ok(())
}

fn prepare_open_notification_target(
    tx: &rusqlite::Transaction<'_>,
    promise_id: &str,
    delivery_token: &str,
) -> Result<Result<Promise, NotificationActionOutcome>, StorageError> {
    let Ok(canonical_id) = parse_promise_id(promise_id) else {
        return Ok(Err(NotificationActionOutcome::InvalidMetadata(
            "invalid_promise_id".to_owned(),
        )));
    };
    let Ok(token) = normalize_required_text("delivery_token", delivery_token, MAX_FINGERPRINT_LEN)
    else {
        return Ok(Err(NotificationActionOutcome::InvalidMetadata(
            "invalid_delivery_token".to_owned(),
        )));
    };

    let select_sql = format!("SELECT {PROMISE_COLUMNS} FROM promises WHERE id = ?1");
    let Some(promise) = tx
        .query_row(&select_sql, params![&canonical_id], map_promise_row)
        .optional()?
    else {
        return Ok(Err(NotificationActionOutcome::NotFound(canonical_id)));
    };

    match promise.status {
        PromiseStatus::Done => return Ok(Err(NotificationActionOutcome::AlreadyDone(promise))),
        PromiseStatus::Cancelled => {
            return Ok(Err(NotificationActionOutcome::NotOpen {
                id: promise.id,
                status: promise.status,
            }));
        }
        PromiseStatus::Open => {}
    }

    let reminder = load_reminder_in_conn(tx, &canonical_id)?;
    let token_matches = reminder
        .as_ref()
        .and_then(|r| r.active_delivery_token.as_deref())
        == Some(token.as_str());
    if !token_matches {
        return Ok(Err(NotificationActionOutcome::DuplicateActionIgnored));
    }

    Ok(Ok(promise))
}

/// Applies the `Done` notification action idempotently inside an immediate transaction.
pub fn apply_notification_done(
    conn: &mut Connection,
    promise_id: &str,
    delivery_token: &str,
    now_ms: i64,
) -> Result<NotificationActionOutcome, StorageError> {
    apply_notification_done_sync(conn, promise_id, delivery_token, now_ms, None)
}

pub fn apply_notification_done_sync(
    conn: &mut Connection,
    promise_id: &str,
    delivery_token: &str,
    now_ms: i64,
    sync_actor: Option<&LocalSyncIdentity>,
) -> Result<NotificationActionOutcome, StorageError> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let mut promise = match prepare_open_notification_target(&tx, promise_id, delivery_token)? {
        Ok(p) => p,
        Err(early) => return Ok(early),
    };

    let updated_at = now_ms.max(promise.created_at_ms);
    promise.status = PromiseStatus::Done;
    promise.completed_at_ms = Some(updated_at);
    promise.snoozed_until_ms = None;
    promise.updated_at_ms = updated_at;

    let affected = tx.execute(
        "UPDATE promises
         SET status = 'done',
             completed_at_ms = ?2,
             snoozed_until_ms = NULL,
             updated_at_ms = ?2
         WHERE id = ?1 AND status = 'open'",
        params![&promise.id, updated_at],
    )?;
    if affected == 0 {
        return Ok(NotificationActionOutcome::DuplicateActionIgnored);
    }

    tx.execute(
        "DELETE FROM promise_reminders WHERE promise_id = ?1",
        params![&promise.id],
    )?;
    sync_repository::record_local_promise_change_in_tx(&tx, &promise, sync_actor)?;
    tx.commit()?;

    Ok(NotificationActionOutcome::Completed(promise))
}

/// Applies the `Snooze 1 hour` notification action idempotently for a valid open promise, preserving
/// original `due_at_ms`/`due_has_time` while advancing `snoozed_until_ms` once per delivery token.
pub fn apply_notification_snooze(
    conn: &mut Connection,
    promise_id: &str,
    delivery_token: &str,
    action_time_ms: i64,
    snooze_duration_ms: i64,
) -> Result<NotificationActionOutcome, StorageError> {
    if snooze_duration_ms <= 0 || action_time_ms < 0 {
        return Err(StorageError::InvalidInput(
            "snooze timestamps must be positive".to_owned(),
        ));
    }

    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let mut promise = match prepare_open_notification_target(&tx, promise_id, delivery_token)? {
        Ok(p) => p,
        Err(early) => return Ok(early),
    };

    let snoozed_until = action_time_ms.saturating_add(snooze_duration_ms);
    let updated_at = action_time_ms.max(promise.created_at_ms);
    promise.snoozed_until_ms = Some(snoozed_until);
    promise.updated_at_ms = updated_at;

    let affected = tx.execute(
        "UPDATE promises
         SET snoozed_until_ms = ?2,
             updated_at_ms = ?3
         WHERE id = ?1 AND status = 'open'",
        params![&promise.id, snoozed_until, updated_at],
    )?;
    if affected == 0 {
        return Ok(NotificationActionOutcome::DuplicateActionIgnored);
    }

    tx.execute(
        "UPDATE promise_reminders
         SET reminder_presented = 0,
             presented_due_ms = NULL,
             next_retry_at_ms = NULL,
             last_delivery_error = NULL,
             active_delivery_token = NULL,
             updated_at_ms = ?2
         WHERE promise_id = ?1",
        params![&promise.id, updated_at],
    )?;

    tx.commit()?;
    Ok(NotificationActionOutcome::Snoozed(promise))
}
