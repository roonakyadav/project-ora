# Project Ora — Sync Architecture & Cryptographic Design (Phase 5B)

> **Status:** Design specification governing Phase 5B implementation (device identity, one-time pairing, Noise-encrypted LAN sync, append-only replication log, version-vector conflict resolution, and logical tombstones).
> **Constraint Summary:** Zero cloud relay, zero hosted database, zero SQLCipher master-key transfer, zero plaintext promise transmission over the network, and strict preservation of existing SQLCipher encryption + OS keyring protections per device.

---

## 1. Threat Model & Trust Assumptions

### Assets to Protect
1. **Promise confidentiality & integrity in transit:** `action_text`, `counterparty`, `due_at_ms`, `raw_input`, `status`, and provenance must remain confidential and tamper-evident between paired devices over untrusted local networks (public Wi-Fi, shared office/campus LANs, compromised routers).
2. **Per-device vault isolation at rest:** Each device holds its own random 256-bit SQLCipher master key (`sqlcipher-master-key-v1`) in its own OS keyring (`Secret Service` / `Credential Manager`). Compromising Device B's transport credentials or wire traffic must never expose Device A's SQLCipher key or raw database pages.
3. **Origin authenticity across multi-hop relay:** An intermediate trusted peer (`B`) forwarding historical changes authored by `A` to `C` must not be able to forge or silently alter `A`'s operations.
4. **Device authorization & anti-impersonation:** Passive observers, unauthenticated LAN hosts, expired/reused pairing tokens, and revoked peers must be rejected before receiving or mutating promise state.

### Adversary Capabilities & Defenses
| Threat Vector | Mitigation in Ora |
|---|---|
| **Passive LAN sniffing** (ARP/Wi-Fi/router capture) | All sync and pairing payloads post-identity-exchange run inside authenticated Noise AEAD channels (`ChaCha20-Poly1305` via `snow`); mDNS TXT records advertise only public device UUID, short fingerprint, display label, and protocol version. |
| **Active MITM during pairing** | `Noise_XXpsk3_25519_ChaChaPoly_SHA256` binds an ephemeral DH, inviter's pinned static X25519 key (verified in constant time after message 2), joiner's static X25519 key, handshake prologue (`nonce + inviter_device_id`), and 256-bit one-time CSPRNG `psk`; both users compare the derived Short Authentication String (SAS) + peer fingerprint and must approve on both devices before persisting trust. |
| **MITM / key-swap on reconnect** | Sync transport uses `Noise_IK_25519_ChaChaPoly_SHA256` where initiator authenticates responder's pinned X25519 static key and responder authenticates initiator's X25519 static key against `sync_devices` immediately after message 1. A peer ID's public key can never change silently. |
| **Invitation theft / replay / brute force** | Invitations carry a CSPRNG 256-bit bearer PSK and 128-bit single-use `nonce`, expire in 300 seconds, rate-limit failed handshakes (max 3 attempts), record consumed nonces (`sync_used_nonces`), zeroize secrets on exit/completion/expiry, and are never logged or persisted in plain files. |
| **Relay impersonation (`A -> B -> C`)** | Every `sync_changes` record carries `origin_device_id` + an Ed25519 signature (`verify_strict`) over canonical domain-separated bytes (`ora-op-v1\0...`). `B` forwards `A`'s original signed record unchanged and cannot produce valid `A` signatures. |
| **Unauthorized LAN scanners / public-internet exposure** | Listeners prefer private LAN interfaces (`10/8`, `172.16/12`, `192.168/16`, ULA `fc00::/7`) plus explicit loopback for local multi-vault tests (`enable_mdns = false` in tests); outbound dialing rejects public unicast/multicast/unspecified targets in normal LAN flows; bounded TCP frame length (`<= 65,535` bytes) + bounded concurrency + socket timeouts prevent OOM/slowloris DoS. |
| **Concurrent offline edits / silent data loss** | Per-origin `VersionVector` (`BTreeMap<device_id, u64>`) detects causal dominance (`A`), staleness (`B`), duplicates (`C`), and genuine concurrency (`D`). Concurrent writes (including delete-vs-update) never silently overwrite local data and are persisted in `sync_conflicts` until resolved. |

### Out-of-Scope / Trusted Computing Base
- Compromise of an unlocked host OS session (root/local malware reading process memory or unlocked OS keyring) or physical device theft while unlocked.
- Post-revocation erasure on an offline revoked device (see Section 12).

---

## 2. Architecture & Data-Flow Diagram

```text
  Device A (Linux / Windows)                                Device B (Linux / Windows)
+-----------------------------------+                     +-----------------------------------+
| OS Keyring (Secret Service/CredM) |                     | OS Keyring (Secret Service/CredM) |
|  ├─ sqlcipher-master-key-v1 (32B) |  NEVER TRANSMITTED  |  ├─ sqlcipher-master-key-v1 (32B) |
|  └─ device-identity-v1 (86B)      |                     |  └─ device-identity-v1 (86B)      |
|       ├─ device_id (UUIDv4, 16B)  |                     |       ├─ device_id (UUIDv4, 16B)  |
|       ├─ X25519 noise secret(32B) |                     |       ├─ X25519 noise secret(32B) |
|       └─ Ed25519 signing sec(32B) |                     |       └─ Ed25519 signing sec(32B) |
+-----------------+-----------------+                     +-----------------+-----------------+
                  |                                                         |
+-----------------v-----------------+                     +-----------------v-----------------+
| Encrypted SQLCipher `ora.db` (v4) |                     | Encrypted SQLCipher `ora.db` (v4) |
|  ├─ promises (+sync_version)      |                     |  ├─ promises (+sync_version)      |
|  ├─ sync_devices / sync_metadata  |                     |  ├─ sync_devices / sync_metadata  |
|  ├─ sync_changes (Ed25519 signed) |                     |  ├─ sync_changes (Ed25519 signed) |
|  ├─ sync_seen_changes / peer_heads|                     |  ├─ sync_seen_changes / peer_heads|
|  ├─ sync_tombstones / used_nonces |                     |  ├─ sync_tombstones / used_nonces |
|  └─ sync_conflicts                |                     |  └─ sync_conflicts                |
|  (promise_reminders stays LOCAL)  |                     |  (promise_reminders stays LOCAL)  |
+-----------------+-----------------+                     +-----------------+-----------------+
                  |                                                         |
+-----------------v-----------------+                     +-----------------v-----------------+
| PromiseService & ReminderEngine   |                     | PromiseService & ReminderEngine   |
|  - Transactional promise+op write |                     |  - Transactional promise+op write |
|  - Local reminder schedule notify |                     |  - Local reminder schedule notify |
+-----------------+-----------------+                     +-----------------+-----------------+
                  |                                                         |
+-----------------v-----------------+                     +-----------------v-----------------+
| Local LAN SyncEngine              |   Noise XXpsk3+SAS  | Local LAN SyncEngine              |
|  - Temp Pairing Listener (<=5min) |<------------------->|  - Pairing Joiner Client          |
|  - Pinned Peer Listener (port P)  |<===================>|  - Sync Client / Bidirectional    |
|  - mDNS `_ora-sync._tcp.local.`   |   Noise IK (AEAD)   |  - mDNS Browser (addr hint only)  |
+-----------------------------------+   + Signed Ops      +-----------------------------------+
```

---

## 3. Cryptographic Libraries & Verification

Selected established pure-Rust crates compatible with `rust-version = "1.92"` (no custom ciphers, KDFs, DH, or signatures):

| Crate | Version | License | Declared MSRV | Role | Selection Rationale |
|---|---|---|---|---|---|
| `snow` | `0.10.3` | `Apache-2.0 OR MIT` | `1.87` | Noise Protocol Framework (`XXpsk3`, `IK`, `ChaChaPoly`, `25519`, `SHA256`) | Standard Noise implementation in Rust; clean separation of handshake/transport states; exposes `get_handshake_hash()`, `get_remote_static()`, constant-time PSK injection, default RustCrypto backends (`curve25519-dalek`, `chacha20poly1305`, `sha2`, `getrandom`). |
| `ed25519-dalek` | `3.0.0` | `BSD-3-Clause` | `1.85` | Ed25519 origin signatures (`SigningKey`, `VerifyingKey::verify_strict`) | Pure-Rust Ed25519 with default `zeroize`, small-subgroup/malleability protection (`verify_strict`), aligns with workspace `zeroize` and `sha2 0.11`. |
| `subtle` | `2.6.1` | `BSD-3-Clause` | `—` | Constant-time equality (`ConstantTimeEq`) | Explicit constant-time comparison for static pubkey pinning and cryptographic digests. |
| `qrcode` | `0.15.0` | `MIT OR Apache-2.0` | `1.85` | QR module encoding (`default-features = false, features = ["std"]`) | Lightweight encoder returning exact dark/light module matrix (`QrCode::new` -> width + module vector rendered cleanly as React SVG without `image` crate bloat or unsafe HTML injection). |
| `mdns-sd` | `0.22.1` | `Apache-2.0 OR MIT` | `1.71` | Zero-conf LAN discovery (`_ora-sync._tcp.local.`) | Pure-Rust cross-platform mDNS/DNS-SD (`default-features = false`), blocks on kernel sockets/channels rather than polling loops. |
| `if-addrs` | `0.15.0` | `MIT OR BSD-3-Clause` | `—` | Private LAN interface enumeration | Portable Linux (`getifaddrs`) + Windows (`GetAdaptersAddresses`) interface lookup without external commands. |
| `base64` | `0.23.1` | `MIT OR Apache-2.0` | `—` | URL-safe canonical wire/invitation encoding | Already present in `Cargo.lock`. |

MSRV `rust-version = "1.92"` is preserved unchanged.

---

## 4. Device Identity, Key Storage & Key Lifecycle

### Identity Material & Storage Separation
1. **Random Device ID:** Each device generates an independent `Uuid::new_v4()` (`device_id`) via OS CSPRNG (`getrandom`).
2. **Dual Independent Identity Keypairs:**
   - **Noise Static X25519 (`32B` secret -> `32B` public):** Used exclusively for transport key agreement (`Noise_XXpsk3` during pairing, `Noise_IK` during sync).
   - **Ed25519 Signing Keypair (`32B` secret -> `32B` verifying key):** Used exclusively to sign (`SigningKey::sign`) and verify (`VerifyingKey::verify_strict`) logical sync operations and pairing identity proofs.
   - Rationale for two separate keys: Ed25519 operates in twisted Edwards signing coordinates while X25519 operates in Montgomery DH coordinates. Separating them ensures zero cross-protocol curve key reuse, allows independent key separation from SQLCipher storage encryption (`sqlcipher-master-key-v1`), and guarantees relayed operations carry non-repudiable origin signatures.
3. **Keyring Storage (`device-identity-v1`):**
   - Stored in the existing OS-keyring abstraction (`OsKeyringProvider::with_identity(service, "device-identity-v1")`) using binary `set_secret` / `get_secret`, NOT in files beside `ora.db`.
   - Exact format (`86 bytes`, zeroized on drop via `Zeroizing<Vec<u8>>` / `MasterKey`-style wrapper with `[REDACTED]` `Debug`):
     `b"ORAID1" (6B) || device_id (16B UUID bytes) || noise_static_secret (32B) || ed25519_signing_secret (32B)`
   - Windows uses `write_modifiers = Some({"persistence": "Local"})` (`CRED_PERSIST_LOCAL_MACHINE`), matching storage key hardening.
4. **SQLCipher Public Identity (`sync_metadata`):**
   - Stores non-secret metadata: `local_device_id`, `local_device_name`, `local_noise_pubkey`, `local_signing_pubkey`, `next_local_seq`, `sync_enabled`.
   - **Startup Fail-Closed Rules & Idempotency:**
     - If `sync_metadata` has no local identity AND keyring `device-identity-v1` is absent -> generate CSPRNG ID + keypairs, **persist `device-identity-v1` to OS keyring FIRST** (abort before DB write if keyring fails), then write `sync_metadata`.
     - If `sync_metadata` already has `local_device_id` AND keyring has `device-identity-v1` -> derive public keys from keyring secrets and compare against `sync_metadata` in constant time. Mismatch, missing keyring entry, corrupt length, or locked keyring transitions sync into **fail-closed unavailable state** (`IdentityKeyMissing` / `IdentityKeyMismatch` / `KeyringUnavailable`) without silently overwriting `device-identity-v1` or `sync_metadata`.
     - Restarts are strictly idempotent: identical `device_id`, `noise_pubkey`, and `signing_pubkey` persist across restarts.
5. **Key Lifecycle Summary (Part H §19):**
   - *Generation:* `getrandom::fill` via OS CSPRNG on first sync init (`v4` schema).
   - *Pairing Secret (`psk`):* Ephemeral 32-byte CSPRNG bearer secret held solely in zeroized RAM inside an active 300s single-use pairing session; wiped immediately on completion, expiry, failure, or cancel.
   - *Session Keys:* Forward-secret ChaCha20-Poly1305 send/recv keys derived per TCP session inside `snow::TransportState` and zeroized on drop when socket closes.
   - *Peer Pinning:* Verified `device_id`, `noise_pubkey`, `signing_pubkey` written transactionally into `sync_devices` only after both users approve the pairing SAS.
   - *Reconnection Auth:* Every sync connection verifies peer static key matches `sync_devices.noise_pubkey` (`ConstantTimeEq`) and `trust_state = 'trusted'`.
   - *Revocation:* Local removal/revocation marks `sync_devices.trust_state = 'revoked'` (and refuses future Noise sessions + relayed ops from that origin).
   - *Lost Device:* User revokes lost device on remaining paired devices; offline lost device's existing local `ora.db` cannot be remotely wiped, though it can no longer establish new sync sessions with revoking peers.
   - *Key Recovery:* Clearing OS keyring `device-identity-v1` while keeping an already-initialized `ora.db` triggers fail-closed sync lock; users can perform explicit reset/re-pair only by replacing local identity (which generates a brand new `device_id`, requiring re-pairing because old peers reject mismatched keys).
   - *DB vs Transport Separation:* `sqlcipher-master-key-v1` and `device-identity-v1` use separate OS keyring entries, separate CSPRNG material, and zero shared derivation.

---

## 5. One-Time Pairing Protocol (`ora-pair:v1`)

### Invitation Format
Versioned ASCII string encoded safely for QR codes and copy/paste:
`ora-pair:v1:<base64url_no_pad(compact_json)>`

Minimal payload fields (ZERO promise data, ZERO SQLCipher key):
- `v`: `1`
- `deviceId`: UUIDv4 string of inviter (`A`)
- `deviceName`: UTF-8 display label (advisory only)
- `noisePub`: Base64url(inviter 32B X25519 static pubkey)
- `signingPub`: Base64url(inviter 32B Ed25519 verifying pubkey)
- `fp`: SHA-256 fingerprint derived canonically from `("ora-fp-v1\0" || device_id_bytes || noise_pub || signing_pub)`
- `endpoints`: Non-public IP endpoint strings (private LAN interfaces, plus loopback in explicit test mode)
- `nonce`: Base64url(16B single-use CSPRNG nonce)
- `psk`: Base64url(32B CSPRNG one-time secret)
- `expiresAtMs`: UTC ms (`created_at_ms + 300_000`)

### Noise `XXpsk3` + Mutual SAS Approval Flow
1. **Device A** starts a temporary single-session pairing TCP listener, creates the 5-minute invitation (`consumed = false`, max failed attempts = `3`), displays QR matrix + redacted/copyable invitation text (`ora-pair:v1:...`). Wait UI never logs invitation text or `psk`.
2. **Device B** validates the invitation before dialing: checks expiry (`now < expiresAtMs`), `v == 1`, `deviceId != local_device_id`, fingerprint match, non-revoked peer status, and validates endpoint IPs (rejecting all public IP destinations unless explicitly permitted in non-public/test loopback harness; loopback allowed in isolated tests).
3. **Handshake (`Noise_XXpsk3_25519_ChaChaPoly_SHA256`):**
   - Both set `prologue = b"ora-pair-v1\0" || nonce || inviter_device_id_bytes` and `psk(3, &invitation.psk)`.
   - **Msg 1 (`B -> A`, `-> e`):** Empty unencrypted payload (version tag only).
   - **Msg 2 (`A -> B`, `<- e, ee, s, es`):** Encrypted payload contains `PairIdentityProof { device_id, device_name, noise_pubkey, signing_pubkey, sync_port, sig_ed25519(b"ora-pair-a-v1\0" || nonce || ids_and_keys) }`.
     - **B verifies immediately:** `hs.get_remote_static()` equals `invitation.noisePub` in constant time (`ConstantTimeEq`), `device_id == invitation.deviceId`, `signing_pubkey == invitation.signingPub`, and `verify_strict` passes! Any failure aborts BEFORE Msg 3.
   - **Msg 3 (`B -> A`, `-> s, se, psk`):** Encrypted payload contains B's `PairIdentityProof` signed by B's Ed25519 key (`b"ora-pair-b-v1\0" || nonce || ids_and_keys`), authenticated by both `se` AND `psk`.
     - **A verifies immediately:** Decryption proves B holds the exact `psk` and static X25519 key matching B's proof; `hs.get_remote_static()` matches `proof.noise_pubkey` in constant time; `verify_strict` passes; B is not self and not revoked (and if `B.device_id` already exists trusted on A, static keys must match existing record!). Wrong PSK/corrupt frame increments A's attempt counter (invalidates invitation at 3 failures) and aborts immediately.
   - **Readiness Confirmation (`A -> B`, encrypted `PairReadyMsg`):** Both transition into Noise `TransportState`, and A sends an encrypted `PairReadyMsg` to B confirming Msg 3 verified cleanly on A. Only after B decrypts `PairReadyMsg` (proving `psk` matched on A) does B enter `AwaitingApproval` and A consume the nonce against replay — ensuring mismatched `psk` or invalid proofs fail immediately instead of showing a misleading SAS screen.
4. **Interactive SAS Confirmation:**
   - Both extract 32-byte `handshake_hash = hs.get_handshake_hash()`, derive a canonical 6-digit + 8-hex SAS (`SHA-256(b"ora-sas-v1\0" || handshake_hash || sorted_pubkeys)`), and pause in `AwaitingApproval` while holding the encrypted `TransportState` socket open.
   - Both UIs display the peer's short fingerprint, device name, and identical 6-digit SAS confirmation code.
   - **Device A sends `PairApproval(true/false)` and Device B sends `PairApproval(true/false)` over the Noise transport channel.**
   - Only when BOTH exchange `PairApproval(true)`:
     - Each inserts `(device_id, device_name, noise_pubkey, signing_pubkey, last_known_addrs, trust_state='trusted')` into `sync_devices`.
     - A records `nonce` in `sync_used_nonces` and tears down the temporary pairing listener + zeroizes `psk`.
     - Both schedule an immediate initial sync session.
   - If either rejects, disconnects, or expires: neither device writes `sync_devices`, `psk` is zeroized, and temporary listener closes.

---

## 6. Wire Transport Protocol (`ora-sync/v1`)

### Framing & Resource Bounds
- Every TCP packet uses a 4-byte unsigned big-endian length header `[u32 len][payload]`.
- `MAX_WIRE_FRAME_BYTES = 65_535` (exact Noise packet limit: `65,519` max plaintext + `16` AEAD tag). Lengths `0` or `> 65_535` are rejected BEFORE allocation.
- Limits: `MAX_BATCH_CHANGES = 32`, `MAX_BATCH_PLAINTEXT_BYTES = 48_000`, `CONNECT_TIMEOUT = 5s`, `HANDSHAKE_TIMEOUT = 10s`, `IO_TIMEOUT = 15s`, `MAX_CONCURRENT_CONNECTIONS = 8`.
- Wire protocol version (`SYNC_WIRE_VERSION = 1`, `MIN_SUPPORTED_SYNC_WIRE_VERSION = 1`) is negotiated independently from SQLite schema version (`v4`) via `SyncHello` / `SyncHelloAck`. Incompatible protocol versions return an explicit `ErrorCode::UnsupportedVersion` frame and close cleanly.

### Sync Session Handshake (`Noise_IK_25519_ChaChaPoly_SHA256`)
- `prologue = b"ora-sync-v1\0"`.
- **Initiator** knows responder's pinned `noise_pubkey`, sends Msg 1 (`e, es, s, ss`) containing encrypted `SyncHello { wire_version, min_wire_version, device_id, device_name, sync_port }`.
- **Responder** decrypts Msg 1, extracts `hs.get_remote_static()`, looks up `sync_devices` by `device_id`:
  - Rejects if `device_id` unknown, `trust_state != 'trusted'`, or `hs.get_remote_static()` != pinned `noise_pubkey` (`ConstantTimeEq`).
  - Checks `wire_version` compatibility (`min <= 1 <= version`).
  - **Simultaneous Dial (`AB-BA`) Deadlock Prevention:** Checks `peer_lock.try_lock()` BEFORE writing Msg 2; if the peer session lock is currently held by an outgoing dial and `local_device_id < peer_device_id`, Responder drops the crossing inbound connection immediately so the higher-ID side yields (`Follower` backs off `25 ms` and retries once if needed) while the lower-ID side proceeds deterministically.
- **Responder** sends Msg 2 (`e, ee, se`) with encrypted `SyncHelloAck { wire_version, device_id, device_name, sync_port }`, enters `TransportState`.

### Encrypted Transport Message Types (`SyncMessage`)
Serialized JSON cleanly bounded per frame inside AEAD ciphertext:
1. `Hello` / `HelloAck` (inside handshake or post-handshake version confirm)
2. `HeadsExchange { heads: BTreeMap<String, u64> }` — sender's per-origin max contiguous sequence vector (`known_origins` heads)
3. `ChangeBatch { batch_id: String, changes: Vec<SignedSyncChange>, has_more: bool }`
4. `BatchAck { batch_id: String, acked_heads: BTreeMap<String, u64>, newly_detected_conflicts: u32 }`
5. `ConflictNotice { entity_id: String, kind: String }` — optional status telemetry (peer still independently detects conflict causally!)
6. `SyncError { code: String, message: String }` — sanitized error without paths/keys
7. `SessionClose`

---

## 7. Local Database Schema Design (Migration `v4: sync_and_conflict_tracking`)

Migration `v4` upgrades existing `v1`/`v2`/`v3` vaults transactionally (`TransactionBehavior::Immediate`) while preserving every existing row in `promises`, `import_batches`, `import_fingerprints`, and `promise_reminders`:

1. **`promises` extensions:**
   - `ALTER TABLE promises ADD COLUMN sync_version TEXT NOT NULL DEFAULT '{}';`
   - `ALTER TABLE promises ADD COLUMN last_origin_device_id TEXT;`
   - `ALTER TABLE promises ADD COLUMN last_origin_seq INTEGER NOT NULL DEFAULT 0;`
   - On first sync identity activation after `v4` upgrade, any existing promises with `sync_version = '{}'` are cleanly backfilled in a single transaction with signed `Upsert` records authored by the local device so pre-existing promises participate in sync.
2. **`sync_metadata` (`STRICT`):**
   - Stores local device public identity, device name, `next_local_seq` monotonic counter, sync enablement flag, and background backfill status (`singleton id = 1`).
3. **`sync_devices` (`STRICT`):**
   - `device_id TEXT PRIMARY KEY NOT NULL`
   - `device_name TEXT NOT NULL` (locally renamable display label)
   - `noise_pubkey BLOB NOT NULL` (`32B`)
   - `signing_pubkey BLOB NOT NULL` (`32B`)
   - `fingerprint TEXT NOT NULL`
   - `trust_state TEXT NOT NULL CHECK (trust_state IN ('trusted', 'revoked'))`
   - `last_known_addrs_json TEXT NOT NULL DEFAULT '[]'`
   - `paired_at_ms INTEGER NOT NULL`
   - `last_seen_at_ms INTEGER`
   - `last_sync_at_ms INTEGER`
   - `last_sync_status TEXT NOT NULL DEFAULT 'paired'`
   - `last_sync_error TEXT`
   - `revoked_at_ms INTEGER`
4. **`sync_known_origins` (`STRICT`):**
   - Tracks Ed25519 `signing_pubkey` pinned per group `origin_device_id` (`device_id PRIMARY KEY`), `learned_from_device_id`, `first_seen_at_ms` — preventing relayed key substitution across multi-device hops (`A -> B -> C`).
5. **`sync_changes` (`STRICT`, append-only):**
   - `rowid` preserves causal local/applied arrival order.
   - `change_id TEXT UNIQUE NOT NULL`, `entity_id TEXT NOT NULL`, `origin_device_id TEXT NOT NULL`, `origin_seq INTEGER NOT NULL` (`UNIQUE (origin_device_id, origin_seq)`), `op_type TEXT CHECK (op_type IN ('upsert', 'tombstone'))`, `version_vector_json TEXT NOT NULL`, `payload_json TEXT`, `origin_signing_pubkey BLOB NOT NULL`, `signature BLOB NOT NULL`, `created_at_ms INTEGER NOT NULL`, `received_from_device_id TEXT`.
   - Indexed on `(origin_device_id, origin_seq)` and `(entity_id)`.
6. **`sync_seen_changes` (`STRICT`):**
   - Tracks processed `change_id` + `(origin_device_id, origin_seq)` pairs for idempotent replay rejection even after history compaction.
7. **`sync_peer_heads` (`STRICT`):**
   - `(peer_device_id, origin_device_id) PRIMARY KEY`, `acked_seq INTEGER NOT NULL`, `updated_at_ms INTEGER NOT NULL`.
8. **`sync_tombstones` (`STRICT`):**
   - `entity_id PRIMARY KEY NOT NULL`, `sync_version TEXT NOT NULL`, `origin_device_id TEXT NOT NULL`, `origin_seq INTEGER NOT NULL`, `deleted_at_ms INTEGER NOT NULL`, `signature BLOB NOT NULL`, `retained_until_ms INTEGER NOT NULL`.
9. **`sync_conflicts` (`STRICT`):**
   - `id TEXT PRIMARY KEY NOT NULL`, `entity_id TEXT NOT NULL`, `conflict_kind TEXT NOT NULL CHECK (conflict_kind IN ('update_vs_update', 'delete_vs_update', 'update_vs_delete'))`, `local_version_json TEXT NOT NULL`, `remote_version_json TEXT NOT NULL`, `local_snapshot_json TEXT NOT NULL`, `remote_snapshot_json TEXT NOT NULL`, `local_origin_device_id TEXT NOT NULL`, `remote_origin_device_id TEXT NOT NULL`, `remote_change_id TEXT NOT NULL`, `local_updated_at_ms INTEGER NOT NULL`, `remote_updated_at_ms INTEGER NOT NULL`, `status TEXT NOT NULL CHECK (status IN ('unresolved', 'resolved'))`, `resolution_choice TEXT`, `resolved_at_ms INTEGER`, `resolved_change_id TEXT`, `created_at_ms INTEGER NOT NULL`.
   - Partial unique index ensuring at most one active `'unresolved'` conflict per `entity_id` (`CREATE UNIQUE INDEX idx_sync_conflicts_active_entity ON sync_conflicts(entity_id) WHERE status = 'unresolved'`), updated causally if further concurrent edits arrive before user resolution.
10. **`sync_used_nonces` (`STRICT`):**
    - `nonce_b64 TEXT PRIMARY KEY NOT NULL`, `expires_at_ms INTEGER NOT NULL`, `consumed_at_ms INTEGER NOT NULL` — persists consumed pairing nonces against replay across app restarts until expiration.

---

## 8. Synchronized Fields vs. Strictly Local Data (Part E §10)

| Synchronized Logical Promise Fields (`PromiseSyncPayload`) | Strictly Device-Local Data (NEVER Transmitted) |
|---|---|
| `id` (UUID preserved across devices) | SQLCipher `sqlcipher-master-key-v1` |
| `action_text` | `device-identity-v1` private keys (`noise_static_secret`, `signing_secret`) |
| `counterparty` | One-time pairing secrets (`psk`) & invitation tokens |
| `owner` (`me` / `other` / `mutual`) | Absolute filesystem paths, `import_batches`, `import_fingerprints` batch file paths |
| `raw_input` | `snoozed_until_ms` (local reminder schedule state) |
| `source_type` (`manual`, `quick_capture`, `whatsapp`, `email`) | `promise_reminders` (delivery attempts, active notification tokens, OS notification IDs, retry backoff) |
| `source_ref` (sanitized label only; filesystem path strings stripped) | OS keyring identifiers/metadata & WebView cache directories |
| `due_at_ms`, `due_has_time`, `due_timezone`, `due_confidence` | Local shortcut/notification status & UI dialog state |
| `status` (`open`, `done`, `cancelled`), `created_at_ms`, `updated_at_ms`, `completed_at_ms` | Local `sync_devices` display renames |
| `import_fingerprint` (SHA-256 content dedup key, optional) | Unpaired mDNS cache |

---

## 9. Transactional Mutation Integration, Causal Versioning & Conflict Resolution

### Atomic Repository Coupling (Part E §12)
Every repository mutation runs inside `TransactionBehavior::Immediate` (`conn.transaction_with_behavior(...)`) and atomically appends its signed `sync_changes` event (and advances `sync_metadata.next_local_seq` + `promises.sync_version`):
1. `create_promise` / `create_promise_with_details` -> `Upsert` (`{"local": seq}`)
2. `capture_quick_promise` -> `Upsert` (`{"local": seq}`)
3. `commit_import_review` (each accepted WhatsApp/EML promise) -> `Upsert` (`{"local": seq++}`)
4. `update_promise` / `update_promise_with_due_flag`:
   - If ONLY `snoozed_until_ms` changed -> updates local DB only; **ZERO sync event emitted**.
   - If any synchronized field changed (`action_text`, `counterparty`, `owner`, `due_at_ms`, `due_has_time`, `due_timezone`, `due_confidence`) -> increments local `seq`, joins onto existing `sync_version`, emits signed `Upsert` excluding `snoozed_until_ms`.
5. `complete_promise` -> sets `status = 'done'`, `completed_at_ms`, increments `sync_version`, emits signed `Upsert`.
6. `cancel_promise` -> sets `status = 'cancelled'`, increments `sync_version`, emits signed `Upsert`.
7. `apply_notification_done` (in-app tray & Windows `-Embedding`) -> marks `done`, increments `sync_version`, emits signed `Upsert`.
8. `apply_notification_snooze` -> updates `snoozed_until_ms` + `promise_reminders` ONLY; **ZERO sync event emitted**.
9. `delete_promise` -> removes row from `promises` (cascading local `promise_reminders`), writes `sync_tombstones`, emits signed `Tombstone` (`op_type = 'tombstone'`).
10. When sync is enabled (`sync_metadata` initialized), missing/locked identity signer aborts the mutation transaction cleanly (`StorageError::SyncIdentityUnavailable`), preventing unlogged mutations.

### Version-Vector Comparison (`BTreeMap<String, u64>`)
Given `local_vv` and `incoming_vv`:
- **Equal (`local == incoming`) / already in `sync_seen_changes`:** **Case C — Duplicate / No-op.**
- **Incoming dominates (`∀k: incoming[k] >= local[k]` and `∃k: incoming[k] > local[k]`):** **Case A — Apply transactionally.**
  - For `Upsert`: applies synchronized fields, preserves local `snoozed_until_ms` if remaining `open` (clears snooze if transitioning to `done`/`cancelled`), deduplicates against any existing `import_fingerprint` collision safely, resets `promise_reminders` if schedule changed, logs op in `sync_changes`, clears any superseded unresolved conflict if `incoming` also dominates `conflict.remote_version`, removes any older local tombstone if re-created causally after tombstone.
  - For `Tombstone`: deletes active promise from `promises` (`DELETE FROM promise_reminders` via cascade), records tombstone in `sync_tombstones`, resolves any superseded conflict.
- **Local dominates (`∀k: local[k] >= incoming[k]` and `∃k: local[k] > incoming[k]`):** **Case B — Stale operation.**
  - Records op in `sync_seen_changes` and `sync_changes` (for peer history convergence if needed) **without overwriting newer local promise or deleting newer local state over an older tombstone**.
- **Concurrent (`∃d1: local[d1] > incoming[d1]` and `∃d2: incoming[d2] > local[d2]`):** **Case D — Explicit Conflict.**
  - Never overwrites local visible `promises` or `sync_tombstones` silently.
  - Upserts into `sync_conflicts` preserving full `local_snapshot_json` + `remote_snapshot_json`, `conflict_kind` (`update_vs_update`, `delete_vs_update`, `update_vs_delete`), originating `device_id`s, versions, and timestamps, and surfaces conflict count & review UI.

### Conflict Resolution Semantics
User chooses **Keep Local**, **Use Remote**, or **Manual Merge** (editing `action_text`, `counterparty`, `owner`, `due_*`, `status`, or confirming deletion):
1. Compute `resolved_vv = point_wise_max(local_vv, remote_vv)` and increment `resolved_vv[local_device_id] = next_local_seq`.
2. Inside one SQLite immediate transaction:
   - Update/insert/tombstone the entity (`promises` or `sync_tombstones`) using `resolved_vv`.
   - Record signed resolution operation (`Upsert` or `Tombstone`) in `sync_changes`.
   - Mark the `sync_conflicts` row `'resolved'` with choice, timestamp, and `resolved_change_id` (unresolved conflict is never deleted prior to durable commit).
3. Propagates automatically on next sync to ALL paired devices (`A`, `B`, `C`), whose version-vector comparison guarantees `resolved_vv` dominates both branches and converges deterministically.

---

## 10. Multi-Device Propagation, Discovery, Offline Behavior & Retention

- **Bidirectional Batch Sync:** On connect (manual **Sync Now** or automatic event-driven LAN trigger with bounded exponential backoff `10s -> 30s -> 90s -> 300s`), Peer X exchanges its `HeadsExchange` vector (`origin_device_id -> max_seq`), receives missing signed changes in `rowid ASC` batches (`<= 32` ops / `<= 48 KB`), applies each batch transactionally, emits `BatchAck`, then reverses direction in the same Noise session. Crashes mid-session leave previously committed batches intact and allow exact resumability with zero duplicate rows.
- **Discovery & Non-Polling Idle Guarantee:** mDNS daemon (`_ora-sync._tcp.local.`) reacts to kernel UDP events on a single background thread (`flume` receiver), updates `last_known_addrs` for trusted `device_id`s on `ServiceResolved`, and signals a `Condvar` worker rather than polling on tight timers — preserving ~`0.00%` idle CPU. Loopback / explicit manual `ip:port` connect works even when multicast mDNS is blocked by router AP-isolation or firewall rules.
- **History & Tombstone Compaction:** `sync_changes` and `sync_tombstones` are retained append-only as long as any active trusted `sync_devices` row has `acked_seq < origin_seq`. Non-resurrection tombstones remain retained conservatively (minimum 30 days AND only eligible for retirement after every active trusted device acknowledges past `origin_seq`).

---

## 11. Honest Limitations & Network Requirements

1. **Same-LAN / Direct IPv4/IPv6 Reachability:** Designed for devices reachable over the same subnet, local VLAN, or private VPN mesh without cloud relay, UPnP, or router port forwarding. Hosts behind symmetric NAT or Wi-Fi Client/AP Isolation require allowing local TCP traffic on the displayed ephemeral/configured Ora sync port (e.g. Windows Defender Firewall private-network allow rule or `ufw`/`firewalld` LAN TCP allow rule).
2. **Revocation Limitations:** Marking a peer revoked immediately blocks future Noise sessions and relayed origin operations on this device; however, **offline revoked devices cannot be notified while offline**, and **promise copies already persisted in a revoked device's SQLite database cannot be remotely deleted**.
3. **Physical Windows Host Validation:** Rust sync/Noise/storage modules follow cross-platform abstractions (`if-addrs`, `mdns-sd`, `keyring-core`), while physical Windows 10/11 firewall prompt UX and multi-host LAN validation are deferred to the dedicated Windows testing milestone after UI redesign.
4. **QR Camera Scanning:** Desktop QR display is built in (crisp local SVG matrix); joining accepts copy/paste `ora-pair:v1:...` invitations rather than webcam capture.
