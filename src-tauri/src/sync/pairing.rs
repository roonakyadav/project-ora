use std::fmt;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use uuid::Uuid;
use zeroize::{Zeroize, Zeroizing};

use crate::domain::sync::{MAX_SYNC_ENDPOINTS, normalize_device_name, parse_uuid_canonical};
use crate::domain::{
    PairingRole, PairingSessionPhase, PairingSessionView, SyncDeviceInfo, now_unix_ms,
};
use crate::services::PromiseService;
use crate::sync::crypto::{
    LocalSyncIdentity, b64url_decode, b64url_decode_16, b64url_decode_32, b64url_encode,
    build_pairing_initiator, build_pairing_responder, compute_identity_fingerprint,
    connect_first_reachable, constant_time_eq_bytes, derive_sas_code, enumerate_private_lan_ips,
    generate_qr_matrix, is_allowed_sync_ip, noise_handshake_read, noise_handshake_write,
    noise_transport_read, noise_transport_try_read, noise_transport_write, verify_pair_proof,
};
use crate::sync::protocol::{
    PairApprovalMsg, PairIdentityProofMsg, PairReadyMsg, SYNC_WIRE_PROTOCOL_VERSION,
    decode_wire_json, encode_wire_json,
};

pub const PAIRING_PREFIX: &str = "ora-pair:v1:";
pub const MAX_PAIRING_STRING_LEN: usize = 2048;
pub const DEFAULT_PAIRING_TTL_MS: i64 = 300_000;
const MAX_PAIR_ATTEMPTS: u32 = 3;
const SOCKET_IO_TIMEOUT: Duration = Duration::from_secs(10);
const APPROVAL_POLL_INTERVAL: Duration = Duration::from_millis(120);

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawInvitationPayload {
    v: u16,
    device_id: String,
    device_name: String,
    noise_pub: String,
    signing_pub: String,
    pair_port: u16,
    sync_port: u16,
    ips: Vec<String>,
    nonce: String,
    psk: String,
    exp_ms: i64,
}

/// Validated, secret-zeroizing representation of a parsed `ora-pair:v1:...` invitation.
#[derive(Clone)]
pub struct ParsedPairingInvitation {
    pub version: u16,
    pub device_id: String,
    pub device_name: String,
    pub noise_pub: [u8; 32],
    pub signing_pub: [u8; 32],
    pub pair_port: u16,
    pub sync_port: u16,
    pub ips: Vec<IpAddr>,
    pub nonce: [u8; 16],
    pub nonce_b64: String,
    pub psk: Zeroizing<[u8; 32]>,
    pub exp_ms: i64,
}

impl fmt::Debug for ParsedPairingInvitation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ParsedPairingInvitation")
            .field("version", &self.version)
            .field("device_id", &self.device_id)
            .field("device_name", &self.device_name)
            .field("pair_port", &self.pair_port)
            .field("sync_port", &self.sync_port)
            .field("ips", &self.ips)
            .field("exp_ms", &self.exp_ms)
            .field("psk", &"[REDACTED]")
            .field("nonce", &"[REDACTED]")
            .finish()
    }
}

pub fn encode_pairing_invitation(
    identity: &LocalSyncIdentity,
    pair_port: u16,
    sync_port: u16,
    ips: &[IpAddr],
    nonce: &[u8; 16],
    psk: &[u8; 32],
    exp_ms: i64,
) -> Result<String, String> {
    if ips.is_empty() || ips.len() > MAX_SYNC_ENDPOINTS {
        return Err("cannot create pairing invitation without reachable LAN addresses".to_owned());
    }
    let payload = RawInvitationPayload {
        v: 1,
        device_id: identity.device_id.clone(),
        device_name: identity.device_name.clone(),
        noise_pub: b64url_encode(&identity.noise_public_key),
        signing_pub: b64url_encode(&identity.signing_public_key),
        pair_port,
        sync_port,
        ips: ips.iter().map(|ip| ip.to_string()).collect(),
        nonce: b64url_encode(nonce),
        psk: b64url_encode(psk),
        exp_ms,
    };
    let mut json_bytes =
        serde_json::to_vec(&payload).map_err(|e| format!("failed serializing invitation: {e}"))?;
    let mut b64 = b64url_encode(&json_bytes);
    json_bytes.zeroize();
    let out = format!("{PAIRING_PREFIX}{b64}");
    b64.zeroize();
    if out.len() > MAX_PAIRING_STRING_LEN {
        return Err("pairing invitation exceeds QR length ceiling".to_owned());
    }
    Ok(out)
}

pub fn parse_pairing_invitation(
    raw_input: &str,
    now_ms: i64,
    allow_loopback: bool,
    local_device_id: Option<&str>,
) -> Result<ParsedPairingInvitation, String> {
    let trimmed = raw_input.trim();
    if trimmed.is_empty() {
        return Err("Pairing invitation cannot be empty.".to_owned());
    }
    if trimmed.len() > MAX_PAIRING_STRING_LEN {
        return Err("Pairing invitation exceeds maximum allowed length.".to_owned());
    }
    let encoded = trimmed
        .strip_prefix(PAIRING_PREFIX)
        .ok_or_else(|| "Unsupported or malformed pairing invitation prefix.".to_owned())?;
    let raw_bytes = Zeroizing::new(b64url_decode(encoded)?);
    let mut payload: RawInvitationPayload = serde_json::from_slice(&raw_bytes)
        .map_err(|_| "Malformed pairing invitation payload.".to_owned())?;

    if payload.v != 1 {
        payload.psk.zeroize();
        return Err(format!(
            "Unsupported pairing invitation version v{}.",
            payload.v
        ));
    }

    let device_id = parse_uuid_canonical(&payload.device_id, "invitation.device_id")?;
    if local_device_id.is_some_and(|local| local == device_id) {
        payload.psk.zeroize();
        return Err("Cannot pair a device with itself.".to_owned());
    }
    let device_name = normalize_device_name(&payload.device_name)?;
    let noise_pub = b64url_decode_32(&payload.noise_pub, "noise_pub")?;
    let signing_pub = b64url_decode_32(&payload.signing_pub, "signing_pub")?;
    if payload.pair_port == 0 || payload.sync_port == 0 {
        payload.psk.zeroize();
        return Err("Invitation contains invalid zero port.".to_owned());
    }
    if payload.ips.is_empty() || payload.ips.len() > MAX_SYNC_ENDPOINTS {
        payload.psk.zeroize();
        return Err("Invitation must include at least one valid address.".to_owned());
    }

    let mut ips = Vec::with_capacity(payload.ips.len());
    for ip_str in &payload.ips {
        let ip: IpAddr = ip_str
            .trim()
            .parse()
            .map_err(|_| "Invitation contains malformed IP address.".to_owned())?;
        if !is_allowed_sync_ip(ip, allow_loopback) {
            payload.psk.zeroize();
            return Err("Invitation contains a disallowed public or invalid address.".to_owned());
        }
        if !ips.contains(&ip) {
            ips.push(ip);
        }
    }

    let nonce = b64url_decode_16(&payload.nonce, "nonce")?;
    let nonce_b64 = b64url_encode(&nonce);
    let psk = Zeroizing::new(b64url_decode_32(&payload.psk, "psk")?);
    payload.psk.zeroize();

    if payload.exp_ms <= now_ms {
        return Err(
            "This pairing invitation has expired. Generate a fresh invitation on the other device."
                .to_owned(),
        );
    }

    Ok(ParsedPairingInvitation {
        version: payload.v,
        device_id,
        device_name,
        noise_pub,
        signing_pub,
        pair_port: payload.pair_port,
        sync_port: payload.sync_port,
        ips,
        nonce,
        nonce_b64,
        psk,
        exp_ms: payload.exp_ms,
    })
}

struct SessionRuntime {
    view: PairingSessionView,
    decision: Option<bool>,
    cancelled: bool,
    listen_port: Option<u16>,
    notify_handle: Arc<(Mutex<()>, Condvar)>,
    worker: Option<JoinHandle<()>>,
}

#[derive(Clone)]
pub struct PairingCoordinator {
    active: Arc<Mutex<Option<SessionRuntime>>>,
}

impl Default for PairingCoordinator {
    fn default() -> Self {
        Self::new()
    }
}

impl PairingCoordinator {
    pub fn new() -> Self {
        Self {
            active: Arc::new(Mutex::new(None)),
        }
    }

    pub fn current_view(&self) -> Option<PairingSessionView> {
        let mut guard = self
            .active
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let session = guard.as_mut()?;
        if matches!(
            session.view.phase,
            PairingSessionPhase::Listening
                | PairingSessionPhase::Connecting
                | PairingSessionPhase::AwaitingApproval
        ) && now_unix_ms() >= session.view.expires_at_ms
        {
            session.view.phase = PairingSessionPhase::Expired;
            session.view.invitation_text = None;
            session.view.qr = None;
            session.view.error_message =
                Some("Pairing session expired after 5 minutes.".to_owned());
            wake_listener(session.listen_port);
        }
        Some(session.view.clone())
    }

    pub fn start_pairing(
        &self,
        promises: PromiseService,
        local_sync_port: u16,
        bind_ip: IpAddr,
        allow_loopback: bool,
        ttl_ms: Option<i64>,
        on_state_change: Arc<dyn Fn() + Send + Sync>,
    ) -> Result<PairingSessionView, String> {
        let identity = promises.local_identity_cached().ok_or_else(|| {
            "Encrypted vault or device sync identity is locked; cannot start pairing.".to_owned()
        })?;
        if local_sync_port == 0 {
            return Err("Sync listener port is unavailable.".to_owned());
        }

        self.cancel_or_clear(false);

        let listener = TcpListener::bind(SocketAddr::new(bind_ip, 0))
            .map_err(|e| format!("Failed binding pairing listener: {}", e.kind()))?;
        let pair_port = listener
            .local_addr()
            .map_err(|e| format!("Failed inspecting pairing listener address: {}", e.kind()))?
            .port();

        let mut advertised_ips = if bind_ip.is_loopback() {
            vec![bind_ip]
        } else {
            enumerate_private_lan_ips()
        };
        if advertised_ips.is_empty() && allow_loopback {
            advertised_ips.push(IpAddr::V4(Ipv4Addr::LOCALHOST));
        }
        if advertised_ips.is_empty() {
            return Err(
                "No private LAN IPv4/IPv6 network interface detected for pairing.".to_owned(),
            );
        }

        let mut nonce = [0u8; 16];
        getrandom::fill(&mut nonce)
            .map_err(|_| "OS CSPRNG unavailable for pairing nonce.".to_owned())?;
        let mut psk = Zeroizing::new([0u8; 32]);
        getrandom::fill(psk.as_mut())
            .map_err(|_| "OS CSPRNG unavailable for pairing secret.".to_owned())?;

        let now = now_unix_ms();
        let ttl = ttl_ms.unwrap_or(DEFAULT_PAIRING_TTL_MS).max(5_000);
        let expires_at_ms = now.saturating_add(ttl);

        let invitation_text = encode_pairing_invitation(
            &identity,
            pair_port,
            local_sync_port,
            &advertised_ips,
            &nonce,
            &psk,
            expires_at_ms,
        )?;
        let qr = generate_qr_matrix(&invitation_text)?;

        let session_id = Uuid::new_v4().hyphenated().to_string();
        let view = PairingSessionView {
            session_id: session_id.clone(),
            role: PairingRole::Inviter,
            phase: PairingSessionPhase::Listening,
            invitation_text: Some(invitation_text),
            qr: Some(qr),
            expires_at_ms,
            sas_code: None,
            peer_device_id: None,
            peer_device_name: None,
            peer_fingerprint: None,
            local_approved: false,
            peer_approved: false,
            error_message: None,
        };

        let notify_handle = Arc::new((Mutex::new(()), Condvar::new()));
        let active_ref = Arc::clone(&self.active);
        let notify_clone = Arc::clone(&notify_handle);
        let session_id_for_thread = session_id.clone();
        let on_change_for_thread = Arc::clone(&on_state_change);

        let worker = thread::Builder::new()
            .name("ora-pair-inviter".to_owned())
            .spawn(move || {
                run_inviter_worker(
                    active_ref,
                    notify_clone,
                    promises,
                    identity,
                    local_sync_port,
                    listener,
                    session_id_for_thread,
                    nonce,
                    psk,
                    expires_at_ms,
                    allow_loopback,
                    on_change_for_thread,
                );
            })
            .map_err(|e| format!("Failed spawning pairing listener thread: {e}"))?;

        let runtime = SessionRuntime {
            view: view.clone(),
            decision: None,
            cancelled: false,
            listen_port: Some(pair_port),
            notify_handle,
            worker: Some(worker),
        };
        *self
            .active
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(runtime);

        on_state_change();
        Ok(view)
    }

    pub fn join_pairing(
        &self,
        promises: PromiseService,
        raw_invitation: String,
        local_sync_port: u16,
        allow_loopback: bool,
        on_state_change: Arc<dyn Fn() + Send + Sync>,
    ) -> Result<PairingSessionView, String> {
        let identity = promises.local_identity_cached().ok_or_else(|| {
            "Encrypted vault or device sync identity is locked; cannot join pairing.".to_owned()
        })?;
        if local_sync_port == 0 {
            return Err("Sync listener port is unavailable.".to_owned());
        }

        let inv = parse_pairing_invitation(
            &raw_invitation,
            now_unix_ms(),
            allow_loopback,
            Some(&identity.device_id),
        )?;

        if promises
            .is_pairing_nonce_used_blocking(&inv.nonce_b64)
            .map_err(|e| e.to_user_message())?
        {
            return Err(
                "This pairing invitation has already been used and cannot be replayed.".to_owned(),
            );
        }

        self.cancel_or_clear(false);

        let session_id = Uuid::new_v4().hyphenated().to_string();
        let inviter_fp =
            compute_identity_fingerprint(&inv.device_id, &inv.noise_pub, &inv.signing_pub);
        let view = PairingSessionView {
            session_id: session_id.clone(),
            role: PairingRole::Joiner,
            phase: PairingSessionPhase::Connecting,
            invitation_text: None,
            qr: None,
            expires_at_ms: inv.exp_ms,
            sas_code: None,
            peer_device_id: Some(inv.device_id.clone()),
            peer_device_name: Some(inv.device_name.clone()),
            peer_fingerprint: Some(inviter_fp),
            local_approved: false,
            peer_approved: false,
            error_message: None,
        };

        let notify_handle = Arc::new((Mutex::new(()), Condvar::new()));
        let active_ref = Arc::clone(&self.active);
        let notify_clone = Arc::clone(&notify_handle);
        let session_id_for_thread = session_id.clone();
        let on_change_for_thread = Arc::clone(&on_state_change);

        let worker = thread::Builder::new()
            .name("ora-pair-joiner".to_owned())
            .spawn(move || {
                run_joiner_worker(
                    active_ref,
                    notify_clone,
                    promises,
                    identity,
                    local_sync_port,
                    inv,
                    session_id_for_thread,
                    allow_loopback,
                    on_change_for_thread,
                );
            })
            .map_err(|e| format!("Failed spawning pairing join thread: {e}"))?;

        let runtime = SessionRuntime {
            view: view.clone(),
            decision: None,
            cancelled: false,
            listen_port: None,
            notify_handle,
            worker: Some(worker),
        };
        *self
            .active
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(runtime);

        on_state_change();
        Ok(view)
    }

    pub fn approve_pairing(
        &self,
        session_id: &str,
        on_state_change: &Arc<dyn Fn() + Send + Sync>,
    ) -> Result<PairingSessionView, String> {
        let view = {
            let mut guard = self
                .active
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let rt = guard
                .as_mut()
                .ok_or_else(|| "No active pairing session.".to_owned())?;
            if rt.view.session_id != session_id.trim() {
                return Err("Pairing session ID does not match active session.".to_owned());
            }
            if rt.view.phase != PairingSessionPhase::AwaitingApproval {
                return Err(format!(
                    "Cannot approve pairing session in '{}' state.",
                    serde_json::to_string(&rt.view.phase).unwrap_or_default()
                ));
            }
            if now_unix_ms() >= rt.view.expires_at_ms {
                rt.view.phase = PairingSessionPhase::Expired;
                rt.view.error_message = Some("Pairing session expired before approval.".to_owned());
                return Err("Pairing session has expired.".to_owned());
            }
            rt.decision = Some(true);
            rt.view.local_approved = true;
            rt.notify_handle.1.notify_all();
            rt.view.clone()
        };
        on_state_change();
        Ok(view)
    }

    pub fn reject_pairing(
        &self,
        session_id: &str,
        on_state_change: &Arc<dyn Fn() + Send + Sync>,
    ) -> Result<PairingSessionView, String> {
        let view = {
            let mut guard = self
                .active
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let rt = guard
                .as_mut()
                .ok_or_else(|| "No active pairing session.".to_owned())?;
            if rt.view.session_id != session_id.trim() {
                return Err("Pairing session ID does not match active session.".to_owned());
            }
            rt.decision = Some(false);
            rt.view.local_approved = false;
            rt.view.phase = PairingSessionPhase::Rejected;
            rt.view.invitation_text = None;
            rt.view.qr = None;
            rt.notify_handle.1.notify_all();
            wake_listener(rt.listen_port);
            rt.view.clone()
        };
        on_state_change();
        Ok(view)
    }

    pub fn cancel_pairing(
        &self,
        on_state_change: &Arc<dyn Fn() + Send + Sync>,
    ) -> Result<(), String> {
        self.cancel_or_clear(true);
        on_state_change();
        Ok(())
    }

    fn cancel_or_clear(&self, join_worker: bool) {
        let old = {
            let mut guard = self
                .active
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(rt) = guard.as_mut() {
                rt.cancelled = true;
                rt.decision = Some(false);
                if matches!(
                    rt.view.phase,
                    PairingSessionPhase::Listening
                        | PairingSessionPhase::Connecting
                        | PairingSessionPhase::AwaitingApproval
                ) {
                    rt.view.phase = PairingSessionPhase::Cancelled;
                    rt.view.invitation_text = None;
                    rt.view.qr = None;
                }
                rt.notify_handle.1.notify_all();
                wake_listener(rt.listen_port);
            }
            if join_worker {
                guard.take().and_then(|mut rt| rt.worker.take())
            } else {
                guard.as_mut().and_then(|rt| rt.worker.take())
            }
        };
        if let Some(handle) = old {
            let _ = handle.join();
        }
    }

    pub fn shutdown(&self) {
        self.cancel_or_clear(true);
    }
}

fn wake_listener(port: Option<u16>) {
    if let Some(port) = port {
        let addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port);
        let _ = TcpStream::connect_timeout(&addr, Duration::from_millis(200));
    }
}

fn is_session_cancelled_or_expired(
    active: &Arc<Mutex<Option<SessionRuntime>>>,
    session_id: &str,
    expires_at_ms: i64,
) -> bool {
    if now_unix_ms() >= expires_at_ms {
        return true;
    }
    let guard = active
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    match guard.as_ref() {
        Some(rt) => rt.view.session_id != session_id || rt.cancelled,
        None => true,
    }
}

fn update_session_view<F>(
    active: &Arc<Mutex<Option<SessionRuntime>>>,
    session_id: &str,
    on_change: &Arc<dyn Fn() + Send + Sync>,
    f: F,
) where
    F: FnOnce(&mut PairingSessionView),
{
    let mut updated = false;
    {
        let mut guard = active
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(rt) = guard.as_mut()
            && rt.view.session_id == session_id
        {
            f(&mut rt.view);
            updated = true;
        }
    }
    if updated {
        on_change();
    }
}

#[allow(clippy::too_many_arguments)]
fn run_inviter_worker(
    active: Arc<Mutex<Option<SessionRuntime>>>,
    notify_handle: Arc<(Mutex<()>, Condvar)>,
    promises: PromiseService,
    identity: LocalSyncIdentity,
    local_sync_port: u16,
    listener: TcpListener,
    session_id: String,
    nonce: [u8; 16],
    psk: Zeroizing<[u8; 32]>,
    expires_at_ms: i64,
    allow_loopback: bool,
    on_state_change: Arc<dyn Fn() + Send + Sync>,
) {
    let pair_port = listener.local_addr().map(|a| a.port()).ok();
    let timer_stop = Arc::new(AtomicBool::new(false));
    let timer_stop_clone = Arc::clone(&timer_stop);
    let timer_notify = Arc::clone(&notify_handle);
    let timer_thread = thread::Builder::new()
        .name("ora-pair-expiry".to_owned())
        .spawn(move || {
            loop {
                if timer_stop_clone.load(Ordering::Acquire) {
                    return;
                }
                let remaining = expires_at_ms - now_unix_ms();
                if remaining <= 0 {
                    wake_listener(pair_port);
                    return;
                }
                let (lock, cvar) = &*timer_notify;
                let g = lock
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let _ = cvar.wait_timeout(g, Duration::from_millis(remaining as u64));
            }
        })
        .ok();

    let mut bad_attempts: u32 = 0;

    loop {
        if is_session_cancelled_or_expired(&active, &session_id, expires_at_ms) {
            if now_unix_ms() >= expires_at_ms {
                update_session_view(&active, &session_id, &on_state_change, |v| {
                    if !matches!(
                        v.phase,
                        PairingSessionPhase::Approved
                            | PairingSessionPhase::Rejected
                            | PairingSessionPhase::Cancelled
                    ) {
                        v.phase = PairingSessionPhase::Expired;
                        v.invitation_text = None;
                        v.qr = None;
                        v.error_message =
                            Some("Pairing invitation expired after 5 minutes.".to_owned());
                    }
                });
            }
            break;
        }

        let Ok((mut stream, peer_addr)) = listener.accept() else {
            continue;
        };

        if is_session_cancelled_or_expired(&active, &session_id, expires_at_ms) {
            break;
        }

        if !is_allowed_sync_ip(peer_addr.ip(), allow_loopback) {
            bad_attempts += 1;
            if bad_attempts >= MAX_PAIR_ATTEMPTS {
                update_session_view(&active, &session_id, &on_state_change, |v| {
                    v.phase = PairingSessionPhase::Failed;
                    v.invitation_text = None;
                    v.qr = None;
                    v.error_message =
                        Some("Pairing rejected disallowed non-local peer address.".to_owned());
                });
                break;
            }
            continue;
        }

        let _ = stream.set_read_timeout(Some(SOCKET_IO_TIMEOUT));
        let _ = stream.set_write_timeout(Some(SOCKET_IO_TIMEOUT));

        match handle_inviter_connection(
            &active,
            &promises,
            &identity,
            local_sync_port,
            &session_id,
            &nonce,
            &psk,
            expires_at_ms,
            &mut stream,
            peer_addr.ip(),
            &on_state_change,
        ) {
            Ok(Some(saved_peer)) => {
                let _ = saved_peer;
                break;
            }
            Ok(None) => {
                // Handshake completed cleanly then rejected/cancelled/expired during SAS confirmation.
                break;
            }
            Err(err_msg) => {
                drop(stream);
                bad_attempts += 1;
                if bad_attempts >= MAX_PAIR_ATTEMPTS {
                    update_session_view(&active, &session_id, &on_state_change, |v| {
                        v.phase = PairingSessionPhase::Failed;
                        v.invitation_text = None;
                        v.qr = None;
                        v.error_message = Some(format!(
                            "Pairing stopped after {MAX_PAIR_ATTEMPTS} failed authentication attempts ({err_msg})."
                        ));
                    });
                    break;
                }
            }
        }
    }

    timer_stop.store(true, Ordering::Release);
    notify_handle.1.notify_all();
    if let Some(handle) = timer_thread {
        let _ = handle.join();
    }
}

#[allow(clippy::too_many_arguments)]
fn handle_inviter_connection(
    active: &Arc<Mutex<Option<SessionRuntime>>>,
    promises: &PromiseService,
    identity: &LocalSyncIdentity,
    local_sync_port: u16,
    session_id: &str,
    nonce: &[u8; 16],
    psk: &[u8; 32],
    expires_at_ms: i64,
    stream: &mut TcpStream,
    peer_ip: IpAddr,
    on_state_change: &Arc<dyn Fn() + Send + Sync>,
) -> Result<Option<SyncDeviceInfo>, String> {
    let mut hs = build_pairing_responder(identity, psk, nonce, &identity.device_id)?;

    // Msg 1: <- e (initiator)
    let _msg1 = noise_handshake_read(&mut hs, stream)?;

    // Msg 2: -> e, ee, s, es (responder) carrying encrypted identity attestation
    let my_proof = PairIdentityProofMsg {
        protocol_version: SYNC_WIRE_PROTOCOL_VERSION,
        device_id: identity.device_id.clone(),
        device_name: identity.device_name.clone(),
        signing_pubkey: identity.signing_public_key.to_vec(),
        sync_port: local_sync_port,
        proof_sig: identity.sign_pair_proof(b"inviter", nonce, local_sync_port),
    };
    let my_proof_bytes = encode_wire_json(&my_proof)?;
    noise_handshake_write(&mut hs, stream, &my_proof_bytes)?;

    // Msg 3: <- s, se (initiator + PSK mix) carrying peer identity attestation
    let peer_proof_bytes = noise_handshake_read(&mut hs, stream)?;
    let peer_proof: PairIdentityProofMsg = decode_wire_json(&peer_proof_bytes)?;
    if peer_proof.protocol_version != SYNC_WIRE_PROTOCOL_VERSION {
        return Err("unsupported pairing protocol version".to_owned());
    }
    let peer_device_id = parse_uuid_canonical(&peer_proof.device_id, "peer.device_id")?;
    if peer_device_id == identity.device_id {
        return Err("peer attempted self-device pairing".to_owned());
    }
    let peer_device_name = normalize_device_name(&peer_proof.device_name)?;
    if peer_proof.sync_port == 0 {
        return Err("peer reported invalid zero sync port".to_owned());
    }
    if peer_proof.signing_pubkey.len() != 32 {
        return Err("peer signing public key length invalid".to_owned());
    }
    let mut peer_signing_pub = [0u8; 32];
    peer_signing_pub.copy_from_slice(&peer_proof.signing_pubkey);

    let remote_static = hs
        .get_remote_static()
        .ok_or_else(|| "missing remote static Noise key after handshake".to_owned())?;
    if remote_static.len() != 32 {
        return Err("invalid remote static Noise key length".to_owned());
    }
    let mut peer_noise_pub = [0u8; 32];
    peer_noise_pub.copy_from_slice(remote_static);

    verify_pair_proof(
        b"joiner",
        nonce,
        &peer_device_id,
        &peer_noise_pub,
        &peer_signing_pub,
        peer_proof.sync_port,
        &peer_proof.proof_sig,
    )?;

    let nonce_b64 = b64url_encode(nonce);
    promises
        .consume_pairing_nonce_blocking(&nonce_b64, expires_at_ms, now_unix_ms())
        .map_err(|e| e.to_user_message())?;

    let sas = derive_sas_code(
        hs.get_handshake_hash(),
        &identity.noise_public_key,
        &peer_noise_pub,
    );
    let peer_fp = compute_identity_fingerprint(&peer_device_id, &peer_noise_pub, &peer_signing_pub);
    let mut ts = hs
        .into_transport_mode()
        .map_err(|e| format!("failed switching pairing channel to transport mode: {e}"))?;

    let ready_bytes = encode_wire_json(&PairReadyMsg {
        protocol_version: SYNC_WIRE_PROTOCOL_VERSION,
        ready: true,
    })?;
    noise_transport_write(&mut ts, stream, &ready_bytes)?;

    update_session_view(active, session_id, on_state_change, |v| {
        v.phase = PairingSessionPhase::AwaitingApproval;
        v.invitation_text = None;
        v.qr = None;
        v.sas_code = Some(sas);
        v.peer_device_id = Some(peer_device_id.clone());
        v.peer_device_name = Some(peer_device_name.clone());
        v.peer_fingerprint = Some(peer_fp.clone());
    });

    let peer_endpoints = vec![SocketAddr::new(peer_ip, peer_proof.sync_port).to_string()];
    run_mutual_approval_loop(
        active,
        promises,
        session_id,
        expires_at_ms,
        &mut ts,
        stream,
        &peer_device_id,
        &peer_device_name,
        &peer_noise_pub,
        &peer_signing_pub,
        &peer_fp,
        &peer_endpoints,
        on_state_change,
    )
}

#[allow(clippy::too_many_arguments)]
fn run_joiner_worker(
    active: Arc<Mutex<Option<SessionRuntime>>>,
    _notify_handle: Arc<(Mutex<()>, Condvar)>,
    promises: PromiseService,
    identity: LocalSyncIdentity,
    local_sync_port: u16,
    inv: ParsedPairingInvitation,
    session_id: String,
    allow_loopback: bool,
    on_state_change: Arc<dyn Fn() + Send + Sync>,
) {
    let target_addrs: Vec<SocketAddr> = inv
        .ips
        .iter()
        .map(|&ip| SocketAddr::new(ip, inv.pair_port))
        .collect();

    let (mut stream, connected_addr) =
        match connect_first_reachable(&target_addrs, Duration::from_secs(5)) {
            Ok(res) => res,
            Err(err) => {
                update_session_view(&active, &session_id, &on_state_change, |v| {
                    v.phase = PairingSessionPhase::Failed;
                    v.error_message = Some(format!(
                        "Could not reach '{}' on local network ({err}).",
                        inv.device_name
                    ));
                });
                return;
            }
        };

    if !is_allowed_sync_ip(connected_addr.ip(), allow_loopback) {
        update_session_view(&active, &session_id, &on_state_change, |v| {
            v.phase = PairingSessionPhase::Failed;
            v.error_message = Some("Peer endpoint resolved to disallowed IP address.".to_owned());
        });
        return;
    }

    let _ = stream.set_read_timeout(Some(SOCKET_IO_TIMEOUT));
    let _ = stream.set_write_timeout(Some(SOCKET_IO_TIMEOUT));

    if let Err(err) = handle_joiner_connection(
        &active,
        &promises,
        &identity,
        local_sync_port,
        &inv,
        &session_id,
        &mut stream,
        connected_addr.ip(),
        &on_state_change,
    ) {
        update_session_view(&active, &session_id, &on_state_change, |v| {
            if !matches!(
                v.phase,
                PairingSessionPhase::Cancelled
                    | PairingSessionPhase::Rejected
                    | PairingSessionPhase::Expired
                    | PairingSessionPhase::Approved
            ) {
                v.phase = PairingSessionPhase::Failed;
                v.error_message = Some(err);
            }
        });
    }
}

#[allow(clippy::too_many_arguments)]
fn handle_joiner_connection(
    active: &Arc<Mutex<Option<SessionRuntime>>>,
    promises: &PromiseService,
    identity: &LocalSyncIdentity,
    local_sync_port: u16,
    inv: &ParsedPairingInvitation,
    session_id: &str,
    stream: &mut TcpStream,
    peer_ip: IpAddr,
    on_state_change: &Arc<dyn Fn() + Send + Sync>,
) -> Result<(), String> {
    let mut hs = build_pairing_initiator(identity, &inv.psk, &inv.nonce, &inv.device_id)?;

    // Msg 1: -> e
    noise_handshake_write(&mut hs, stream, &[])?;

    // Msg 2: <- e, ee, s, es + inviter identity proof
    let inviter_proof_bytes = noise_handshake_read(&mut hs, stream)?;
    let remote_static = hs
        .get_remote_static()
        .ok_or_else(|| "Inviter omitted static Noise public key.".to_owned())?;
    if !constant_time_eq_bytes(remote_static, &inv.noise_pub) {
        return Err(
            "Security verification failed: peer Noise identity key does not match invitation."
                .to_owned(),
        );
    }

    let inviter_proof: PairIdentityProofMsg = decode_wire_json(&inviter_proof_bytes)?;
    if inviter_proof.protocol_version != SYNC_WIRE_PROTOCOL_VERSION {
        return Err("Unsupported pairing protocol version from inviter.".to_owned());
    }
    let inviter_dev_id = parse_uuid_canonical(&inviter_proof.device_id, "inviter.device_id")?;
    if inviter_dev_id != inv.device_id {
        return Err("Security verification failed: peer device ID mismatch.".to_owned());
    }
    if !constant_time_eq_bytes(&inviter_proof.signing_pubkey, &inv.signing_pub) {
        return Err("Security verification failed: peer signing key mismatch.".to_owned());
    }
    verify_pair_proof(
        b"inviter",
        &inv.nonce,
        &inv.device_id,
        &inv.noise_pub,
        &inv.signing_pub,
        inviter_proof.sync_port,
        &inviter_proof.proof_sig,
    )?;

    // Msg 3: -> s, se + joiner identity proof (sent ONLY after verifying inviter!)
    let my_proof = PairIdentityProofMsg {
        protocol_version: SYNC_WIRE_PROTOCOL_VERSION,
        device_id: identity.device_id.clone(),
        device_name: identity.device_name.clone(),
        signing_pubkey: identity.signing_public_key.to_vec(),
        sync_port: local_sync_port,
        proof_sig: identity.sign_pair_proof(b"joiner", &inv.nonce, local_sync_port),
    };
    let my_proof_bytes = encode_wire_json(&my_proof)?;
    noise_handshake_write(&mut hs, stream, &my_proof_bytes)?;

    let sas = derive_sas_code(
        hs.get_handshake_hash(),
        &inv.noise_pub,
        &identity.noise_public_key,
    );
    let inviter_fp = compute_identity_fingerprint(&inv.device_id, &inv.noise_pub, &inv.signing_pub);
    let mut ts = hs
        .into_transport_mode()
        .map_err(|e| format!("failed entering Noise transport mode: {e}"))?;

    // Confirm Responder accepted Msg 3 + PSK before entering interactive approval or consuming nonce.
    let ready_bytes = noise_transport_read(&mut ts, stream)?;
    let ready_msg: PairReadyMsg = decode_wire_json(&ready_bytes)?;
    if ready_msg.protocol_version != SYNC_WIRE_PROTOCOL_VERSION || !ready_msg.ready {
        return Err("Inviter did not confirm Noise_XXpsk3 pairing readiness.".to_owned());
    }

    promises
        .consume_pairing_nonce_blocking(&inv.nonce_b64, inv.exp_ms, now_unix_ms())
        .map_err(|e| e.to_user_message())?;

    update_session_view(active, session_id, on_state_change, |v| {
        v.phase = PairingSessionPhase::AwaitingApproval;
        v.sas_code = Some(sas);
        v.peer_device_id = Some(inv.device_id.clone());
        v.peer_device_name = Some(inv.device_name.clone());
        v.peer_fingerprint = Some(inviter_fp.clone());
    });

    let mut endpoints = vec![SocketAddr::new(peer_ip, inv.sync_port).to_string()];
    for &extra_ip in &inv.ips {
        let ep = SocketAddr::new(extra_ip, inv.sync_port).to_string();
        if !endpoints.contains(&ep) {
            endpoints.push(ep);
        }
    }

    let _ = run_mutual_approval_loop(
        active,
        promises,
        session_id,
        inv.exp_ms,
        &mut ts,
        stream,
        &inv.device_id,
        &inv.device_name,
        &inv.noise_pub,
        &inv.signing_pub,
        &inviter_fp,
        &endpoints,
        on_state_change,
    )?;
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn run_mutual_approval_loop(
    active: &Arc<Mutex<Option<SessionRuntime>>>,
    promises: &PromiseService,
    session_id: &str,
    expires_at_ms: i64,
    ts: &mut snow::TransportState,
    stream: &mut TcpStream,
    peer_device_id: &str,
    peer_device_name: &str,
    peer_noise_pub: &[u8; 32],
    peer_signing_pub: &[u8; 32],
    peer_fingerprint: &str,
    peer_endpoints: &[String],
    on_state_change: &Arc<dyn Fn() + Send + Sync>,
) -> Result<Option<SyncDeviceInfo>, String> {
    let mut local_decision_sent: Option<bool> = None;
    let mut peer_approved = false;

    loop {
        if now_unix_ms() >= expires_at_ms {
            let deny = encode_wire_json(&PairApprovalMsg {
                protocol_version: SYNC_WIRE_PROTOCOL_VERSION,
                approved: false,
            });
            if let Ok(bytes) = deny {
                let _ = noise_transport_write(ts, stream, &bytes);
            }
            update_session_view(active, session_id, on_state_change, |v| {
                v.phase = PairingSessionPhase::Expired;
                v.error_message = Some("Pairing expired before both devices approved.".to_owned());
            });
            return Ok(None);
        }

        let (cancelled, local_dec) = {
            let guard = active
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            match guard.as_ref() {
                Some(rt) if rt.view.session_id == session_id => (rt.cancelled, rt.decision),
                _ => (true, Some(false)),
            }
        };

        if cancelled {
            if local_decision_sent.is_none()
                && let Ok(bytes) = encode_wire_json(&PairApprovalMsg {
                    protocol_version: SYNC_WIRE_PROTOCOL_VERSION,
                    approved: false,
                })
            {
                let _ = noise_transport_write(ts, stream, &bytes);
            }
            update_session_view(active, session_id, on_state_change, |v| {
                v.phase = PairingSessionPhase::Cancelled;
            });
            return Ok(None);
        }

        if let Some(approved) = local_dec
            && local_decision_sent != Some(approved)
        {
            let msg_bytes = encode_wire_json(&PairApprovalMsg {
                protocol_version: SYNC_WIRE_PROTOCOL_VERSION,
                approved,
            })?;
            noise_transport_write(ts, stream, &msg_bytes)?;
            local_decision_sent = Some(approved);

            if !approved {
                update_session_view(active, session_id, on_state_change, |v| {
                    v.phase = PairingSessionPhase::Rejected;
                });
                return Ok(None);
            }
        }

        if local_decision_sent == Some(true) && peer_approved {
            let saved = promises
                .save_paired_device_blocking(
                    peer_device_id,
                    peer_device_name,
                    peer_noise_pub,
                    peer_signing_pub,
                    peer_fingerprint,
                    peer_endpoints,
                )
                .map_err(|e| e.to_user_message())?;

            update_session_view(active, session_id, on_state_change, |v| {
                v.phase = PairingSessionPhase::Approved;
                v.local_approved = true;
                v.peer_approved = true;
            });
            return Ok(Some(saved));
        }

        if !peer_approved {
            match noise_transport_try_read(ts, stream, APPROVAL_POLL_INTERVAL, SOCKET_IO_TIMEOUT)? {
                Some(plain) => {
                    let msg: PairApprovalMsg = decode_wire_json(&plain)?;
                    if msg.protocol_version != SYNC_WIRE_PROTOCOL_VERSION {
                        return Err("Unsupported protocol version in pairing approval.".to_owned());
                    }
                    if !msg.approved {
                        update_session_view(active, session_id, on_state_change, |v| {
                            v.phase = PairingSessionPhase::Rejected;
                            v.peer_approved = false;
                            v.error_message = Some(format!(
                                "'{}' rejected pairing confirmation.",
                                peer_device_name
                            ));
                        });
                        return Ok(None);
                    }
                    peer_approved = true;
                    update_session_view(active, session_id, on_state_change, |v| {
                        v.peer_approved = true;
                    });
                }
                None => continue,
            }
        } else {
            // Wait cleanly for local approval or expiry without busy-waiting.
            let notify_opt = {
                let guard = active
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                guard.as_ref().map(|rt| Arc::clone(&rt.notify_handle))
            };
            if let Some(handle) = notify_opt {
                let (lock, cvar) = &*handle;
                let g = lock
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let _ = cvar.wait_timeout(g, APPROVAL_POLL_INTERVAL);
            } else {
                thread::sleep(APPROVAL_POLL_INTERVAL);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::{DeviceIdentitySecret, StorageError};

    #[test]
    fn invitation_round_trips_redacts_secrets_and_rejects_tampering_or_expiry()
    -> Result<(), StorageError> {
        let secret = DeviceIdentitySecret::generate()?;
        let id = LocalSyncIdentity::from_secret(&secret, "Workstation")?;
        let mut nonce = [7u8; 16];
        nonce[0] = 42;
        let mut psk = [9u8; 32];
        psk[31] = 77;
        let now = 1_770_000_000_000i64;
        let exp = now + 300_000;

        let encoded = encode_pairing_invitation(
            &id,
            45_001,
            45_002,
            &[IpAddr::V4(Ipv4Addr::new(192, 168, 1, 20))],
            &nonce,
            &psk,
            exp,
        )
        .unwrap();

        assert!(encoded.starts_with(PAIRING_PREFIX));

        let parsed = parse_pairing_invitation(&encoded, now + 1_000, false, None).unwrap();
        assert_eq!(parsed.device_id, id.device_id);
        assert_eq!(parsed.pair_port, 45_001);
        assert_eq!(parsed.sync_port, 45_002);
        assert_eq!(*parsed.psk, psk);

        let dbg = format!("{parsed:?}");
        assert!(dbg.contains("[REDACTED]"));
        assert!(!dbg.contains(&b64url_encode(&psk)));

        // Self-pairing rejected
        assert!(
            parse_pairing_invitation(&encoded, now + 1_000, false, Some(&id.device_id)).is_err()
        );
        // Expired rejected
        assert!(parse_pairing_invitation(&encoded, exp + 1, false, None).is_err());

        // Public IP rejected cleanly
        let bad_public = encode_pairing_invitation(
            &id,
            45_001,
            45_002,
            &[IpAddr::V4(Ipv4Addr::new(8, 8, 8, 8))],
            &nonce,
            &psk,
            exp,
        )
        .unwrap();
        assert!(parse_pairing_invitation(&bad_public, now + 1_000, true, None).is_err());

        // Loopback gated by allow_loopback flag
        let loopback = encode_pairing_invitation(
            &id,
            45_001,
            45_002,
            &[IpAddr::V4(Ipv4Addr::LOCALHOST)],
            &nonce,
            &psk,
            exp,
        )
        .unwrap();
        assert!(parse_pairing_invitation(&loopback, now + 1_000, false, None).is_err());
        assert!(parse_pairing_invitation(&loopback, now + 1_000, true, None).is_ok());

        Ok(())
    }
}
