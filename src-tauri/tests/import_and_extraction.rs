use std::collections::HashSet;
use std::fs;
use std::path::PathBuf;
use std::sync::Arc;

use tempfile::TempDir;

use ora_tray_lib::domain::import::{
    CommitImportRequest, ConfidenceLevel, ExtractionCandidate, ExtractionContext,
    NormalizedMessage, PreviousDecision, PromiseExtractor, ReviewedCandidateDecision,
    UnresolvedFields,
};
use ora_tray_lib::domain::{DueConfidence, ListPromisesQuery, PromiseOwner, SourceType};
use ora_tray_lib::extraction::{
    extract_eml_folder_preview, extract_eml_folder_preview_with_extractor,
    extract_whatsapp_preview, extract_whatsapp_preview_with_extractor,
};
use ora_tray_lib::services::PromiseService;
use ora_tray_lib::storage::connection::DB_FILENAME;
use ora_tray_lib::storage::{MemoryKeyProvider, StorageService, repository};

fn fixtures_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
}

#[test]
fn synthetic_corpus_precision_and_recall_metrics() {
    let wa_path = fixtures_dir().join("whatsapp_corpus.txt");
    let eml_dir = fixtures_dir().join("eml_corpus");

    let wa_preview =
        extract_whatsapp_preview(&wa_path, &[], Some("Asia/Kolkata")).expect("parse wa corpus");
    let eml_preview =
        extract_eml_folder_preview(&eml_dir, &[], Some("Asia/Kolkata")).expect("parse eml corpus");

    assert_eq!(wa_preview.total_messages, 36);
    assert_eq!(eml_preview.total_files, 20);
    // File 17 is an exact duplicate Message-ID copy of File 01 and non-.eml file is skipped.
    assert_eq!(eml_preview.messages_count_or_check(), 19);

    // Gold positive source labels (`source_ref` prefixes / markers for true commitment messages).
    // WhatsApp corpus: 17 true commitments, 19 negative traps/system/chatter.
    let wa_expected_msgs: HashSet<usize> = [
        4, 7, 8, 11, 13, 16, 17, 19, 22, 24, 25, 26, 27, 29, 30, 33, 34, 35,
    ]
    .into_iter()
    .collect();
    // 18 gold WhatsApp commitments (4..35 listed above) and 18 gold negatives.

    // EML corpus (19 unique messages after intra-folder dedup of #17): 10 positives, 9 negatives.
    let eml_expected_files: HashSet<&str> = [
        "01_multipart_english.eml",
        "02_rfc2047_hinglish.eml",
        "03_html_only_commitment.eml",
        "05_reply_with_new_promise_and_quote.eml",
        "07_missing_date_header_commitment.eml",
        "13_hinglish_deadline_baje.eml",
        "14_english_will_provide.eml",
        "15_invalid_date_ambiguous.eml",
        "16_no_due_date_english.eml",
        "19_outlook_orig_msg_strip.eml",
        "20_latin1_charset_email.eml",
    ]
    .into_iter()
    .collect();

    let mut wa_pred_msgs: HashSet<usize> = HashSet::new();
    for cand in &wa_preview.candidates {
        if let Some(idx_str) = cand.source_ref.rsplit("#msg-").next()
            && let Ok(idx) = idx_str.parse::<usize>()
        {
            wa_pred_msgs.insert(idx);
        }
    }

    let mut eml_pred_files: HashSet<String> = HashSet::new();
    for cand in &eml_preview.candidates {
        let label = cand
            .source_ref
            .strip_prefix("email:")
            .unwrap_or(&cand.source_ref)
            .split(" (")
            .next()
            .unwrap_or("")
            .trim()
            .to_owned();
        eml_pred_files.insert(label);
    }

    let wa_tp = wa_pred_msgs.intersection(&wa_expected_msgs).count();
    let wa_fp = wa_pred_msgs.difference(&wa_expected_msgs).count();
    let wa_fn = wa_expected_msgs.difference(&wa_pred_msgs).count();

    let eml_tp = eml_expected_files
        .iter()
        .filter(|f| eml_pred_files.contains(**f))
        .count();
    let eml_fp = eml_pred_files
        .iter()
        .filter(|f| !eml_expected_files.contains(f.as_str()))
        .count();
    let eml_fn = eml_expected_files
        .iter()
        .filter(|f| !eml_pred_files.contains(**f))
        .count();

    let total_tp = wa_tp + eml_tp;
    let total_fp = wa_fp + eml_fp;
    let total_fn = wa_fn + eml_fn;

    let precision = total_tp as f64 / (total_tp + total_fp) as f64;
    let recall = total_tp as f64 / (total_tp + total_fn) as f64;

    println!(
        "CORPUS_METRICS total_msgs={} (wa={}, eml_files={}, eml_unique={}) TP={} FP={} FN={} precision={:.4} recall={:.4}",
        wa_preview.total_messages + eml_preview.total_files,
        wa_preview.total_messages,
        eml_preview.total_files,
        eml_preview.total_messages,
        total_tp,
        total_fp,
        total_fn,
        precision,
        recall
    );
    if !wa_pred_msgs
        .difference(&wa_expected_msgs)
        .collect::<Vec<_>>()
        .is_empty()
        || !wa_expected_msgs
            .difference(&wa_pred_msgs)
            .collect::<Vec<_>>()
            .is_empty()
    {
        println!(
            "WA diffs fp={:?} fn={:?}",
            wa_pred_msgs
                .difference(&wa_expected_msgs)
                .collect::<Vec<_>>(),
            wa_expected_msgs
                .difference(&wa_pred_msgs)
                .collect::<Vec<_>>()
        );
    }

    assert_eq!(
        total_fp, 0,
        "expected 0 false positives on conservative rules"
    );
    assert_eq!(total_fn, 0, "expected all gold corpus items extracted");
    assert!(precision >= 0.95);
    assert!(recall >= 0.95);

    // Spot-check edge-case semantics directly on extracted candidates.
    let msg4 = wa_preview
        .candidates
        .iter()
        .find(|c| c.source_ref.ends_with("#msg-4"))
        .expect("msg 4 candidate");
    assert_eq!(msg4.counterparty.as_deref(), Some("Yash"));
    assert_eq!(msg4.due_date.as_deref(), Some("2026-12-11"));
    assert_eq!(msg4.due_time, None);
    assert!(!msg4.due_has_time);

    let msg13 = wa_preview
        .candidates
        .iter()
        .find(|c| c.source_ref.ends_with("#msg-13"))
        .expect("msg 13 candidate");
    assert_eq!(
        msg13.counterparty, None,
        "Friday must never become counterparty"
    );
    assert_eq!(msg13.due_date.as_deref(), Some("2026-12-11"));
    assert_eq!(msg13.due_time.as_deref(), Some("17:00"));
    assert!(msg13.due_has_time);

    let msg27 = wa_preview
        .candidates
        .iter()
        .find(|c| c.source_ref.ends_with("#msg-27"))
        .expect("msg 27 candidate");
    assert_eq!(
        msg27.due_at_ms, None,
        "29 Feb 2025 invalid date must not wrap"
    );
    assert!(msg27.unresolved.due_unresolved);

    let msg35 = wa_preview
        .candidates
        .iter()
        .find(|c| c.source_ref.ends_with("#msg-35"))
        .expect("msg 35 malformed ts candidate");
    assert_eq!(msg35.source_message_timestamp_ms, None);
    assert_eq!(
        msg35.due_at_ms, None,
        "relative date with bad timestamp must stay unresolved"
    );

    // Email edge-cases: quoted reply #04/#06 ignored; #20 ISO-8859-1 decoded; #15 invalid date unresolved.
    assert!(!eml_pred_files.contains("04_quoted_reply_only.eml"));
    assert!(!eml_pred_files.contains("06_forwarded_history_only.eml"));
    assert!(eml_pred_files.contains("20_latin1_charset_email.eml"));
    let eml15 = eml_preview
        .candidates
        .iter()
        .find(|c| c.source_ref.contains("15_invalid_date_ambiguous.eml"))
        .expect("eml 15");
    assert_eq!(eml15.due_at_ms, None);
}

trait PreviewCountHelper {
    fn messages_count_or_check(&self) -> usize;
}
impl PreviewCountHelper for ora_tray_lib::domain::ImportPreviewResult {
    fn messages_count_or_check(&self) -> usize {
        self.total_messages
    }
}

#[test]
fn locked_vault_blocks_import_preview_commit_and_quick_capture() {
    let dir = TempDir::new().unwrap();
    let db = dir.path().join(DB_FILENAME);
    let provider = Arc::new(MemoryKeyProvider::empty());
    provider.set_locked(true);

    let service = PromiseService::with_provider(db.clone(), provider.clone());
    let init = service.initialize_blocking();
    assert!(!init.ready);

    let wa_path = fixtures_dir().join("whatsapp_corpus.txt");
    let eml_dir = fixtures_dir().join("eml_corpus");

    let wa_err = tauri::async_runtime::block_on(
        service.preview_whatsapp_import(wa_path.to_string_lossy().into_owned(), vec![]),
    )
    .unwrap_err();
    assert!(wa_err.to_ascii_lowercase().contains("locked"));

    let eml_err = tauri::async_runtime::block_on(
        service.preview_eml_folder_import(eml_dir.to_string_lossy().into_owned(), vec![]),
    )
    .unwrap_err();
    assert!(eml_err.to_ascii_lowercase().contains("locked"));

    let qc_err = tauri::async_runtime::block_on(
        service.capture_quick_promise("Send deck tomorrow 5pm".to_owned(), Some("UTC".to_owned())),
    )
    .unwrap_err();
    assert!(qc_err.to_ascii_lowercase().contains("locked"));

    let commit_err =
        tauri::async_runtime::block_on(service.commit_import_review(CommitImportRequest {
            source_type: SourceType::Whatsapp,
            source_name: "chat.txt".to_owned(),
            source_hash: "abc".to_owned(),
            total_messages: 1,
            candidate_count: 1,
            decisions: vec![],
        }))
        .unwrap_err();
    assert!(commit_err.to_ascii_lowercase().contains("locked"));
    assert!(
        !db.exists(),
        "locked vault must never create database files"
    );

    // Recover unlock and confirm import succeeds cleanly afterwards.
    provider.set_locked(false);
    let unlocked = tauri::async_runtime::block_on(service.retry_storage_unlock()).unwrap();
    assert!(unlocked.ready);

    let ok_preview = tauri::async_runtime::block_on(service.preview_whatsapp_import(
        wa_path.to_string_lossy().into_owned(),
        vec!["Aarav".to_owned()],
    ))
    .unwrap();
    assert!(!ok_preview.candidates.is_empty());
}

#[test]
fn review_commit_reject_dedup_persistence_across_restart_and_atomic_rollback() {
    let dir = TempDir::new().unwrap();
    let db = dir.path().join(DB_FILENAME);
    let provider = Arc::new(MemoryKeyProvider::empty());

    let wa_path = fixtures_dir().join("whatsapp_corpus.txt");
    let eml_dir = fixtures_dir().join("eml_corpus");

    // 1. First session: preview WhatsApp + accept first 2 candidates, reject 3rd candidate.
    let (accepted_fps, rejected_fp) = {
        let service = PromiseService::with_provider(db.clone(), provider.clone());
        assert!(service.initialize_blocking().ready);

        let preview = tauri::async_runtime::block_on(service.preview_whatsapp_import(
            wa_path.to_string_lossy().into_owned(),
            vec!["Aarav".to_owned()],
        ))
        .unwrap();
        assert!(preview.candidates.len() >= 3);

        let c0 = &preview.candidates[0];
        let c1 = &preview.candidates[1];
        let c2 = &preview.candidates[2];

        let req = CommitImportRequest {
            source_type: preview.source_type,
            source_name: preview.source_name,
            source_hash: preview.source_hash,
            total_messages: preview.total_messages,
            candidate_count: 3,
            decisions: vec![
                ReviewedCandidateDecision {
                    fingerprint: c0.fingerprint.clone(),
                    accept: true,
                    action_text: format!("{} (edited)", c0.action_text),
                    counterparty: Some("Yash Verma".to_owned()),
                    owner: Some(c0.owner),
                    raw_input: Some(c0.source_excerpt.clone()),
                    source_ref: Some(c0.source_ref.clone()),
                    due_at_ms: c0.due_at_ms,
                    due_has_time: Some(c0.due_has_time),
                    due_timezone: Some(c0.due_timezone.clone()),
                    due_confidence: Some(c0.due_confidence),
                },
                ReviewedCandidateDecision {
                    fingerprint: c1.fingerprint.clone(),
                    accept: true,
                    action_text: c1.action_text.clone(),
                    counterparty: c1.counterparty.clone(),
                    owner: Some(c1.owner),
                    raw_input: Some(c1.source_excerpt.clone()),
                    source_ref: Some(c1.source_ref.clone()),
                    due_at_ms: c1.due_at_ms,
                    due_has_time: Some(c1.due_has_time),
                    due_timezone: Some(c1.due_timezone.clone()),
                    due_confidence: Some(c1.due_confidence),
                },
                ReviewedCandidateDecision {
                    fingerprint: c2.fingerprint.clone(),
                    accept: false,
                    action_text: c2.action_text.clone(),
                    counterparty: c2.counterparty.clone(),
                    owner: Some(c2.owner),
                    raw_input: Some(c2.source_excerpt.clone()),
                    source_ref: Some(c2.source_ref.clone()),
                    due_at_ms: c2.due_at_ms,
                    due_has_time: Some(c2.due_has_time),
                    due_timezone: Some(c2.due_timezone.clone()),
                    due_confidence: Some(c2.due_confidence),
                },
            ],
        };

        let committed = tauri::async_runtime::block_on(service.commit_import_review(req)).unwrap();
        assert_eq!(committed.accepted_count, 2);
        assert_eq!(committed.rejected_count, 1);
        assert_eq!(committed.created_promises.len(), 2);
        assert_eq!(
            committed.created_promises[0].counterparty.as_deref(),
            Some("Yash Verma")
        );

        service.shutdown();
        (
            [c0.fingerprint.clone(), c1.fingerprint.clone()],
            c2.fingerprint.clone(),
        )
    };

    // 2. Restart session cleanly with same encrypted DB & key: verify persistence + dedup + rejected non-persistence!
    {
        let restarted = PromiseService::with_provider(db.clone(), provider.clone());
        assert!(restarted.initialize_blocking().ready);

        let all_promises = tauri::async_runtime::block_on(
            restarted.list_promises(ListPromisesQuery { status: None }),
        )
        .unwrap();
        assert_eq!(
            all_promises.len(),
            2,
            "rejected candidate must NEVER exist in promises"
        );

        let re_preview = tauri::async_runtime::block_on(restarted.preview_whatsapp_import(
            wa_path.to_string_lossy().into_owned(),
            vec!["Aarav".to_owned()],
        ))
        .unwrap();
        for fp in &accepted_fps {
            let found = re_preview
                .candidates
                .iter()
                .find(|c| &c.fingerprint == fp)
                .unwrap();
            assert!(found.already_imported);
            assert_eq!(found.previously_decided, Some(PreviousDecision::Accepted));
        }
        let rej_found = re_preview
            .candidates
            .iter()
            .find(|c| c.fingerprint == rejected_fp)
            .unwrap();
        assert!(!rej_found.already_imported);
        assert_eq!(
            rej_found.previously_decided,
            Some(PreviousDecision::Rejected)
        );

        // Attempt re-committing already accepted item -> skippedDuplicates prevents duplicates!
        let re_commit =
            tauri::async_runtime::block_on(restarted.commit_import_review(CommitImportRequest {
                source_type: re_preview.source_type,
                source_name: re_preview.source_name.clone(),
                source_hash: re_preview.source_hash.clone(),
                total_messages: re_preview.total_messages,
                candidate_count: 1,
                decisions: vec![ReviewedCandidateDecision {
                    fingerprint: accepted_fps[0].clone(),
                    accept: true,
                    action_text: "Duplicate retry".to_owned(),
                    counterparty: None,
                    owner: Some(PromiseOwner::Me),
                    raw_input: Some("Duplicate retry".to_owned()),
                    source_ref: Some("whatsapp:chat.txt#msg-4".to_owned()),
                    due_at_ms: None,
                    due_has_time: Some(false),
                    due_timezone: Some("UTC".to_owned()),
                    due_confidence: Some(DueConfidence::None),
                }],
            }))
            .unwrap();
        assert_eq!(re_commit.accepted_count, 0);
        assert_eq!(re_commit.skipped_duplicates, 1);

        // 3. Failed second decision in batch MUST rollback first accepted decision atomically!
        let eml_preview = tauri::async_runtime::block_on(
            restarted.preview_eml_folder_import(eml_dir.to_string_lossy().into_owned(), vec![]),
        )
        .unwrap();
        assert!(eml_preview.candidates.len() >= 2);
        let e0 = &eml_preview.candidates[0];
        let e1 = &eml_preview.candidates[1];

        let bad_batch =
            tauri::async_runtime::block_on(restarted.commit_import_review(CommitImportRequest {
                source_type: SourceType::Email,
                source_name: eml_preview.source_name,
                source_hash: eml_preview.source_hash,
                total_messages: eml_preview.total_messages,
                candidate_count: 2,
                decisions: vec![
                    ReviewedCandidateDecision {
                        fingerprint: e0.fingerprint.clone(),
                        accept: true,
                        action_text: e0.action_text.clone(),
                        counterparty: e0.counterparty.clone(),
                        owner: Some(e0.owner),
                        raw_input: Some(e0.source_excerpt.clone()),
                        source_ref: Some(e0.source_ref.clone()),
                        due_at_ms: e0.due_at_ms,
                        due_has_time: Some(e0.due_has_time),
                        due_timezone: Some(e0.due_timezone.clone()),
                        due_confidence: Some(e0.due_confidence),
                    },
                    ReviewedCandidateDecision {
                        fingerprint: e1.fingerprint.clone(),
                        accept: true,
                        action_text: "   ".to_owned(), // Invalid empty description!
                        counterparty: None,
                        owner: Some(PromiseOwner::Me),
                        raw_input: None,
                        source_ref: None,
                        due_at_ms: None,
                        due_has_time: Some(false),
                        due_timezone: Some("UTC".to_owned()),
                        due_confidence: Some(DueConfidence::None),
                    },
                ],
            }));
        assert!(bad_batch.is_err());

        let after_rollback = tauri::async_runtime::block_on(
            restarted.list_promises(ListPromisesQuery { status: None }),
        )
        .unwrap();
        assert_eq!(
            after_rollback.len(),
            2,
            "failed batch must leave 0 partial commits"
        );
    }

    // Also inspect encrypted DB bytes directly to verify no plaintext imported bodies leaked to disk.
    let raw_db_bytes = fs::read(&db).unwrap();
    let forbidden = b"onboarding PDF";
    assert!(
        !raw_db_bytes
            .windows(forbidden.len())
            .any(|w| w == forbidden),
        "imported promise text must remain encrypted in SQLCipher"
    );
}

#[test]
fn quick_capture_extracts_dates_and_counterparty_into_encrypted_storage() {
    let dir = TempDir::new().unwrap();
    let db = dir.path().join(DB_FILENAME);
    let provider = Arc::new(MemoryKeyProvider::empty());
    let service = PromiseService::with_provider(db.clone(), provider.clone());
    assert!(service.initialize_blocking().ready);

    let saved = tauri::async_runtime::block_on(service.capture_quick_promise(
        "I'll send the design notes to Yash tomorrow at 17:00".to_owned(),
        Some("Asia/Kolkata".to_owned()),
    ))
    .unwrap();

    assert_eq!(saved.source_type, SourceType::QuickCapture);
    assert_eq!(saved.counterparty.as_deref(), Some("Yash"));
    assert!(saved.due_at_ms.is_some());
    assert!(saved.due_has_time);
    assert_eq!(saved.due_timezone, "Asia/Kolkata");
    assert_eq!(saved.due_confidence, DueConfidence::Exact);

    // Date-only Quick Capture must keep due_has_time = false!
    let saved_date_only = tauri::async_runtime::block_on(service.capture_quick_promise(
        "Kal tak invoice Priya ko bhej dunga".to_owned(),
        Some("Asia/Kolkata".to_owned()),
    ))
    .unwrap();
    assert_eq!(saved_date_only.counterparty.as_deref(), Some("Priya"));
    assert!(saved_date_only.due_at_ms.is_some());
    assert!(!saved_date_only.due_has_time);
}

struct StubFutureAiExtractor;

impl PromiseExtractor for StubFutureAiExtractor {
    fn name(&self) -> &'static str {
        "StubAiExtractor"
    }

    fn extract_from_message(
        &self,
        message: &NormalizedMessage,
        context: &ExtractionContext,
    ) -> Vec<ExtractionCandidate> {
        if message.source_metadata.is_system {
            return Vec::new();
        }
        if message.body.contains("deck") {
            return vec![ExtractionCandidate {
                candidate_id: format!("ai-{}", message.message_id),
                fingerprint: format!("imp_ai_{}", message.source_metadata.message_fingerprint),
                action_text: "Send deck (AI extracted)".to_owned(),
                counterparty: Some("Yash".to_owned()),
                owner: PromiseOwner::Me,
                due_at_ms: None,
                due_date: None,
                due_time: None,
                due_has_time: false,
                due_timezone: context.timezone.clone(),
                due_confidence: DueConfidence::None,
                due_expression: None,
                confidence: ConfidenceLevel::High,
                explanation: "Extracted by StubAiExtractor".to_owned(),
                unresolved: UnresolvedFields::default(),
                sender: message.sender.clone(),
                source_type: message.source_type.as_source_type(),
                source_ref: format!("ai:{}", message.source_metadata.source_label),
                source_message_timestamp_ms: message.timestamp_ms,
                source_excerpt: "Send deck".to_owned(),
                previously_decided: None,
                already_imported: false,
            }];
        }
        Vec::new()
    }
}

#[test]
fn trait_abstraction_and_malformed_file_guards_work_cleanly() {
    let wa_path = fixtures_dir().join("whatsapp_corpus.txt");
    let eml_dir = fixtures_dir().join("eml_corpus");
    let ai = StubFutureAiExtractor;

    let wa_ai = extract_whatsapp_preview_with_extractor(&wa_path, &[], Some("UTC"), &ai).unwrap();
    assert!(!wa_ai.candidates.is_empty());
    assert!(
        wa_ai
            .candidates
            .iter()
            .all(|c| c.explanation.contains("StubAiExtractor"))
    );

    let eml_ai =
        extract_eml_folder_preview_with_extractor(&eml_dir, &[], Some("UTC"), &ai).unwrap();
    assert!(!eml_ai.candidates.is_empty());

    // Malformed / invalid file type / empty folder guards
    let bad_dir = TempDir::new().unwrap();
    assert!(extract_eml_folder_preview(bad_dir.path(), &[], Some("UTC")).is_err());

    let bad_ext = bad_dir.path().join("archive.zip");
    fs::write(&bad_ext, b"PK\x03\x04").unwrap();
    assert!(extract_whatsapp_preview(&bad_ext, &[], Some("UTC")).is_err());

    // Ensure repository::lookup_import_decisions works directly with SQLCipher storage too.
    let storage = StorageService::open_strict(
        bad_dir.path().join(DB_FILENAME),
        Arc::new(MemoryKeyProvider::empty()),
    )
    .unwrap();
    storage
        .with_connection(|conn| {
            let map = repository::lookup_import_decisions(conn, &["missing-fp".to_owned()])?;
            assert!(map.is_empty());
            Ok(())
        })
        .unwrap();
}
