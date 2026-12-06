use std::io::{Read, Write};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, TcpStream};
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use ed25519_dalek::{Signature, Signer, SigningKey, VerifyingKey};
use qrcode::{Color, QrCode};
use sha2::{Digest, Sha256};
use snow::params::DHChoice;
use snow::resolvers::{CryptoResolver, DefaultResolver};
use snow::{Builder, HandshakeState, TransportState};
use subtle::ConstantTimeEq;
use zeroize::Zeroizing;

use crate::domain::{PromiseSyncPayload, QrMatrix, SignedSyncChange, SyncOpType, VersionVector};
use crate::storage::{DeviceIdentitySecret, StorageError};

pub const NOISE_PAIRING_PARAMS: &str = "Noise_XXpsk3_25519_ChaChaPoly_SHA256";
pub const NOISE_SYNC_PARAMS: &str = "Noise_IK_25519_ChaChaPoly_SHA256";
pub const MAX_WIRE_FRAME_BYTES: usize = 65_535;
pub const MAX_WIRE_PLAINTEXT_BYTES: usize = 65_519;

const FINGERPRINT_DOMAIN: &[u8] = b"ora-fp-v1\0";
const CHANGE_SIG_DOMAIN: &[u8] = b"ora-op-v1\0";
const PAIR_PROOF_DOMAIN: &[u8] = b"ora-pair-proof-v1\0";
const SAS_DOMAIN: &[u8] = b"ora-sas-v1\0";

/// Unlocked in-memory local cryptographic identity derived from OS keyring `device-identity-v1`.
#[derive(Clone)]
pub struct LocalSyncIdentity {
    pub device_id: String,
    pub device_name: String,
    noise_static_secret: Zeroizing<[u8; 32]>,
    pub noise_public_key: [u8; 32],
    signing_secret: Zeroizing<[u8; 32]>,
    pub signing_public_key: [u8; 32],
    pub fingerprint: String,
}

impl std::fmt::Debug for LocalSyncIdentity {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LocalSyncIdentity")
            .field("device_id", &self.device_id)
            .field("device_name", &self.device_name)
            .field("fingerprint", &self.fingerprint)
            .field("secrets", &"[REDACTED]")
            .finish()
    }
}

impl LocalSyncIdentity {
    pub fn from_secret(
        secret: &DeviceIdentitySecret,
        device_name: impl Into<String>,
    ) -> Result<Self, StorageError> {
        let device_id = secret.device_id();
        let noise_static_secret = secret.noise_static_secret();
        let signing_secret = secret.signing_secret();

        let noise_public_key = derive_noise_public_key(&noise_static_secret)?;
        let signing_key = SigningKey::from_bytes(&signing_secret);
        let signing_public_key = signing_key.verifying_key().to_bytes();
        let fingerprint =
            compute_identity_fingerprint(&device_id, &noise_public_key, &signing_public_key);

        Ok(Self {
            device_id,
            device_name: device_name.into(),
            noise_static_secret,
            noise_public_key,
            signing_secret,
            signing_public_key,
            fingerprint,
        })
    }

    pub fn noise_static_secret(&self) -> &[u8; 32] {
        &self.noise_static_secret
    }

    pub fn signing_key(&self) -> SigningKey {
        SigningKey::from_bytes(&self.signing_secret)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn sign_sync_change(
        &self,
        change_id: &str,
        entity_id: &str,
        origin_seq: u64,
        op_type: SyncOpType,
        version_vector: &VersionVector,
        payload: Option<&PromiseSyncPayload>,
        created_at_ms: i64,
    ) -> Result<SignedSyncChange, StorageError> {
        let canonical = canonical_change_signing_bytes(
            change_id,
            entity_id,
            &self.device_id,
            origin_seq,
            op_type,
            version_vector,
            payload,
            created_at_ms,
        )?;
        let sig = self.signing_key().sign(&canonical);
        Ok(SignedSyncChange {
            change_id: change_id.to_owned(),
            entity_id: entity_id.to_owned(),
            origin_device_id: self.device_id.clone(),
            origin_seq,
            op_type,
            version_vector: version_vector.clone(),
            payload: payload.cloned(),
            created_at_ms,
            origin_signing_pubkey: self.signing_public_key.to_vec(),
            signature: sig.to_bytes().to_vec(),
        })
    }

    pub fn sign_pair_proof(&self, role_tag: &[u8], nonce: &[u8], sync_port: u16) -> Vec<u8> {
        let msg = canonical_pair_proof_bytes(
            role_tag,
            nonce,
            &self.device_id,
            &self.noise_public_key,
            &self.signing_public_key,
            sync_port,
        );
        self.signing_key().sign(&msg).to_bytes().to_vec()
    }
}

/// Derives the Curve25519 public key corresponding to a 32-byte static secret using `snow`'s own DH.
pub fn derive_noise_public_key(secret: &[u8; 32]) -> Result<[u8; 32], StorageError> {
    let mut dh = DefaultResolver
        .resolve_dh(&DHChoice::Curve25519)
        .ok_or_else(|| StorageError::CryptoRng("snow_curve25519_unavailable".to_owned()))?;
    dh.set(secret);
    let mut out = [0u8; 32];
    let pub_slice = dh.pubkey();
    if pub_slice.len() != 32 {
        return Err(StorageError::InvalidKeyMaterial(
            "unexpected_curve25519_pubkey_len".to_owned(),
        ));
    }
    out.copy_from_slice(pub_slice);
    Ok(out)
}

/// Canonical short identity fingerprint formatted as uppercase hex blocks (`XXXX-XXXX-XXXX-XXXX`).
pub fn compute_identity_fingerprint(
    device_id: &str,
    noise_pubkey: &[u8; 32],
    signing_pubkey: &[u8; 32],
) -> String {
    let mut hasher = Sha256::new();
    hasher.update(FINGERPRINT_DOMAIN);
    hasher.update(device_id.as_bytes());
    hasher.update(noise_pubkey);
    hasher.update(signing_pubkey);
    let digest = hasher.finalize();
    format!(
        "{:02X}{:02X}-{:02X}{:02X}-{:02X}{:02X}-{:02X}{:02X}",
        digest[0], digest[1], digest[2], digest[3], digest[4], digest[5], digest[6], digest[7]
    )
}

pub fn constant_time_eq_bytes(lhs: &[u8], rhs: &[u8]) -> bool {
    lhs.len() == rhs.len() && bool::from(lhs.ct_eq(rhs))
}

pub fn b64url_encode(bytes: &[u8]) -> String {
    URL_SAFE_NO_PAD.encode(bytes)
}

pub fn b64url_decode(raw: &str) -> Result<Vec<u8>, String> {
    URL_SAFE_NO_PAD
        .decode(raw.trim().as_bytes())
        .map_err(|_| "invalid base64url encoding".to_owned())
}

pub fn b64url_decode_32(raw: &str, label: &str) -> Result<[u8; 32], String> {
    let bytes = b64url_decode(raw)?;
    if bytes.len() != 32 {
        return Err(format!("{label} must be exactly 32 bytes"));
    }
    let mut out = [0u8; 32];
    out.copy_from_slice(&bytes);
    Ok(out)
}

pub fn b64url_decode_16(raw: &str, label: &str) -> Result<[u8; 16], String> {
    let bytes = b64url_decode(raw)?;
    if bytes.len() != 16 {
        return Err(format!("{label} must be exactly 16 bytes"));
    }
    let mut out = [0u8; 16];
    out.copy_from_slice(&bytes);
    Ok(out)
}

pub fn canonical_pair_proof_bytes(
    role_tag: &[u8],
    nonce: &[u8],
    device_id: &str,
    noise_pubkey: &[u8; 32],
    signing_pubkey: &[u8; 32],
    sync_port: u16,
) -> Vec<u8> {
    let mut out = Vec::with_capacity(160);
    out.extend_from_slice(PAIR_PROOF_DOMAIN);
    write_len_prefixed(&mut out, role_tag);
    write_len_prefixed(&mut out, nonce);
    write_len_prefixed(&mut out, device_id.as_bytes());
    out.extend_from_slice(noise_pubkey);
    out.extend_from_slice(signing_pubkey);
    out.extend_from_slice(&sync_port.to_be_bytes());
    out
}

pub fn verify_pair_proof(
    role_tag: &[u8],
    nonce: &[u8],
    device_id: &str,
    noise_pubkey: &[u8; 32],
    signing_pubkey: &[u8; 32],
    sync_port: u16,
    sig_bytes: &[u8],
) -> Result<(), String> {
    let vk = VerifyingKey::from_bytes(signing_pubkey)
        .map_err(|_| "invalid peer Ed25519 verifying key".to_owned())?;
    let sig = Signature::from_slice(sig_bytes)
        .map_err(|_| "invalid peer Ed25519 signature encoding".to_owned())?;
    let msg = canonical_pair_proof_bytes(
        role_tag,
        nonce,
        device_id,
        noise_pubkey,
        signing_pubkey,
        sync_port,
    );
    vk.verify_strict(&msg, &sig)
        .map_err(|_| "peer pairing identity signature failed verification".to_owned())
}

#[allow(clippy::too_many_arguments)]
pub fn canonical_change_signing_bytes(
    change_id: &str,
    entity_id: &str,
    origin_device_id: &str,
    origin_seq: u64,
    op_type: SyncOpType,
    version_vector: &VersionVector,
    payload: Option<&PromiseSyncPayload>,
    created_at_ms: i64,
) -> Result<Vec<u8>, StorageError> {
    version_vector
        .validate()
        .map_err(StorageError::InvalidInput)?;

    let mut out = Vec::with_capacity(512);
    out.extend_from_slice(CHANGE_SIG_DOMAIN);
    write_len_prefixed(&mut out, change_id.as_bytes());
    write_len_prefixed(&mut out, entity_id.as_bytes());
    write_len_prefixed(&mut out, origin_device_id.as_bytes());
    out.extend_from_slice(&origin_seq.to_be_bytes());
    write_len_prefixed(&mut out, op_type.as_str().as_bytes());

    let vv_len = u32::try_from(version_vector.0.len())
        .map_err(|_| StorageError::InvalidInput("version vector too large".to_owned()))?;
    out.extend_from_slice(&vv_len.to_be_bytes());
    for (dev, &seq) in &version_vector.0 {
        write_len_prefixed(&mut out, dev.as_bytes());
        out.extend_from_slice(&seq.to_be_bytes());
    }
    out.extend_from_slice(&created_at_ms.to_be_bytes());

    match (op_type, payload) {
        (SyncOpType::Upsert, Some(p)) => {
            out.push(0x01);
            write_len_prefixed(&mut out, p.id.as_bytes());
            write_len_prefixed(&mut out, p.action_text.as_bytes());
            write_opt_str(&mut out, p.counterparty.as_deref());
            write_len_prefixed(&mut out, p.owner.as_str().as_bytes());
            write_len_prefixed(&mut out, p.raw_input.as_bytes());
            write_len_prefixed(&mut out, p.source_type.as_str().as_bytes());
            write_opt_str(&mut out, p.source_ref.as_deref());
            write_opt_i64(&mut out, p.due_at_ms);
            out.push(u8::from(p.due_has_time));
            write_len_prefixed(&mut out, p.due_timezone.as_bytes());
            write_len_prefixed(&mut out, p.due_confidence.as_str().as_bytes());
            write_len_prefixed(&mut out, p.status.as_str().as_bytes());
            out.extend_from_slice(&p.created_at_ms.to_be_bytes());
            out.extend_from_slice(&p.updated_at_ms.to_be_bytes());
            write_opt_i64(&mut out, p.completed_at_ms);
            write_opt_str(&mut out, p.import_fingerprint.as_deref());
        }
        (SyncOpType::Tombstone, None) => {
            out.push(0x00);
        }
        _ => {
            return Err(StorageError::InvalidInput(
                "sync change op_type and payload presence mismatch".to_owned(),
            ));
        }
    }

    Ok(out)
}

pub fn verify_signed_change(
    change: &SignedSyncChange,
    expected_signing_pubkey: Option<&[u8]>,
) -> Result<(), String> {
    if change.origin_seq == 0 {
        return Err("origin_seq must be >= 1".to_owned());
    }
    if change.origin_signing_pubkey.len() != 32 {
        return Err("origin_signing_pubkey must be 32 bytes".to_owned());
    }
    if let Some(expected) = expected_signing_pubkey
        && !constant_time_eq_bytes(&change.origin_signing_pubkey, expected)
    {
        return Err("origin signing key mismatch against trusted peer record".to_owned());
    }
    if change.signature.len() != 64 {
        return Err("signature must be 64 bytes".to_owned());
    }
    change.version_vector.validate()?;
    if change.version_vector.get(&change.origin_device_id) != change.origin_seq {
        return Err("version vector does not match origin_device_id sequence counter".to_owned());
    }
    if let Some(payload) = &change.payload {
        let mut normalized = payload.clone();
        normalized.normalize_and_validate()?;
        if &normalized != payload {
            return Err("sync payload failed canonical validation".to_owned());
        }
        if payload.id != change.entity_id {
            return Err("sync payload id does not match change entity_id".to_owned());
        }
    }

    let mut key_bytes = [0u8; 32];
    key_bytes.copy_from_slice(&change.origin_signing_pubkey);
    let vk = VerifyingKey::from_bytes(&key_bytes)
        .map_err(|_| "invalid Ed25519 verifying key".to_owned())?;
    let sig = Signature::from_slice(&change.signature)
        .map_err(|_| "invalid Ed25519 signature bytes".to_owned())?;

    let canonical = canonical_change_signing_bytes(
        &change.change_id,
        &change.entity_id,
        &change.origin_device_id,
        change.origin_seq,
        change.op_type,
        &change.version_vector,
        change.payload.as_ref(),
        change.created_at_ms,
    )
    .map_err(|e| e.to_user_message())?;

    vk.verify_strict(&canonical, &sig)
        .map_err(|_| "operation Ed25519 signature verification failed".to_owned())
}

/// Computes symmetric 6-digit Short Authentication String from the Noise handshake hash and pinned keys.
pub fn derive_sas_code(
    handshake_hash: &[u8],
    inviter_noise_pub: &[u8; 32],
    joiner_noise_pub: &[u8; 32],
) -> String {
    let mut hasher = Sha256::new();
    hasher.update(SAS_DOMAIN);
    let len_bytes = u32::try_from(handshake_hash.len())
        .unwrap_or(u32::MAX)
        .to_be_bytes();
    hasher.update(len_bytes);
    hasher.update(handshake_hash);
    hasher.update(inviter_noise_pub);
    hasher.update(joiner_noise_pub);
    let digest = hasher.finalize();
    let val = u32::from_be_bytes([digest[0], digest[1], digest[2], digest[3]]) % 1_000_000;
    format!("{:03}-{:03}", val / 1000, val % 1000)
}

/// Generates a compact QR module matrix for local JSX SVG rendering (no external network requests).
pub fn generate_qr_matrix(payload: &str) -> Result<QrMatrix, String> {
    let code = QrCode::new(payload.as_bytes()).map_err(|e| format!("qr encode failed: {e}"))?;
    let width = code.width();
    let modules = code
        .to_colors()
        .into_iter()
        .map(|c| if c == Color::Dark { 1u8 } else { 0u8 })
        .collect();
    Ok(QrMatrix { width, modules })
}

/// Writes a strictly length-prefixed wire frame (`u32` big-endian length <= `MAX_WIRE_FRAME_BYTES`).
pub fn write_framed_bytes(stream: &mut TcpStream, data: &[u8]) -> Result<(), String> {
    if data.is_empty() || data.len() > MAX_WIRE_FRAME_BYTES {
        return Err(format!(
            "outbound frame length {} exceeds Noise limit ({MAX_WIRE_FRAME_BYTES})",
            data.len()
        ));
    }
    let len_bytes = (data.len() as u32).to_be_bytes();
    stream
        .write_all(&len_bytes)
        .and_then(|_| stream.write_all(data))
        .and_then(|_| stream.flush())
        .map_err(|e| format!("socket write failed: {}", e.kind()))
}

/// Reads a strictly bounded length-prefixed frame BEFORE allocating payload memory.
pub fn read_framed_bytes(stream: &mut TcpStream) -> Result<Vec<u8>, String> {
    let mut len_buf = [0u8; 4];
    stream
        .read_exact(&mut len_buf)
        .map_err(|e| format!("socket read frame length failed: {}", e.kind()))?;
    let len = u32::from_be_bytes(len_buf) as usize;
    if len == 0 || len > MAX_WIRE_FRAME_BYTES {
        return Err(format!(
            "rejected inbound frame of invalid length {len} (allowed 1..={MAX_WIRE_FRAME_BYTES})"
        ));
    }
    let mut buf = vec![0u8; len];
    stream
        .read_exact(&mut buf)
        .map_err(|e| format!("socket read truncated frame body: {}", e.kind()))?;
    Ok(buf)
}

/// Attempts to read a length-prefixed frame with a short initial poll timeout on byte 0.
/// Returns `Ok(None)` cleanly without consuming partial frame state when no data is available yet.
pub fn try_read_framed_bytes(
    stream: &mut TcpStream,
    first_byte_timeout: Duration,
    body_timeout: Duration,
) -> Result<Option<Vec<u8>>, String> {
    use std::io::ErrorKind;

    stream
        .set_read_timeout(Some(first_byte_timeout))
        .map_err(|e| format!("failed setting poll timeout: {}", e.kind()))?;
    let mut b0 = [0u8; 1];
    match stream.read(&mut b0) {
        Ok(0) => return Err("peer closed connection".to_owned()),
        Ok(_) => {}
        Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {
            return Ok(None);
        }
        Err(e) => return Err(format!("socket read failed: {}", e.kind())),
    }

    stream
        .set_read_timeout(Some(body_timeout))
        .map_err(|e| format!("failed setting body timeout: {}", e.kind()))?;
    let mut len_buf = [b0[0], 0, 0, 0];
    stream
        .read_exact(&mut len_buf[1..])
        .map_err(|e| format!("socket read frame length failed: {}", e.kind()))?;
    let len = u32::from_be_bytes(len_buf) as usize;
    if len == 0 || len > MAX_WIRE_FRAME_BYTES {
        return Err(format!(
            "rejected inbound frame of invalid length {len} (allowed 1..={MAX_WIRE_FRAME_BYTES})"
        ));
    }
    let mut buf = vec![0u8; len];
    stream
        .read_exact(&mut buf)
        .map_err(|e| format!("socket read truncated frame body: {}", e.kind()))?;
    Ok(Some(buf))
}

pub fn noise_handshake_write(
    hs: &mut HandshakeState,
    stream: &mut TcpStream,
    payload: &[u8],
) -> Result<(), String> {
    let mut buf = vec![0u8; MAX_WIRE_FRAME_BYTES];
    let n = hs
        .write_message(payload, &mut buf)
        .map_err(|e| format!("noise handshake write failed: {e}"))?;
    write_framed_bytes(stream, &buf[..n])
}

pub fn noise_handshake_read(
    hs: &mut HandshakeState,
    stream: &mut TcpStream,
) -> Result<Vec<u8>, String> {
    let frame = read_framed_bytes(stream)?;
    let mut payload = vec![0u8; MAX_WIRE_FRAME_BYTES];
    let n = hs
        .read_message(&frame, &mut payload)
        .map_err(|e| format!("noise handshake authentication failed: {e}"))?;
    payload.truncate(n);
    Ok(payload)
}

pub fn noise_transport_write(
    ts: &mut TransportState,
    stream: &mut TcpStream,
    plaintext: &[u8],
) -> Result<(), String> {
    if plaintext.len() > MAX_WIRE_PLAINTEXT_BYTES {
        return Err("sync plaintext message exceeds maximum Noise packet budget".to_owned());
    }
    let mut buf = vec![0u8; MAX_WIRE_FRAME_BYTES];
    let n = ts
        .write_message(plaintext, &mut buf)
        .map_err(|e| format!("noise encrypt failed: {e}"))?;
    write_framed_bytes(stream, &buf[..n])
}

pub fn noise_transport_read(
    ts: &mut TransportState,
    stream: &mut TcpStream,
) -> Result<Vec<u8>, String> {
    let frame = read_framed_bytes(stream)?;
    let mut plaintext = vec![0u8; MAX_WIRE_FRAME_BYTES];
    let n = ts
        .read_message(&frame, &mut plaintext)
        .map_err(|_| "encrypted transport decryption or authentication failed".to_owned())?;
    plaintext.truncate(n);
    Ok(plaintext)
}

pub fn noise_transport_try_read(
    ts: &mut TransportState,
    stream: &mut TcpStream,
    poll_timeout: Duration,
    body_timeout: Duration,
) -> Result<Option<Vec<u8>>, String> {
    let Some(frame) = try_read_framed_bytes(stream, poll_timeout, body_timeout)? else {
        return Ok(None);
    };
    let mut plaintext = vec![0u8; MAX_WIRE_FRAME_BYTES];
    let n = ts
        .read_message(&frame, &mut plaintext)
        .map_err(|_| "encrypted transport decryption or authentication failed".to_owned())?;
    plaintext.truncate(n);
    Ok(Some(plaintext))
}

pub fn build_pairing_initiator(
    identity: &LocalSyncIdentity,
    psk: &[u8; 32],
    nonce: &[u8; 16],
    inviter_device_id: &str,
) -> Result<HandshakeState, String> {
    let prologue = pairing_prologue(nonce, inviter_device_id);
    Builder::new(
        NOISE_PAIRING_PARAMS
            .parse()
            .map_err(|e| format!("invalid noise params: {e}"))?,
    )
    .local_private_key(identity.noise_static_secret())
    .map_err(|e| format!("noise local key error: {e}"))?
    .psk(3, psk)
    .map_err(|e| format!("noise psk error: {e}"))?
    .prologue(&prologue)
    .map_err(|e| format!("noise prologue error: {e}"))?
    .build_initiator()
    .map_err(|e| format!("failed to build pairing initiator: {e}"))
}

pub fn build_pairing_responder(
    identity: &LocalSyncIdentity,
    psk: &[u8; 32],
    nonce: &[u8; 16],
    inviter_device_id: &str,
) -> Result<HandshakeState, String> {
    let prologue = pairing_prologue(nonce, inviter_device_id);
    Builder::new(
        NOISE_PAIRING_PARAMS
            .parse()
            .map_err(|e| format!("invalid noise params: {e}"))?,
    )
    .local_private_key(identity.noise_static_secret())
    .map_err(|e| format!("noise local key error: {e}"))?
    .psk(3, psk)
    .map_err(|e| format!("noise psk error: {e}"))?
    .prologue(&prologue)
    .map_err(|e| format!("noise prologue error: {e}"))?
    .build_responder()
    .map_err(|e| format!("failed to build pairing responder: {e}"))
}

fn pairing_prologue(nonce: &[u8; 16], inviter_device_id: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity(64);
    out.extend_from_slice(b"ora-pair-v1\0");
    out.extend_from_slice(nonce);
    out.extend_from_slice(inviter_device_id.as_bytes());
    out
}

pub fn build_sync_initiator(
    identity: &LocalSyncIdentity,
    peer_noise_pubkey: &[u8; 32],
) -> Result<HandshakeState, String> {
    Builder::new(
        NOISE_SYNC_PARAMS
            .parse()
            .map_err(|e| format!("invalid sync noise params: {e}"))?,
    )
    .local_private_key(identity.noise_static_secret())
    .map_err(|e| format!("noise local key error: {e}"))?
    .remote_public_key(peer_noise_pubkey)
    .map_err(|e| format!("noise remote key error: {e}"))?
    .prologue(b"ora-sync-v1\0")
    .map_err(|e| format!("noise prologue error: {e}"))?
    .build_initiator()
    .map_err(|e| format!("failed to build sync initiator: {e}"))
}

pub fn build_sync_responder(identity: &LocalSyncIdentity) -> Result<HandshakeState, String> {
    Builder::new(
        NOISE_SYNC_PARAMS
            .parse()
            .map_err(|e| format!("invalid sync noise params: {e}"))?,
    )
    .local_private_key(identity.noise_static_secret())
    .map_err(|e| format!("noise local key error: {e}"))?
    .prologue(b"ora-sync-v1\0")
    .map_err(|e| format!("noise prologue error: {e}"))?
    .build_responder()
    .map_err(|e| format!("failed to build sync responder: {e}"))
}

/// Returns true strictly for private RFC 1918 / RFC 6598 LAN or IPv6 ULA / link-local addresses.
pub fn is_private_lan_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_private_lan_v4(v4),
        IpAddr::V6(v6) => is_private_lan_v6(v6),
    }
}

fn is_private_lan_v4(ip: Ipv4Addr) -> bool {
    ip.is_private() || ip.is_link_local()
}

fn is_private_lan_v6(ip: Ipv6Addr) -> bool {
    let seg0 = ip.segments()[0];
    // Unique Local Addresses (fc00::/7) or link-local (fe80::/10)
    (seg0 & 0xfe00) == 0xfc00 || (seg0 & 0xffc0) == 0xfe80
}

pub fn is_allowed_sync_ip(ip: IpAddr, allow_loopback: bool) -> bool {
    if ip.is_unspecified() || ip.is_multicast() {
        return false;
    }
    if ip.is_loopback() {
        return allow_loopback;
    }
    is_private_lan_ip(ip)
}

/// Validates and parses peer endpoints (`ip:port`), rejecting public IPs in normal LAN mode.
pub fn parse_and_validate_endpoints(
    raw_endpoints: &[String],
    allow_loopback: bool,
) -> Result<Vec<SocketAddr>, String> {
    let mut parsed = Vec::new();
    for raw in raw_endpoints
        .iter()
        .take(crate::domain::sync::MAX_SYNC_ENDPOINTS)
    {
        let trimmed = raw.trim();
        let addr: SocketAddr = trimmed
            .parse()
            .map_err(|_| format!("invalid endpoint address '{trimmed}'"))?;
        if addr.port() == 0 {
            return Err("endpoint port cannot be 0".to_owned());
        }
        if !is_allowed_sync_ip(addr.ip(), allow_loopback) {
            return Err(format!(
                "endpoint '{}' rejected: only private LAN addresses{} are permitted",
                addr.ip(),
                if allow_loopback { " or loopback" } else { "" }
            ));
        }
        if !parsed.contains(&addr) {
            parsed.push(addr);
        }
    }
    if parsed.is_empty() {
        return Err("no valid local network endpoints provided".to_owned());
    }
    Ok(parsed)
}

/// Enumerates non-loopback private LAN IP addresses on host network interfaces via `if-addrs`.
pub fn enumerate_private_lan_ips() -> Vec<IpAddr> {
    let mut ips = Vec::new();
    if let Ok(ifaces) = if_addrs::get_if_addrs() {
        for iface in ifaces {
            let ip = iface.ip();
            if is_private_lan_ip(ip) && !ips.contains(&ip) {
                ips.push(ip);
            }
        }
    }
    // Prefer IPv4 addresses ahead of IPv6 link-local/ULA for reliable cross-OS dial order.
    ips.sort_by_key(|ip| match ip {
        IpAddr::V4(v4) if v4.is_private() => 0u8,
        IpAddr::V4(_) => 1u8,
        IpAddr::V6(_) => 2u8,
    });
    ips
}

pub fn connect_first_reachable(
    addrs: &[SocketAddr],
    timeout: Duration,
) -> Result<(TcpStream, SocketAddr), String> {
    let mut last_err = "no reachable endpoint".to_owned();
    for &addr in addrs {
        match TcpStream::connect_timeout(&addr, timeout) {
            Ok(stream) => return Ok((stream, addr)),
            Err(err) => last_err = format!("failed connecting to {addr}: {}", err.kind()),
        }
    }
    Err(last_err)
}

fn write_len_prefixed(buf: &mut Vec<u8>, slice: &[u8]) {
    let len = u32::try_from(slice.len()).unwrap_or(u32::MAX);
    buf.extend_from_slice(&len.to_be_bytes());
    buf.extend_from_slice(slice);
}

fn write_opt_str(buf: &mut Vec<u8>, opt: Option<&str>) {
    match opt {
        Some(s) => {
            buf.push(0x01);
            write_len_prefixed(buf, s.as_bytes());
        }
        None => buf.push(0x00),
    }
}

fn write_opt_i64(buf: &mut Vec<u8>, opt: Option<i64>) {
    match opt {
        Some(v) => {
            buf.push(0x01);
            buf.extend_from_slice(&v.to_be_bytes());
        }
        None => buf.push(0x00),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::{DueConfidence, PromiseOwner, PromiseStatus, SourceType};
    use uuid::Uuid;

    #[test]
    fn ed25519_signed_change_verifies_and_detects_tampering() {
        let secret = DeviceIdentitySecret::generate().unwrap();
        let identity = LocalSyncIdentity::from_secret(&secret, "Laptop A").unwrap();
        let entity_id = Uuid::now_v7().hyphenated().to_string();
        let change_id = Uuid::now_v7().hyphenated().to_string();
        let mut vv = VersionVector::new();
        vv.advance_to(&identity.device_id, 1).unwrap();

        let payload = PromiseSyncPayload {
            id: entity_id.clone(),
            action_text: "Send tax summary".to_owned(),
            counterparty: Some("Meera".to_owned()),
            owner: PromiseOwner::Me,
            raw_input: "I will send tax summary".to_owned(),
            source_type: SourceType::Manual,
            source_ref: None,
            due_at_ms: Some(1_765_000_000_000),
            due_has_time: true,
            due_timezone: "Asia/Kolkata".to_owned(),
            due_confidence: DueConfidence::Exact,
            status: PromiseStatus::Open,
            created_at_ms: 1_764_900_000_000,
            updated_at_ms: 1_764_900_000_000,
            completed_at_ms: None,
            import_fingerprint: None,
        };

        let signed = identity
            .sign_sync_change(
                &change_id,
                &entity_id,
                1,
                SyncOpType::Upsert,
                &vv,
                Some(&payload),
                1_764_900_000_000,
            )
            .unwrap();

        verify_signed_change(&signed, Some(&identity.signing_public_key)).unwrap();

        let mut tampered_payload = signed.clone();
        tampered_payload.payload.as_mut().unwrap().action_text = "Tampered action".to_owned();
        assert!(verify_signed_change(&tampered_payload, None).is_err());

        let mut wrong_origin_key = signed.clone();
        let other = DeviceIdentitySecret::generate().unwrap();
        let other_id = LocalSyncIdentity::from_secret(&other, "Attacker").unwrap();
        assert!(
            verify_signed_change(&wrong_origin_key, Some(&other_id.signing_public_key)).is_err()
        );
        wrong_origin_key.signature[0] ^= 0xff;
        assert!(verify_signed_change(&wrong_origin_key, None).is_err());
    }

    #[test]
    fn noise_xxpsk3_rejects_wrong_psk_and_derives_matching_sas_when_valid() {
        let sec_a = DeviceIdentitySecret::generate().unwrap();
        let sec_b = DeviceIdentitySecret::generate().unwrap();
        let id_a = LocalSyncIdentity::from_secret(&sec_a, "Device A").unwrap();
        let id_b = LocalSyncIdentity::from_secret(&sec_b, "Device B").unwrap();

        let mut psk = [0u8; 32];
        getrandom::fill(&mut psk).unwrap();
        let mut wrong_psk = psk;
        wrong_psk[0] ^= 0x01;
        let nonce = [0x42u8; 16];

        // Valid PSK succeeds and yields identical handshake hash + SAS on both sides.
        let mut init = build_pairing_initiator(&id_b, &psk, &nonce, &id_a.device_id).unwrap();
        let mut resp = build_pairing_responder(&id_a, &psk, &nonce, &id_a.device_id).unwrap();

        let mut buf1 = [0u8; 2048];
        let mut out1 = [0u8; 2048];
        let n1 = init.write_message(b"", &mut buf1).unwrap();
        let _ = resp.read_message(&buf1[..n1], &mut out1).unwrap();

        let n2 = resp.write_message(b"proof_a", &mut buf1).unwrap();
        let r2 = init.read_message(&buf1[..n2], &mut out1).unwrap();
        assert_eq!(&out1[..r2], b"proof_a");
        assert!(constant_time_eq_bytes(
            init.get_remote_static().unwrap(),
            &id_a.noise_public_key
        ));

        let n3 = init.write_message(b"proof_b", &mut buf1).unwrap();
        let r3 = resp.read_message(&buf1[..n3], &mut out1).unwrap();
        assert_eq!(&out1[..r3], b"proof_b");

        let sas_init = derive_sas_code(
            init.get_handshake_hash(),
            &id_a.noise_public_key,
            &id_b.noise_public_key,
        );
        let sas_resp = derive_sas_code(
            resp.get_handshake_hash(),
            &id_a.noise_public_key,
            &id_b.noise_public_key,
        );
        assert_eq!(sas_init, sas_resp);

        // Wrong PSK fails cleanly on msg 3 decryption!
        let mut init_bad =
            build_pairing_initiator(&id_b, &wrong_psk, &nonce, &id_a.device_id).unwrap();
        let mut resp_ok = build_pairing_responder(&id_a, &psk, &nonce, &id_a.device_id).unwrap();
        let n1 = init_bad.write_message(b"", &mut buf1).unwrap();
        resp_ok.read_message(&buf1[..n1], &mut out1).unwrap();
        let n2 = resp_ok.write_message(b"proof_a", &mut buf1).unwrap();
        init_bad.read_message(&buf1[..n2], &mut out1).unwrap();
        let n3 = init_bad.write_message(b"proof_b", &mut buf1).unwrap();
        assert!(resp_ok.read_message(&buf1[..n3], &mut out1).is_err());
    }

    #[test]
    fn rejects_public_ips_for_normal_lan_and_generates_qr_matrix() {
        assert!(parse_and_validate_endpoints(&["8.8.8.8:42000".to_owned()], false).is_err());
        assert!(parse_and_validate_endpoints(&["0.0.0.0:42000".to_owned()], true).is_err());
        assert!(parse_and_validate_endpoints(&["127.0.0.1:42000".to_owned()], false).is_err());
        assert!(parse_and_validate_endpoints(&["127.0.0.1:42000".to_owned()], true).is_ok());
        assert!(parse_and_validate_endpoints(&["192.168.1.44:42000".to_owned()], false).is_ok());

        let qr = generate_qr_matrix("ora-pair:v1:sample-payload").unwrap();
        assert!(qr.width >= 21);
        assert_eq!(qr.modules.len(), qr.width * qr.width);
    }
}
