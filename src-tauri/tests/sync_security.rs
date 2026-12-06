use std::collections::BTreeMap;
use std::io::Write;
use std::net::{IpAddr, Ipv4Addr, TcpListener, TcpStream};
use std::sync::Arc;
use std::time::{Duration, Instant};

use rusqlite::Connection;
use tempfile::TempDir;
use uuid::Uuid;

use ora_tray_lib::domain::import::CommitImportRequest;
use ora_tray_lib::domain::{
    ConflictResolutionChoice, CreatePromiseInput, DueConfidence, PairingSessionPhase, PromiseOwner,
    PromiseStatus, PromiseSyncPayload, ResolveConflictRequest, SignedSyncChange, SourceType,
    SyncOpType, VersionVector, now_unix_ms,
};
use ora_tray_lib::services::PromiseService;
use ora_tray_lib::storage::connection::DB_FILENAME;
use ora_tray_lib::storage::migrations::apply_migrations;
use ora_tray_lib::storage::sync_repository::{
    MAX_SYNC_BATCH_CHANGES, apply_incoming_sync_batch, consume_pairing_nonce,
    list_unsynced_changes_for_peer, save_paired_device,
};
use ora_tray_lib::storage::{
    DeviceIdentitySecret, MasterKey, MemoryIdentityKeyProvider, MemoryKeyProvider, StorageError,
};
use ora_tray_lib::sync::crypto::{
    LocalSyncIdentity, b64url_encode, build_pairing_initiator, build_sync_initiator,
    build_sync_responder, read_framed_bytes, try_read_framed_bytes, write_framed_bytes,
};
use ora_tray_lib::sync::pairing::{encode_pairing_invitation, parse_pairing_invitation};
use ora_tray_lib::sync::protocol::{
    SYNC_WIRE_PROTOCOL_VERSION, SyncMessage, decode_wire_json, encode_wire_json,
    validate_sync_message,
};
use ora_tray_lib::sync::{SyncEngine, SyncEngineConfig};

struct IsolatedNode {
    _dir: TempDir,
    _db_path: std::path::PathBuf,
    _key_provider: Arc<MemoryKeyProvider>,
    _id_provider: Arc<MemoryIdentityKeyProvider>,
    promises: PromiseService,
    engine: SyncEngine,
}

impl IsolatedNode {
    fn new(name: &str) -> Self {
        let dir = TempDir::new().unwrap();
        let db_path = dir.path().join(DB_FILENAME);
        let key_provider = Arc::new(MemoryKeyProvider::empty());
        let id_provider = Arc::new(MemoryIdentityKeyProvider::empty());
        let promises = PromiseService::with_providers(
            db_path.clone(),
            key_provider.clone(),
            id_provider.clone(),
            Some(name.to_owned()),
        );
        assert!(promises.initialize_blocking().ready);
        let engine = SyncEngine::start(promises.clone(), SyncEngineConfig::loopback_test());
        Self {
            _dir: dir,
            _db_path: db_path,
            _key_provider: key_provider,
            _id_provider: id_provider,
            promises,
            engine,
        }
    }

    fn identity(&self) -> LocalSyncIdentity {
        self.promises.local_identity_cached().unwrap()
    }
}

impl Drop for IsolatedNode {
    fn drop(&mut self) {
        self.engine.shutdown();
        self.promises.shutdown();
    }
}

fn make_signed_dummy_op(
    actor: &LocalSyncIdentity,
    seq: u64,
    entity_id: &str,
    action_text: &str,
) -> SignedSyncChange {
    let now = now_unix_ms();
    let mut vv = VersionVector::new();
    vv.advance_to(&actor.device_id, seq).unwrap();
    let payload = PromiseSyncPayload {
        id: entity_id.to_owned(),
        action_text: action_text.to_owned(),
        counterparty: Some("Priya".to_owned()),
        owner: PromiseOwner::Me,
        raw_input: action_text.to_owned(),
        source_type: SourceType::Manual,
        source_ref: None,
        due_at_ms: Some(now + 3_600_000),
        due_has_time: true,
        due_timezone: "UTC".to_owned(),
        due_confidence: DueConfidence::Exact,
        status: PromiseStatus::Open,
        created_at_ms: now,
        updated_at_ms: now,
        completed_at_ms: None,
        import_fingerprint: None,
    };
    actor
        .sign_sync_change(
            &Uuid::now_v7().hyphenated().to_string(),
            entity_id,
            seq,
            SyncOpType::Upsert,
            &vv,
            Some(&payload),
            now,
        )
        .unwrap()
}

fn wait_until<F: Fn() -> bool>(timeout: Duration, pred: F) -> bool {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if pred() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    pred()
}

fn trust_both(a: &IsolatedNode, b: &IsolatedNode) {
    let ia = a.identity();
    let ib = b.identity();
    let port_a = a.engine.listen_port().unwrap();
    let port_b = b.engine.listen_port().unwrap();
    a.promises
        .save_paired_device_blocking(
            &ib.device_id,
            &ib.device_name,
            &ib.noise_public_key,
            &ib.signing_public_key,
            &ib.fingerprint,
            &[format!("127.0.0.1:{port_b}")],
        )
        .unwrap();
    b.promises
        .save_paired_device_blocking(
            &ia.device_id,
            &ia.device_name,
            &ia.noise_public_key,
            &ia.signing_public_key,
            &ia.fingerprint,
            &[format!("127.0.0.1:{port_a}")],
        )
        .unwrap();
}

#[test]
fn pairing_rejects_wrong_psk_expired_invite_replayed_nonce_and_second_use() {
    let alice = IsolatedNode::new("AliceLaptop");
    let bob = IsolatedNode::new("BobDesktop");
    let charlie = IsolatedNode::new("CharliePhone");

    // 1. Expired invitation rejected cleanly.
    let expired_secret = DeviceIdentitySecret::generate().unwrap();
    let expired_id = LocalSyncIdentity::from_secret(&expired_secret, "ExpiredPeer").unwrap();
    let expired_tok = encode_pairing_invitation(
        &expired_id,
        40123,
        40124,
        &[IpAddr::V4(Ipv4Addr::LOCALHOST)],
        &[1u8; 16],
        &[2u8; 32],
        now_unix_ms() - 1_000,
    )
    .unwrap();
    let err = bob.engine.join_pairing(expired_tok).unwrap_err();
    assert!(err.to_lowercase().contains("expired"));

    // 2. Wrong PSK fails Noise_XXpsk3 handshake cleanly & saves zero devices.
    let session = alice.engine.start_pairing(None).unwrap();
    let real_tok = session.invitation_text.clone().unwrap();
    let parsed = parse_pairing_invitation(
        &real_tok,
        now_unix_ms(),
        true,
        Some(&bob.identity().device_id),
    )
    .unwrap();
    let mut wrong_psk = [0u8; 32];
    wrong_psk.copy_from_slice(parsed.psk.as_ref());
    wrong_psk[0] ^= 0xff;
    let tampered_psk_tok = encode_pairing_invitation(
        &alice.identity(),
        parsed.pair_port,
        parsed.sync_port,
        &[IpAddr::V4(Ipv4Addr::LOCALHOST)],
        &parsed.nonce,
        &wrong_psk,
        parsed.exp_ms,
    )
    .unwrap();
    let _ = bob.engine.join_pairing(tampered_psk_tok).unwrap();
    assert!(wait_until(Duration::from_secs(3), || {
        bob.engine
            .get_status_snapshot()
            .active_pairing
            .is_some_and(|p| p.phase == PairingSessionPhase::Failed)
    }));
    assert!(
        alice
            .promises
            .list_sync_devices_blocking()
            .unwrap()
            .is_empty()
    );
    assert!(
        bob.promises
            .list_sync_devices_blocking()
            .unwrap()
            .is_empty()
    );

    // 3. Reusing the exact consumed invitation nonce is rejected on local DB & join_pairing.
    alice
        .promises
        .consume_pairing_nonce_blocking(&parsed.nonce_b64, parsed.exp_ms, now_unix_ms())
        .unwrap();
    assert!(
        alice
            .promises
            .consume_pairing_nonce_blocking(&parsed.nonce_b64, parsed.exp_ms, now_unix_ms())
            .is_err()
    );

    bob.promises
        .consume_pairing_nonce_blocking(&parsed.nonce_b64, parsed.exp_ms, now_unix_ms())
        .unwrap();
    let replay_err = bob.engine.join_pairing(real_tok.clone()).unwrap_err();
    assert!(replay_err.to_lowercase().contains("already been used"));

    // 4. Legitimate single-use completion locks out any third-party replay on that session.
    alice.engine.cancel_pairing().unwrap();
    bob.engine.cancel_pairing().unwrap();

    let s2 = alice.engine.start_pairing(None).unwrap();
    let tok2 = s2.invitation_text.clone().unwrap();
    let j2 = bob.engine.join_pairing(tok2.clone()).unwrap();
    assert!(wait_until(Duration::from_secs(4), || {
        let a_wait = alice
            .engine
            .get_status_snapshot()
            .active_pairing
            .is_some_and(|p| p.phase == PairingSessionPhase::AwaitingApproval);
        let b_wait = bob
            .engine
            .get_status_snapshot()
            .active_pairing
            .is_some_and(|p| p.phase == PairingSessionPhase::AwaitingApproval);
        a_wait && b_wait
    }));
    alice.engine.approve_pairing(&s2.session_id).unwrap();
    bob.engine.approve_pairing(&j2.session_id).unwrap();
    assert!(wait_until(Duration::from_secs(4), || {
        alice.promises.list_sync_devices_blocking().unwrap().len() == 1
            && bob.promises.list_sync_devices_blocking().unwrap().len() == 1
    }));

    // Third peer Charlie tries to reuse tok2 against Alice: refused cleanly (port closed & session consumed).
    let _ = charlie.engine.join_pairing(tok2);
    assert!(wait_until(Duration::from_secs(6), || {
        charlie
            .engine
            .get_status_snapshot()
            .active_pairing
            .is_some_and(|p| p.phase == PairingSessionPhase::Failed)
    }));
    assert!(
        charlie
            .promises
            .list_sync_devices_blocking()
            .unwrap()
            .is_empty()
    );

    // Zeroize parsed test helper explicitly
    drop(parsed.psk);
}

#[test]
fn pairing_mitm_aborts_before_msg3_on_static_pubkey_mismatch() {
    let bob = IsolatedNode::new("Bob");
    let impostor_secret = DeviceIdentitySecret::generate().unwrap();
    let impostor = LocalSyncIdentity::from_secret(&impostor_secret, "Impostor").unwrap();
    let expected_secret = DeviceIdentitySecret::generate().unwrap();
    let expected = LocalSyncIdentity::from_secret(&expected_secret, "RealAlice").unwrap();

    let mut nonce = [4u8; 16];
    nonce[0] = 9;
    let psk = [11u8; 32];
    let exp = now_unix_ms() + 60_000;

    // Spin up a rogue TCP responder pretending to have `expected.device_id` + `psk`
    // while using `impostor`'s different static X25519 key in Noise msg 2!
    let rogue_listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let rogue_port = rogue_listener.local_addr().unwrap().port();
    let impostor_clone = impostor.clone();
    let expected_id_str = expected.device_id.clone();

    let server_handle = std::thread::spawn(move || {
        let (mut stream, _) = rogue_listener.accept().unwrap();
        let _ = stream.set_read_timeout(Some(Duration::from_secs(3)));
        let _ = stream.set_write_timeout(Some(Duration::from_secs(3)));
        let mut hs = ora_tray_lib::sync::crypto::build_pairing_responder(
            &impostor_clone,
            &psk,
            &nonce,
            &expected_id_str,
        )
        .unwrap();
        let _msg1 = ora_tray_lib::sync::crypto::noise_handshake_read(&mut hs, &mut stream).unwrap();
        let proof = ora_tray_lib::sync::protocol::PairIdentityProofMsg {
            protocol_version: SYNC_WIRE_PROTOCOL_VERSION,
            device_id: expected_id_str,
            device_name: "FakeAlice".to_owned(),
            signing_pubkey: expected.signing_public_key.to_vec(),
            sync_port: 49999,
            proof_sig: vec![0u8; 64],
        };
        let bytes = encode_wire_json(&proof).unwrap();
        ora_tray_lib::sync::crypto::noise_handshake_write(&mut hs, &mut stream, &bytes).unwrap();
        // Assert initiator closes connection cleanly BEFORE ever transmitting msg 3 (Joiner's identity)!
        try_read_framed_bytes(&mut stream, Duration::from_secs(2), Duration::from_secs(2))
    });

    let crafted_inv = encode_pairing_invitation(
        &expected,
        rogue_port,
        49999,
        &[IpAddr::V4(Ipv4Addr::LOCALHOST)],
        &nonce,
        &psk,
        exp,
    )
    .unwrap();
    bob.engine.join_pairing(crafted_inv).unwrap();
    assert!(wait_until(Duration::from_secs(4), || {
        bob.engine
            .get_status_snapshot()
            .active_pairing
            .is_some_and(|p| p.phase == PairingSessionPhase::Failed)
    }));
    let server_read = server_handle.join().unwrap();
    assert!(
        server_read.is_err(),
        "Joiner MUST abort before msg 3 when responder Noise pubkey != invitation key"
    );
    assert!(
        bob.promises
            .list_sync_devices_blocking()
            .unwrap()
            .is_empty()
    );

    // Keep unused import check satisfied cleanly
    let _ = build_pairing_initiator(&bob.identity(), &psk, &nonce, &impostor.device_id);
}

#[test]
fn sync_rejects_unknown_device_revoked_peer_tampered_ops_and_bad_signatures() {
    let alice = IsolatedNode::new("Alice");
    let bob = IsolatedNode::new("Bob");
    let stranger = IsolatedNode::new("Stranger");

    // 1. Stranger tries connecting to Alice via Noise_IK WITHOUT pairing -> rejected immediately!
    let alice_port = alice.engine.listen_port().unwrap();
    let alice_id = alice.identity();
    {
        let mut s = TcpStream::connect(format!("127.0.0.1:{alice_port}")).unwrap();
        s.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        let mut hs =
            build_sync_initiator(&stranger.identity(), &alice_id.noise_public_key).unwrap();
        ora_tray_lib::sync::crypto::noise_handshake_write(&mut hs, &mut s, &[]).unwrap();
        assert!(
            ora_tray_lib::sync::crypto::noise_handshake_read(&mut hs, &mut s).is_err(),
            "Unknown Noise static key must be aborted cleanly before msg 2"
        );
    }

    // 2. Pair Alice <-> Bob directly in trust store, then tamper/signature failures on storage layer.
    trust_both(&alice, &bob);
    let alice_ent = Uuid::now_v7().hyphenated().to_string();
    let valid_op = make_signed_dummy_op(&alice_id, 1, &alice_ent, "Valid signed promise");

    // 2a. Tamper payload action_text
    let mut tampered = valid_op.clone();
    tampered.payload.as_mut().unwrap().action_text = "Tampered wire payload".to_owned();
    let err_tamper = bob
        .promises
        .apply_incoming_sync_batch_blocking(&alice_id.device_id, &[tampered])
        .unwrap_err();
    assert!(matches!(err_tamper, StorageError::InvalidInput(_)));

    // 2b. Invalid Ed25519 signature bytes
    let mut bad_sig = valid_op.clone();
    bad_sig.signature[0] ^= 0xaa;
    let err_sig = bob
        .promises
        .apply_incoming_sync_batch_blocking(&alice_id.device_id, &[bad_sig])
        .unwrap_err();
    assert!(matches!(err_sig, StorageError::InvalidInput(_)));

    // 2c. Invalid version vector (counter 0)
    let mut bad_vv = valid_op.clone();
    bad_vv.version_vector = VersionVector(BTreeMap::from([(alice_id.device_id.clone(), 0)]));
    assert!(
        bob.promises
            .apply_incoming_sync_batch_blocking(&alice_id.device_id, &[bad_vv])
            .is_err()
    );

    // 2d. Apply authentic op #1, then test equivocation on (origin_device_id, origin_seq=1) with different change_id
    let report = bob
        .promises
        .apply_incoming_sync_batch_blocking(&alice_id.device_id, std::slice::from_ref(&valid_op))
        .unwrap();
    assert_eq!(report.applied_count, 1);

    // Re-applying exact same change_id is duplicate/idempotent
    let dup_report = bob
        .promises
        .apply_incoming_sync_batch_blocking(&alice_id.device_id, std::slice::from_ref(&valid_op))
        .unwrap();
    assert_eq!(dup_report.duplicate_count, 1);
    assert_eq!(dup_report.applied_count, 0);

    // Equivocating different change_id reusing origin_seq=1 must be rejected cleanly!
    let equivocating = make_signed_dummy_op(&alice_id, 1, &alice_ent, "Equivocating op");
    assert_ne!(equivocating.change_id, valid_op.change_id);
    assert!(
        bob.promises
            .apply_incoming_sync_batch_blocking(&alice_id.device_id, &[equivocating])
            .is_err()
    );

    // 3. Malicious batch length > MAX_SYNC_BATCH_CHANGES rejected!
    let oversized_batch: Vec<SignedSyncChange> = (1..=(MAX_SYNC_BATCH_CHANGES as u64 + 1))
        .map(|s| make_signed_dummy_op(&alice_id, s + 10, &alice_ent, "Batch spam"))
        .collect();
    assert!(
        bob.promises
            .apply_incoming_sync_batch_blocking(&alice_id.device_id, &oversized_batch)
            .is_err()
    );

    // 4. Revoke Alice on Bob -> Bob refuses BOTH Noise_IK inbound connections AND batch apply from Alice!
    tauri::async_runtime::block_on(
        bob.promises
            .revoke_paired_device(alice_id.device_id.clone()),
    )
    .unwrap();
    let op_after_revoke = make_signed_dummy_op(&alice_id, 2, &alice_ent, "Post revoke op");
    assert!(
        bob.promises
            .apply_incoming_sync_batch_blocking(&alice_id.device_id, &[op_after_revoke])
            .is_err()
    );

    // Live TCP Noise_IK connect from revoked Alice to Bob must fail before handshake completion.
    let bob_port = bob.engine.listen_port().unwrap();
    let mut rev_stream = TcpStream::connect(format!("127.0.0.1:{bob_port}")).unwrap();
    rev_stream
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    let mut hs = build_sync_initiator(&alice_id, &bob.identity().noise_public_key).unwrap();
    ora_tray_lib::sync::crypto::noise_handshake_write(&mut hs, &mut rev_stream, &[]).unwrap();
    assert!(
        ora_tray_lib::sync::crypto::noise_handshake_read(&mut hs, &mut rev_stream).is_err(),
        "Revoked peer must fail Noise_IK handshake cleanly"
    );
}

#[test]
fn wire_protocol_rejects_oversized_truncated_utf8_version_masterkey_and_dropouts() {
    let alice = IsolatedNode::new("AliceWire");
    let bob = IsolatedNode::new("BobWire");
    trust_both(&alice, &bob);
    let _ = alice.engine.sync_now_blocking(None);
    assert!(wait_until(Duration::from_secs(2), || {
        !alice.engine.get_status_snapshot().syncing && !bob.engine.get_status_snapshot().syncing
    }));
    let alice_port = alice.engine.listen_port().unwrap();

    // 1. Oversized frame length (> 65535) & truncated TCP stream must not wedge listener!
    {
        let mut s = TcpStream::connect(format!("127.0.0.1:{alice_port}")).unwrap();
        let bad_len = (70_000u32).to_be_bytes();
        s.write_all(&bad_len).unwrap();
        s.flush().unwrap();
    }
    {
        let mut s = TcpStream::connect(format!("127.0.0.1:{alice_port}")).unwrap();
        let hdr = (500u32).to_be_bytes();
        s.write_all(&hdr).unwrap();
        s.write_all(&[1, 2, 3, 4]).unwrap(); // EOF mid-frame
        drop(s);
    }

    // Read-side bounded frame validator check directly on raw TcpListener
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let lport = l.local_addr().unwrap().port();
    let _c = std::thread::spawn(move || {
        let mut s = TcpStream::connect(format!("127.0.0.1:{lport}")).unwrap();
        let _ = write_framed_bytes(&mut s, b"ok");
        let _ = s.write_all(&(65_536u32).to_be_bytes());
    });
    let (mut srv, _) = l.accept().unwrap();
    assert_eq!(read_framed_bytes(&mut srv).unwrap(), b"ok");
    assert!(
        read_framed_bytes(&mut srv).unwrap_err().contains("65536"),
        "Oversized frame length must fail before allocating 65536+ bytes"
    );

    // 2. Unsupported protocol version, malformed JSON, invalid UTF-8, & master-key injection rejected
    let bad_ver = SyncMessage::Hello {
        protocol_version: 2,
        device_id: alice.identity().device_id,
        device_name: "Alice".to_owned(),
        sync_port: 44444,
        have_heads: BTreeMap::new(),
        timestamp_ms: now_unix_ms(),
    };
    assert!(validate_sync_message(&bad_ver).is_err());

    assert!(decode_wire_json::<SyncMessage>(b"\xff\xfe\xfa").is_err());
    assert!(decode_wire_json::<SyncMessage>(b"{not valid json").is_err());
    assert!(
        decode_wire_json::<SyncMessage>(br#"{"kind":"done","sqlcipher_key":"001122"}"#)
            .unwrap_err()
            .contains("forbidden key material")
    );
    assert!(
        decode_wire_json::<SyncMessage>(br#"{"kind":"done","master_key":"deadbeef"}"#)
            .unwrap_err()
            .contains("forbidden key material")
    );

    // 3. Interrupted Noise_IK TCP connection mid-session does NOT corrupt local storage and subsequent sync succeeds!
    let bob_id = bob.identity();
    {
        let mut s = TcpStream::connect(format!("127.0.0.1:{alice_port}")).unwrap();
        let mut hs = build_sync_initiator(&bob_id, &alice.identity().noise_public_key).unwrap();
        ora_tray_lib::sync::crypto::noise_handshake_write(&mut hs, &mut s, &[]).unwrap();
        let _ = ora_tray_lib::sync::crypto::noise_handshake_read(&mut hs, &mut s).unwrap();
        let mut ts = hs.into_transport_mode().unwrap();
        let hello = encode_wire_json(&SyncMessage::Hello {
            protocol_version: SYNC_WIRE_PROTOCOL_VERSION,
            device_id: bob_id.device_id.clone(),
            device_name: bob_id.device_name.clone(),
            sync_port: bob.engine.listen_port().unwrap(),
            have_heads: BTreeMap::new(),
            timestamp_ms: now_unix_ms(),
        })
        .unwrap();
        ora_tray_lib::sync::crypto::noise_transport_write(&mut ts, &mut s, &hello).unwrap();
        drop(s); // Abrupt mid-session drop before sending batches!
    }

    // Real promise sync still completes cleanly right after the aborted session!
    tauri::async_runtime::block_on(alice.promises.create_promise(CreatePromiseInput {
        action_text: "Survive network probes cleanly".to_owned(),
        counterparty: None,
        owner: None,
        raw_input: None,
        source_type: None,
        source_ref: None,
        due_at_ms: None,
        due_timezone: None,
        due_confidence: None,
    }))
    .unwrap();

    let summary = bob.engine.sync_now_blocking(None);
    assert_eq!(summary.succeeded_peers, 1);
    let bob_list =
        tauri::async_runtime::block_on(bob.promises.list_promises(Default::default())).unwrap();
    assert_eq!(bob_list.len(), 1);
    assert_eq!(bob_list[0].action_text, "Survive network probes cleanly");

    // Suppress unused helper lint checks while exercising responder build
    let _ = build_sync_responder(&alice.identity());
    let _ = save_paired_device;
    let _ = apply_incoming_sync_batch;
    let _ = consume_pairing_nonce;
    let _ = list_unsynced_changes_for_peer;
}

#[test]
fn locked_vault_and_missing_identity_key_fail_closed_across_all_sync_and_mutation_paths() {
    let dir = TempDir::new().unwrap();
    let db_path = dir.path().join(DB_FILENAME);
    let kp = Arc::new(MemoryKeyProvider::empty());
    let idp = Arc::new(MemoryIdentityKeyProvider::empty());

    // Case A: Encrypted DB locked -> pairing & sync & CRUD refuse cleanly without modifying DB!
    let p_id = {
        let svc = PromiseService::with_providers(db_path.clone(), kp.clone(), idp.clone(), None);
        assert!(svc.initialize_blocking().ready);
        let p = tauri::async_runtime::block_on(svc.create_promise(CreatePromiseInput {
            action_text: "Secret promise".to_owned(),
            counterparty: None,
            owner: None,
            raw_input: None,
            source_type: None,
            source_ref: None,
            due_at_ms: None,
            due_timezone: None,
            due_confidence: None,
        }))
        .unwrap();
        svc.shutdown();
        p.id
    };

    kp.set_locked(true);
    let locked_svc = PromiseService::with_providers(db_path.clone(), kp.clone(), idp.clone(), None);
    assert!(!locked_svc.initialize_blocking().ready);
    let locked_engine = SyncEngine::start(locked_svc.clone(), SyncEngineConfig::loopback_test());
    assert!(locked_engine.start_pairing(None).is_err());
    assert!(tauri::async_runtime::block_on(locked_svc.complete_promise(p_id.clone())).is_err());
    assert!(tauri::async_runtime::block_on(locked_svc.delete_promise(p_id.clone())).is_err());
    assert!(
        tauri::async_runtime::block_on(locked_svc.commit_import_review(CommitImportRequest {
            source_type: SourceType::Whatsapp,
            source_name: "chat.txt".to_owned(),
            source_hash: "0".to_owned(),
            total_messages: 0,
            candidate_count: 0,
            decisions: vec![],
        }))
        .is_err()
    );
    assert!(
        tauri::async_runtime::block_on(locked_svc.resolve_sync_conflict(ResolveConflictRequest {
            conflict_id: Uuid::now_v7().hyphenated().to_string(),
            choice: ConflictResolutionChoice::KeepLocal,
            merged: None,
        }))
        .is_err()
    );
    locked_engine.shutdown();
    locked_svc.shutdown();

    // Case B: DB master key available, but OS keyring `device-identity-v1` wiped/missing ->
    // storage opens READ-ONLY / identityUnavailable and refuses silent unsigned sync mutations!
    kp.set_locked(false);
    let empty_idp = Arc::new(MemoryIdentityKeyProvider::empty());
    let no_id_svc = PromiseService::with_providers(db_path.clone(), kp.clone(), empty_idp, None);
    let status = no_id_svc.initialize_blocking();
    assert!(status.ready);
    assert!(!no_id_svc.identity_status_cached().ready);
    assert!(
        tauri::async_runtime::block_on(no_id_svc.delete_promise(p_id))
            .unwrap_err()
            .contains("sync identity")
    );
    no_id_svc.shutdown();

    // Case C: Two independent vaults use distinct SQLCipher master keys & cross-key open fails!
    let dir_a = TempDir::new().unwrap();
    let dir_b = TempDir::new().unwrap();
    let db_a = dir_a.path().join(DB_FILENAME);
    let db_b = dir_b.path().join(DB_FILENAME);
    let key_a = MasterKey::generate().unwrap();
    let key_b = MasterKey::generate().unwrap();
    assert_ne!(key_a, key_b);

    {
        let mut conn_a = Connection::open(&db_a).unwrap();
        conn_a
            .key(None::<&str>, &*key_a.to_sqlcipher_raw_key_spec(), false)
            .unwrap();
        apply_migrations(&mut conn_a).unwrap();
    }
    {
        let mut conn_b = Connection::open(&db_b).unwrap();
        conn_b
            .key(None::<&str>, &*key_b.to_sqlcipher_raw_key_spec(), false)
            .unwrap();
        apply_migrations(&mut conn_b).unwrap();
    }

    // Attempt to decrypt DB A using DB B's master key MUST fail cleanly!
    let probe = Connection::open(&db_a).unwrap();
    probe
        .key(None::<&str>, &*key_b.to_sqlcipher_raw_key_spec(), false)
        .unwrap();
    assert!(
        probe
            .query_row("SELECT count(*) FROM sqlite_master", [], |r| r
                .get::<_, i64>(0))
            .is_err(),
        "Vault A encrypted DB must be unreadable with Vault B's key"
    );

    // Key format string check just to ensure clean encoding helper intact
    assert!(!b64url_encode(b"x").is_empty());
}
