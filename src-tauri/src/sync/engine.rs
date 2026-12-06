use std::collections::{BTreeMap, HashMap, HashSet};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use crate::domain::{
    PairingSessionView, SyncPeerRunOutcome, SyncRunSummary, SyncStatusSnapshot, SyncTrustState,
    now_unix_ms,
};
use crate::services::PromiseService;
use crate::storage::sync_repository::{
    MAX_SYNC_BATCH_BYTES, MAX_SYNC_BATCH_CHANGES, TrustedPeerRecord,
};
use crate::sync::crypto::{
    LocalSyncIdentity, build_sync_initiator, build_sync_responder, connect_first_reachable,
    constant_time_eq_bytes, enumerate_private_lan_ips, is_allowed_sync_ip, noise_handshake_read,
    noise_handshake_write, noise_transport_read, noise_transport_write,
    parse_and_validate_endpoints,
};
use crate::sync::discovery::LanDiscovery;
use crate::sync::pairing::PairingCoordinator;
use crate::sync::protocol::{
    SYNC_WIRE_PROTOCOL_VERSION, SyncMessage, decode_wire_json, encode_wire_json,
    validate_sync_message,
};

const MAX_CONCURRENT_INBOUND: usize = 8;
const HANDSHAKE_IO_TIMEOUT: Duration = Duration::from_secs(10);
const SYNC_IO_TIMEOUT: Duration = Duration::from_secs(20);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(4);
const MAX_BATCHES_PER_TURN: u32 = 1024;
const BACKOFF_STEPS_MS: &[i64] = &[10_000, 30_000, 90_000, 300_000];

pub type SyncEventHook = Arc<dyn Fn() + Send + Sync>;

#[derive(Debug, Clone)]
pub struct SyncEngineConfig {
    pub bind_ip: IpAddr,
    pub preferred_port: u16,
    pub allow_loopback: bool,
    pub enable_mdns: bool,
}

impl Default for SyncEngineConfig {
    fn default() -> Self {
        Self {
            bind_ip: IpAddr::V4(Ipv4Addr::UNSPECIFIED),
            preferred_port: 0,
            allow_loopback: false,
            enable_mdns: true,
        }
    }
}

impl SyncEngineConfig {
    pub fn from_env() -> Self {
        let loopback_env = std::env::var("ORA_SYNC_LOOPBACK")
            .ok()
            .is_some_and(|v| matches!(v.trim(), "1" | "true" | "TRUE" | "yes"));
        let port_env = std::env::var("ORA_SYNC_PORT")
            .ok()
            .and_then(|v| v.trim().parse::<u16>().ok())
            .unwrap_or(0);
        if loopback_env {
            Self {
                bind_ip: IpAddr::V4(Ipv4Addr::LOCALHOST),
                preferred_port: port_env,
                allow_loopback: true,
                enable_mdns: false,
            }
        } else {
            Self {
                preferred_port: port_env,
                ..Self::default()
            }
        }
    }

    pub fn loopback_test() -> Self {
        Self {
            bind_ip: IpAddr::V4(Ipv4Addr::LOCALHOST),
            preferred_port: 0,
            allow_loopback: true,
            enable_mdns: false,
        }
    }
}

#[derive(Default)]
struct BackoffState {
    consecutive_failures: u32,
    next_retry_at_ms: i64,
}

#[derive(Default)]
struct WorkerControlState {
    dirty_sync_requested: bool,
    syncing: bool,
    last_sync_at_ms: Option<i64>,
    last_sync_message: Option<String>,
    peer_backoff: HashMap<String, BackoffState>,
}

impl WorkerControlState {
    // A revoked peer can leave behind an expired retry. Reconcile only with a
    // successful trust-store read; an unavailable vault is not an empty vault.
    fn reconcile_retries(&mut self, trusted_ids: Option<&HashSet<&str>>, now: i64) {
        match trusted_ids {
            Some(ids) => self.peer_backoff.retain(|id, _| ids.contains(id.as_str())),
            None => {
                for backoff in self.peer_backoff.values_mut() {
                    if backoff.next_retry_at_ms <= now {
                        backoff.next_retry_at_ms = now.saturating_add(BACKOFF_STEPS_MS[0]);
                    }
                }
            }
        }
    }
}

struct InboundCountGuard(Arc<AtomicUsize>);
impl Drop for InboundCountGuard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

struct SyncEngineInner {
    promises: PromiseService,
    config: SyncEngineConfig,
    pairing: PairingCoordinator,
    discovery: Mutex<LanDiscovery>,
    listen_port: Mutex<Option<u16>>,
    stop: AtomicBool,
    worker_wake: (Mutex<WorkerControlState>, Condvar),
    active_inbound: Arc<AtomicUsize>,
    peer_locks: Mutex<HashMap<String, Arc<Mutex<()>>>>,
    promises_updated_hook: Mutex<Option<SyncEventHook>>,
    sync_updated_hook: Mutex<Option<SyncEventHook>>,
    threads: Mutex<Vec<JoinHandle<()>>>,
}

#[derive(Clone)]
pub struct SyncEngine {
    inner: Arc<SyncEngineInner>,
}

impl SyncEngine {
    pub fn start(promises: PromiseService, config: SyncEngineConfig) -> Self {
        let engine = Self {
            inner: Arc::new(SyncEngineInner {
                promises: promises.clone(),
                config,
                pairing: PairingCoordinator::new(),
                discovery: Mutex::new(LanDiscovery::disabled()),
                listen_port: Mutex::new(None),
                stop: AtomicBool::new(false),
                worker_wake: (Mutex::new(WorkerControlState::default()), Condvar::new()),
                active_inbound: Arc::new(AtomicUsize::new(0)),
                peer_locks: Mutex::new(HashMap::new()),
                promises_updated_hook: Mutex::new(None),
                sync_updated_hook: Mutex::new(None),
                threads: Mutex::new(Vec::new()),
            }),
        };

        let engine_for_listener = engine.clone();
        promises.register_sync_listener(Arc::new(move || {
            engine_for_listener.on_local_sync_mutation();
        }));

        engine.boot_transport();
        engine
    }

    pub fn set_ui_hooks(&self, on_promises_updated: SyncEventHook, on_sync_updated: SyncEventHook) {
        *self
            .inner
            .promises_updated_hook
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(on_promises_updated);
        *self
            .inner
            .sync_updated_hook
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(on_sync_updated);
    }

    fn emit_promises_updated(&self) {
        let hook = self
            .inner
            .promises_updated_hook
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        if let Some(cb) = hook {
            cb();
        }
    }

    fn emit_sync_updated(&self) {
        let hook = self
            .inner
            .sync_updated_hook
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        if let Some(cb) = hook {
            cb();
        }
    }

    fn boot_transport(&self) {
        let bind_addr =
            SocketAddr::new(self.inner.config.bind_ip, self.inner.config.preferred_port);
        let listener = match TcpListener::bind(bind_addr) {
            Ok(l) => l,
            Err(err) => {
                eprintln!("[ora] sync listener bind failed cleanly: {}", err.kind());
                return;
            }
        };
        let port = match listener.local_addr() {
            Ok(addr) => addr.port(),
            Err(_) => return,
        };
        *self
            .inner
            .listen_port
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(port);

        if self.inner.config.enable_mdns
            && let Some(local) = self.inner.promises.local_identity_cached()
        {
            let engine_for_mdns = self.clone();
            let disc = LanDiscovery::start(
                &local.device_id,
                &local.fingerprint,
                port,
                self.inner.config.allow_loopback,
                move || {
                    engine_for_mdns.on_discovery_update();
                },
            );
            *self
                .inner
                .discovery
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = disc;
        }

        let accept_self = self.clone();
        let accept_handle = thread::Builder::new()
            .name("ora-sync-accept".to_owned())
            .spawn(move || accept_self.run_accept_loop(listener))
            .ok();

        let worker_self = self.clone();
        let worker_handle = thread::Builder::new()
            .name("ora-sync-worker".to_owned())
            .spawn(move || worker_self.run_worker_loop())
            .ok();

        let mut threads = self
            .inner
            .threads
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(h) = accept_handle {
            threads.push(h);
        }
        if let Some(h) = worker_handle {
            threads.push(h);
        }
    }

    /// Re-arms mDNS discovery cleanly after vault unlock if it wasn't running at startup.
    pub fn ensure_discovery_started(&self) {
        if !self.inner.config.enable_mdns || self.inner.stop.load(Ordering::Acquire) {
            return;
        }
        let Some(port) = self.listen_port() else {
            return;
        };
        let Some(local) = self.inner.promises.local_identity_cached() else {
            return;
        };
        let mut disc_guard = self
            .inner
            .discovery
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if disc_guard.is_active() {
            return;
        }
        let engine_for_mdns = self.clone();
        *disc_guard = LanDiscovery::start(
            &local.device_id,
            &local.fingerprint,
            port,
            self.inner.config.allow_loopback,
            move || {
                engine_for_mdns.on_discovery_update();
            },
        );
    }

    pub fn listen_port(&self) -> Option<u16> {
        *self
            .inner
            .listen_port
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn peer_mutex(&self, peer_id: &str) -> Arc<Mutex<()>> {
        let mut map = self
            .inner
            .peer_locks
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        Arc::clone(
            map.entry(peer_id.to_owned())
                .or_insert_with(|| Arc::new(Mutex::new(()))),
        )
    }

    fn on_local_sync_mutation(&self) {
        self.ensure_discovery_started();
        {
            let (lock, cvar) = &self.inner.worker_wake;
            let mut st = lock
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            st.dirty_sync_requested = true;
            for backoff in st.peer_backoff.values_mut() {
                backoff.next_retry_at_ms = 0;
            }
            cvar.notify_all();
        }
        self.emit_promises_updated();
        self.emit_sync_updated();
    }

    fn on_discovery_update(&self) {
        {
            let (lock, cvar) = &self.inner.worker_wake;
            let mut st = lock
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            st.dirty_sync_requested = true;
            for backoff in st.peer_backoff.values_mut() {
                backoff.next_retry_at_ms = 0;
            }
            cvar.notify_all();
        }
        self.emit_sync_updated();
    }

    pub fn request_background_sync(&self) {
        let (lock, cvar) = &self.inner.worker_wake;
        let mut st = lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        st.dirty_sync_requested = true;
        for backoff in st.peer_backoff.values_mut() {
            backoff.next_retry_at_ms = 0;
        }
        cvar.notify_all();
    }

    pub fn start_pairing(&self, ttl_ms: Option<i64>) -> Result<PairingSessionView, String> {
        let sync_port = self
            .listen_port()
            .ok_or_else(|| "Sync TCP listener is not running.".to_owned())?;
        let engine_ref = self.clone();
        let cb: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
            engine_ref.emit_sync_updated();
        });
        self.inner.pairing.start_pairing(
            self.inner.promises.clone(),
            sync_port,
            self.inner.config.bind_ip,
            self.inner.config.allow_loopback,
            ttl_ms,
            cb,
        )
    }

    pub fn join_pairing(&self, raw_invitation: String) -> Result<PairingSessionView, String> {
        let sync_port = self
            .listen_port()
            .ok_or_else(|| "Sync TCP listener is not running.".to_owned())?;
        let engine_ref = self.clone();
        let cb: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
            engine_ref.emit_sync_updated();
        });
        self.inner.pairing.join_pairing(
            self.inner.promises.clone(),
            raw_invitation,
            sync_port,
            self.inner.config.allow_loopback,
            cb,
        )
    }

    pub fn approve_pairing(&self, session_id: &str) -> Result<PairingSessionView, String> {
        let engine_ref = self.clone();
        let cb: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
            engine_ref.emit_sync_updated();
        });
        self.inner.pairing.approve_pairing(session_id, &cb)
    }

    pub fn reject_pairing(&self, session_id: &str) -> Result<PairingSessionView, String> {
        let engine_ref = self.clone();
        let cb: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
            engine_ref.emit_sync_updated();
        });
        self.inner.pairing.reject_pairing(session_id, &cb)
    }

    pub fn cancel_pairing(&self) -> Result<(), String> {
        let engine_ref = self.clone();
        let cb: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
            engine_ref.emit_sync_updated();
        });
        self.inner.pairing.cancel_pairing(&cb)
    }

    pub fn sync_now_blocking(&self, target_device_id: Option<String>) -> SyncRunSummary {
        self.ensure_discovery_started();
        let Some(local_identity) = self.inner.promises.local_identity_cached() else {
            return SyncRunSummary {
                attempted_peers: 0,
                succeeded_peers: 0,
                total_applied_ops: 0,
                total_conflicts_detected: 0,
                peer_outcomes: Vec::new(),
            };
        };

        let Ok(peers) = self.inner.promises.list_sync_devices_blocking() else {
            return SyncRunSummary {
                attempted_peers: 0,
                succeeded_peers: 0,
                total_applied_ops: 0,
                total_conflicts_detected: 0,
                peer_outcomes: Vec::new(),
            };
        };

        let targets: Vec<TrustedPeerRecord> = peers
            .into_iter()
            .filter(|p| {
                p.info.trust_state == SyncTrustState::Trusted
                    && target_device_id
                        .as_deref()
                        .is_none_or(|id| id.trim() == p.info.device_id)
            })
            .collect();

        if targets.is_empty() {
            let now = now_unix_ms();
            let (lock, _) = &self.inner.worker_wake;
            let mut st = lock
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            st.last_sync_at_ms = Some(now);
            st.last_sync_message = Some("No trusted devices to sync.".to_owned());
            return SyncRunSummary {
                attempted_peers: 0,
                succeeded_peers: 0,
                total_applied_ops: 0,
                total_conflicts_detected: 0,
                peer_outcomes: Vec::new(),
            };
        }

        {
            let (lock, _) = &self.inner.worker_wake;
            lock.lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .syncing = true;
        }
        self.emit_sync_updated();

        let mut summary = SyncRunSummary {
            attempted_peers: targets.len(),
            succeeded_peers: 0,
            total_applied_ops: 0,
            total_conflicts_detected: 0,
            peer_outcomes: Vec::with_capacity(targets.len()),
        };

        for peer in targets {
            let outcome = self.sync_with_peer(&local_identity, &peer);
            if outcome.success {
                summary.succeeded_peers += 1;
                summary.total_applied_ops += outcome.applied_ops;
                summary.total_conflicts_detected += outcome.conflicts_detected;
                let (lock, _) = &self.inner.worker_wake;
                let mut st = lock
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                st.peer_backoff.remove(&peer.info.device_id);
            } else {
                let (lock, _) = &self.inner.worker_wake;
                let mut st = lock
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let b = st
                    .peer_backoff
                    .entry(peer.info.device_id.clone())
                    .or_default();
                let idx = (b.consecutive_failures as usize).min(BACKOFF_STEPS_MS.len() - 1);
                b.next_retry_at_ms = now_unix_ms().saturating_add(BACKOFF_STEPS_MS[idx]);
                b.consecutive_failures = b.consecutive_failures.saturating_add(1);
            }
            summary.peer_outcomes.push(outcome);
        }

        let _ = self
            .inner
            .promises
            .retire_acknowledged_tombstones_blocking(now_unix_ms());

        {
            let (lock, cvar) = &self.inner.worker_wake;
            let mut st = lock
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            st.syncing = false;
            st.last_sync_at_ms = Some(now_unix_ms());
            st.last_sync_message = Some(if summary.succeeded_peers == summary.attempted_peers {
                format!("Synced cleanly with {} device(s).", summary.succeeded_peers)
            } else {
                format!(
                    "Synced {} of {} device(s); unreachable peers queued for retry.",
                    summary.succeeded_peers, summary.attempted_peers
                )
            });
            // Manual sync failures may have scheduled the first retry while the
            // background worker was asleep without a deadline.
            cvar.notify_all();
        }
        self.emit_sync_updated();
        summary
    }

    pub fn get_status_snapshot(&self) -> SyncStatusSnapshot {
        let id_status = self.inner.promises.identity_status_cached();
        let db_id = self
            .inner
            .promises
            .load_local_identity_info_blocking()
            .ok()
            .flatten();
        let cached_id = self.inner.promises.local_identity_cached();

        let (local_device_id, local_device_name, local_fingerprint) = match (db_id, cached_id) {
            (Some((id, name, _, _, fp)), _) => (Some(id), Some(name), Some(fp)),
            (None, Some(c)) => (Some(c.device_id), Some(c.device_name), Some(c.fingerprint)),
            (None, None) => (None, None, None),
        };

        let port = self.listen_port();
        let lan_endpoints = match port {
            Some(p) if self.inner.config.bind_ip.is_loopback() => {
                vec![SocketAddr::new(self.inner.config.bind_ip, p).to_string()]
            }
            Some(p) => enumerate_private_lan_ips()
                .into_iter()
                .map(|ip| SocketAddr::new(ip, p).to_string())
                .collect(),
            None => Vec::new(),
        };

        let (mdns_active, discovered_map) = {
            let disc = self
                .inner
                .discovery
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let active = disc.is_active();
            let peers = self
                .inner
                .promises
                .list_sync_devices_blocking()
                .unwrap_or_default();
            let mut devs = Vec::with_capacity(peers.len());
            for mut rec in peers {
                rec.info.is_discovered_on_lan = !disc.endpoints_for(&rec.info.device_id).is_empty();
                devs.push(rec.info);
            }
            (active, devs)
        };

        let unresolved_conflict_count = self
            .inner
            .promises
            .list_sync_conflicts_blocking()
            .map(|list| list.len())
            .unwrap_or(0);

        let (syncing, last_sync_at_ms, last_sync_message) = {
            let (lock, _) = &self.inner.worker_wake;
            let st = lock
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            (st.syncing, st.last_sync_at_ms, st.last_sync_message.clone())
        };

        SyncStatusSnapshot {
            identity_ready: id_status.ready,
            identity_backend: id_status.backend,
            identity_error_code: id_status.error_code,
            identity_error_message: id_status.error_message,
            local_device_id,
            local_device_name,
            local_fingerprint,
            listen_port: port,
            lan_endpoints,
            mdns_active,
            syncing,
            last_sync_at_ms,
            last_sync_message,
            devices: discovered_map,
            unresolved_conflict_count,
            active_pairing: self.inner.pairing.current_view(),
        }
    }

    fn run_accept_loop(&self, listener: TcpListener) {
        while !self.inner.stop.load(Ordering::Acquire) {
            let Ok((stream, peer_addr)) = listener.accept() else {
                continue;
            };
            if self.inner.stop.load(Ordering::Acquire) {
                break;
            }
            if !is_allowed_sync_ip(peer_addr.ip(), self.inner.config.allow_loopback) {
                continue;
            }
            let mut acquired = false;
            loop {
                let cur = self.inner.active_inbound.load(Ordering::Acquire);
                if cur >= MAX_CONCURRENT_INBOUND {
                    break;
                }
                if self
                    .inner
                    .active_inbound
                    .compare_exchange_weak(cur, cur + 1, Ordering::AcqRel, Ordering::Acquire)
                    .is_ok()
                {
                    acquired = true;
                    break;
                }
            }
            if !acquired {
                drop(stream);
                continue;
            }
            let guard = InboundCountGuard(Arc::clone(&self.inner.active_inbound));
            let engine = self.clone();
            let _ = thread::Builder::new()
                .name("ora-sync-inbound".to_owned())
                .spawn(move || {
                    let _drop_guard = guard;
                    engine.handle_inbound_connection(stream, peer_addr.ip());
                });
        }
    }

    fn handle_inbound_connection(&self, mut stream: TcpStream, peer_ip: IpAddr) {
        let Some(local_identity) = self.inner.promises.local_identity_cached() else {
            return;
        };
        if !self.inner.promises.is_ready_cached() {
            return;
        }
        let Some(local_port) = self.listen_port() else {
            return;
        };

        let _ = stream.set_read_timeout(Some(HANDSHAKE_IO_TIMEOUT));
        let _ = stream.set_write_timeout(Some(HANDSHAKE_IO_TIMEOUT));

        let Ok(mut hs) = build_sync_responder(&local_identity) else {
            return;
        };

        // IK Msg 1: <- e, es, s, ss
        if noise_handshake_read(&mut hs, &mut stream).is_err() {
            return;
        }
        let Some(remote_static) = hs.get_remote_static() else {
            return;
        };
        if remote_static.len() != 32 {
            return;
        }

        let Ok(peers) = self.inner.promises.list_sync_devices_blocking() else {
            return;
        };
        let Some(matched_peer) = peers
            .into_iter()
            .find(|p| constant_time_eq_bytes(&p.noise_pubkey, remote_static))
        else {
            return;
        };

        if matched_peer.info.trust_state != SyncTrustState::Trusted {
            return;
        }

        let peer_lock = self.peer_mutex(&matched_peer.info.device_id);
        let _guard = match peer_lock.try_lock() {
            Ok(g) => g,
            Err(_) => {
                // Deterministic AB-BA deadlock prevention:
                // Lower UUID keeps outbound priority and immediately drops peer's crossing inbound before Msg 2;
                // Higher UUID yields once our outbound observes the closed socket (<1ms) and releases peer_lock.
                if local_identity.device_id < matched_peer.info.device_id {
                    drop(stream);
                    return;
                }
                peer_lock
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
            }
        };

        // IK Msg 2: -> e, ee, se
        if noise_handshake_write(&mut hs, &mut stream, &[]).is_err() {
            return;
        }
        let Ok(mut ts) = hs.into_transport_mode() else {
            return;
        };

        let _ = stream.set_read_timeout(Some(SYNC_IO_TIMEOUT));
        let _ = stream.set_write_timeout(Some(SYNC_IO_TIMEOUT));

        let res = self.execute_transport_session_responder(
            &local_identity,
            local_port,
            &matched_peer,
            &mut ts,
            &mut stream,
            peer_ip,
        );
        match res {
            Ok((applied, conflicts)) => {
                if applied > 0 || conflicts > 0 {
                    self.emit_promises_updated();
                }
                if applied > 0 {
                    self.maybe_wake_relay_after_peer_batch(&matched_peer.info.device_id);
                }
                self.emit_sync_updated();
            }
            Err(err_msg) => {
                let _ = self.inner.promises.update_peer_sync_telemetry_blocking(
                    &matched_peer.info.device_id,
                    None,
                    true,
                    false,
                    "error",
                    Some(&err_msg),
                );
                self.emit_sync_updated();
            }
        }
    }

    fn maybe_wake_relay_after_peer_batch(&self, source_peer_id: &str) {
        if let Ok(devs) = self.inner.promises.list_sync_devices_blocking()
            && devs.iter().any(|d| {
                d.info.trust_state == SyncTrustState::Trusted && d.info.device_id != source_peer_id
            })
        {
            self.request_background_sync();
        }
    }

    fn execute_transport_session_responder(
        &self,
        local_identity: &LocalSyncIdentity,
        local_port: u16,
        peer: &TrustedPeerRecord,
        ts: &mut snow::TransportState,
        stream: &mut TcpStream,
        peer_ip: IpAddr,
    ) -> Result<(usize, usize), String> {
        let peer_hello_bytes = noise_transport_read(ts, stream)?;
        let peer_hello: SyncMessage = decode_wire_json(&peer_hello_bytes)?;
        validate_sync_message(&peer_hello)?;
        let (peer_dev_id, peer_sync_port, mut peer_have_heads) = match peer_hello {
            SyncMessage::Hello {
                device_id,
                sync_port,
                have_heads,
                ..
            } => (device_id, sync_port, have_heads),
            SyncMessage::Error { message, .. } => return Err(message),
            _ => return Err("expected Hello message at start of sync session".to_owned()),
        };

        if peer_dev_id != peer.info.device_id {
            return Err("authenticated peer Noise key does not match claimed device_id".to_owned());
        }

        let local_heads = self
            .inner
            .promises
            .get_local_have_heads_blocking()
            .map_err(|e| e.to_user_message())?;
        send_sync_msg(
            ts,
            stream,
            &SyncMessage::Hello {
                protocol_version: SYNC_WIRE_PROTOCOL_VERSION,
                device_id: local_identity.device_id.clone(),
                device_name: local_identity.device_name.clone(),
                sync_port: local_port,
                have_heads: local_heads,
                timestamp_ms: now_unix_ms(),
            },
        )?;

        let updated_ep = SocketAddr::new(peer_ip, peer_sync_port).to_string();
        let mut addrs = peer.info.last_known_addrs.clone();
        if !addrs.contains(&updated_ep) {
            addrs.insert(0, updated_ep);
            addrs.truncate(crate::domain::sync::MAX_SYNC_ENDPOINTS);
        }

        // Phase A: Receive initiator's outbound batches
        let mut total_applied = 0usize;
        let mut total_conflicts = 0usize;
        let mut rx_batches = 0u32;
        loop {
            rx_batches = rx_batches.saturating_add(1);
            if rx_batches > MAX_BATCHES_PER_TURN {
                return Err("peer exceeded maximum sync batches per session".to_owned());
            }
            let msg = recv_sync_msg(ts, stream)?;
            match msg {
                SyncMessage::ChangeBatch {
                    batch_index,
                    changes,
                    has_more,
                } => {
                    let report = self
                        .inner
                        .promises
                        .apply_incoming_sync_batch_blocking(&peer.info.device_id, &changes)
                        .map_err(|e| e.to_user_message())?;
                    total_applied += report.applied_count;
                    total_conflicts += report.conflicts_detected;
                    send_sync_msg(
                        ts,
                        stream,
                        &SyncMessage::BatchAck {
                            batch_index,
                            acked_heads: report.acked_heads,
                            applied_count: report.applied_count,
                            conflicts_detected: report.conflicts_detected,
                        },
                    )?;
                    if !has_more {
                        break;
                    }
                }
                SyncMessage::Error { message, .. } => return Err(message),
                _ => {
                    return Err(
                        "unexpected protocol message while receiving peer changes".to_owned()
                    );
                }
            }
        }

        // Phase B: Push responder's unsynced batches
        send_batches_loop(
            &self.inner.promises,
            ts,
            stream,
            &peer.info.device_id,
            &mut peer_have_heads,
        )?;

        send_sync_msg(ts, stream, &SyncMessage::Done)?;
        let done_msg = recv_sync_msg(ts, stream)?;
        if !matches!(done_msg, SyncMessage::Done) {
            return Err("peer did not confirm sync completion cleanly".to_owned());
        }

        let _ = self.inner.promises.update_peer_sync_telemetry_blocking(
            &peer.info.device_id,
            Some(&addrs),
            true,
            true,
            "synced",
            None,
        );
        let _ = self
            .inner
            .promises
            .retire_acknowledged_tombstones_blocking(now_unix_ms());

        Ok((total_applied, total_conflicts))
    }

    fn sync_with_peer(
        &self,
        local_identity: &LocalSyncIdentity,
        peer: &TrustedPeerRecord,
    ) -> SyncPeerRunOutcome {
        if peer.info.trust_state != SyncTrustState::Trusted {
            return SyncPeerRunOutcome {
                device_id: peer.info.device_id.clone(),
                device_name: peer.info.device_name.clone(),
                success: false,
                applied_ops: 0,
                conflicts_detected: 0,
                message: "Device is revoked.".to_owned(),
            };
        }

        let mut raw_endpoints = self
            .inner
            .discovery
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .endpoints_for(&peer.info.device_id);
        for ep in &peer.info.last_known_addrs {
            if !raw_endpoints.contains(ep) {
                raw_endpoints.push(ep.clone());
            }
        }

        let parsed_addrs =
            match parse_and_validate_endpoints(&raw_endpoints, self.inner.config.allow_loopback) {
                Ok(v) if !v.is_empty() => v,
                _ => {
                    let msg = "No valid local/LAN address available for peer.".to_owned();
                    let _ = self.inner.promises.update_peer_sync_telemetry_blocking(
                        &peer.info.device_id,
                        None,
                        false,
                        false,
                        "offline",
                        Some(&msg),
                    );
                    return SyncPeerRunOutcome {
                        device_id: peer.info.device_id.clone(),
                        device_name: peer.info.device_name.clone(),
                        success: false,
                        applied_ops: 0,
                        conflicts_detected: 0,
                        message: msg,
                    };
                }
            };

        const FOLLOWER_RETRY_DELAYS_MS: &[u64] = &[25, 60, 120];
        let peer_lock = self.peer_mutex(&peer.info.device_id);
        for attempt in 0..=FOLLOWER_RETRY_DELAYS_MS.len() {
            let guard = peer_lock
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);

            let (mut stream, connected_addr) =
                match connect_first_reachable(&parsed_addrs, CONNECT_TIMEOUT) {
                    Ok(res) => res,
                    Err(err) => {
                        let msg = format!("Offline or unreachable ({err}).");
                        let _ = self.inner.promises.update_peer_sync_telemetry_blocking(
                            &peer.info.device_id,
                            None,
                            false,
                            false,
                            "offline",
                            Some(&msg),
                        );
                        return SyncPeerRunOutcome {
                            device_id: peer.info.device_id.clone(),
                            device_name: peer.info.device_name.clone(),
                            success: false,
                            applied_ops: 0,
                            conflicts_detected: 0,
                            message: msg,
                        };
                    }
                };

            let _ = stream.set_read_timeout(Some(HANDSHAKE_IO_TIMEOUT));
            let _ = stream.set_write_timeout(Some(HANDSHAKE_IO_TIMEOUT));

            match self.execute_initiator_session(local_identity, peer, &mut stream, connected_addr)
            {
                Ok((applied_ops, conflicts_detected)) => {
                    if applied_ops > 0 || conflicts_detected > 0 {
                        self.emit_promises_updated();
                    }
                    if applied_ops > 0 {
                        self.maybe_wake_relay_after_peer_batch(&peer.info.device_id);
                    }
                    return SyncPeerRunOutcome {
                        device_id: peer.info.device_id.clone(),
                        device_name: peer.info.device_name.clone(),
                        success: true,
                        applied_ops,
                        conflicts_detected,
                        message: format!(
                            "Synced cleanly ({applied_ops} applied, {conflicts_detected} conflicts)."
                        ),
                    };
                }
                Err(err) => {
                    drop(stream);
                    drop(guard);
                    // If our outbound was dropped at Noise Msg 2 because Leader already held its session,
                    // release peer_lock and briefly yield so Leader/inbound finishes cleanly before retrying.
                    if local_identity.device_id > peer.info.device_id
                        && let Some(&delay_ms) = FOLLOWER_RETRY_DELAYS_MS.get(attempt)
                    {
                        thread::sleep(Duration::from_millis(delay_ms));
                        continue;
                    }
                    let _ = self.inner.promises.update_peer_sync_telemetry_blocking(
                        &peer.info.device_id,
                        None,
                        false,
                        false,
                        "error",
                        Some(&err),
                    );
                    return SyncPeerRunOutcome {
                        device_id: peer.info.device_id.clone(),
                        device_name: peer.info.device_name.clone(),
                        success: false,
                        applied_ops: 0,
                        conflicts_detected: 0,
                        message: err,
                    };
                }
            }
        }
        unreachable!("retry loop returns cleanly after final attempt")
    }

    fn execute_initiator_session(
        &self,
        local_identity: &LocalSyncIdentity,
        peer: &TrustedPeerRecord,
        stream: &mut TcpStream,
        connected_addr: SocketAddr,
    ) -> Result<(usize, usize), String> {
        let local_port = self
            .listen_port()
            .ok_or_else(|| "local sync port unavailable".to_owned())?;
        let mut hs = build_sync_initiator(local_identity, &peer.noise_pubkey)?;
        noise_handshake_write(&mut hs, stream, &[])?;
        let _ = noise_handshake_read(&mut hs, stream)?;
        let mut ts = hs
            .into_transport_mode()
            .map_err(|e| format!("sync Noise transport init failed: {e}"))?;

        let _ = stream.set_read_timeout(Some(SYNC_IO_TIMEOUT));
        let _ = stream.set_write_timeout(Some(SYNC_IO_TIMEOUT));

        let local_heads = self
            .inner
            .promises
            .get_local_have_heads_blocking()
            .map_err(|e| e.to_user_message())?;
        send_sync_msg(
            &mut ts,
            stream,
            &SyncMessage::Hello {
                protocol_version: SYNC_WIRE_PROTOCOL_VERSION,
                device_id: local_identity.device_id.clone(),
                device_name: local_identity.device_name.clone(),
                sync_port: local_port,
                have_heads: local_heads,
                timestamp_ms: now_unix_ms(),
            },
        )?;

        let peer_hello = recv_sync_msg(&mut ts, stream)?;
        let (peer_dev_id, peer_sync_port, mut peer_have_heads) = match peer_hello {
            SyncMessage::Hello {
                device_id,
                sync_port,
                have_heads,
                ..
            } => (device_id, sync_port, have_heads),
            SyncMessage::Error { message, .. } => return Err(message),
            _ => return Err("unexpected response waiting for peer Hello".to_owned()),
        };

        if peer_dev_id != peer.info.device_id {
            return Err("peer Hello device_id mismatch".to_owned());
        }

        // Phase A: Push initiator's unsynced changes
        send_batches_loop(
            &self.inner.promises,
            &mut ts,
            stream,
            &peer.info.device_id,
            &mut peer_have_heads,
        )?;

        // Phase B: Pull responder's unsynced changes
        let mut total_applied = 0usize;
        let mut total_conflicts = 0usize;
        let mut rx_batches = 0u32;
        loop {
            rx_batches = rx_batches.saturating_add(1);
            if rx_batches > MAX_BATCHES_PER_TURN {
                return Err("peer exceeded maximum sync batches per session".to_owned());
            }
            match recv_sync_msg(&mut ts, stream)? {
                SyncMessage::ChangeBatch {
                    batch_index,
                    changes,
                    has_more,
                } => {
                    let report = self
                        .inner
                        .promises
                        .apply_incoming_sync_batch_blocking(&peer.info.device_id, &changes)
                        .map_err(|e| e.to_user_message())?;
                    total_applied += report.applied_count;
                    total_conflicts += report.conflicts_detected;
                    send_sync_msg(
                        &mut ts,
                        stream,
                        &SyncMessage::BatchAck {
                            batch_index,
                            acked_heads: report.acked_heads,
                            applied_count: report.applied_count,
                            conflicts_detected: report.conflicts_detected,
                        },
                    )?;
                    if !has_more {
                        break;
                    }
                }
                SyncMessage::Error { message, .. } => return Err(message),
                _ => return Err("unexpected message waiting for peer ChangeBatch".to_owned()),
            }
        }

        send_sync_msg(&mut ts, stream, &SyncMessage::Done)?;
        let done_msg = recv_sync_msg(&mut ts, stream)?;
        if !matches!(done_msg, SyncMessage::Done) {
            return Err("peer did not confirm sync completion".to_owned());
        }

        let used_ep = SocketAddr::new(connected_addr.ip(), peer_sync_port).to_string();
        let mut addrs = peer.info.last_known_addrs.clone();
        if !addrs.contains(&used_ep) {
            addrs.insert(0, used_ep);
            addrs.truncate(crate::domain::sync::MAX_SYNC_ENDPOINTS);
        }

        let _ = self.inner.promises.update_peer_sync_telemetry_blocking(
            &peer.info.device_id,
            Some(&addrs),
            true,
            true,
            "synced",
            None,
        );

        Ok((total_applied, total_conflicts))
    }

    fn run_worker_loop(&self) {
        loop {
            if self.inner.stop.load(Ordering::Acquire) {
                return;
            }

            let due_peers: Option<Vec<TrustedPeerRecord>> = {
                let (lock, cvar) = &self.inner.worker_wake;
                let mut st = lock
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if self.inner.stop.load(Ordering::Acquire) {
                    return;
                }

                let now = now_unix_ms();
                let mut earliest_retry_ms: Option<i64> = None;
                for b in st.peer_backoff.values() {
                    if b.next_retry_at_ms > now {
                        earliest_retry_ms = Some(
                            earliest_retry_ms
                                .map_or(b.next_retry_at_ms, |e| e.min(b.next_retry_at_ms)),
                        );
                    }
                }

                let has_ready_retry = st
                    .peer_backoff
                    .values()
                    .any(|b| b.next_retry_at_ms > 0 && b.next_retry_at_ms <= now);

                if !st.dirty_sync_requested && !has_ready_retry {
                    match earliest_retry_ms {
                        Some(target_ms) => {
                            let wait_ms = (target_ms - now).max(50) as u64;
                            let (new_st, _) = cvar
                                .wait_timeout(st, Duration::from_millis(wait_ms))
                                .unwrap_or_else(std::sync::PoisonError::into_inner);
                            st = new_st;
                        }
                        None => {
                            st = cvar
                                .wait(st)
                                .unwrap_or_else(std::sync::PoisonError::into_inner);
                        }
                    }
                    if self.inner.stop.load(Ordering::Acquire) {
                        return;
                    }
                }

                if st.dirty_sync_requested
                    || st
                        .peer_backoff
                        .values()
                        .any(|b| b.next_retry_at_ms <= now_unix_ms())
                {
                    st.dirty_sync_requested = false;
                    let backoff_snapshot: HashMap<String, i64> = st
                        .peer_backoff
                        .iter()
                        .map(|(k, b)| (k.clone(), b.next_retry_at_ms))
                        .collect();
                    drop(st);

                    let peers = if self.inner.promises.local_identity_cached().is_some()
                        && self.inner.promises.is_ready_cached()
                    {
                        self.inner.promises.list_sync_devices_blocking().ok()
                    } else {
                        None
                    };
                    let now_check = now_unix_ms();
                    {
                        let trusted_ids: Option<HashSet<&str>> = peers.as_ref().map(|peers| {
                            peers
                                .iter()
                                .filter(|p| p.info.trust_state == SyncTrustState::Trusted)
                                .map(|p| p.info.device_id.as_str())
                                .collect()
                        });
                        let mut st = lock
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        st.reconcile_retries(trusted_ids.as_ref(), now_check);
                    }
                    peers.and_then(|peers| {
                        let ready: Vec<TrustedPeerRecord> = peers
                            .into_iter()
                            .filter(|p| {
                                p.info.trust_state == SyncTrustState::Trusted
                                    && backoff_snapshot
                                        .get(&p.info.device_id)
                                        .is_none_or(|&retry_at| retry_at <= now_check)
                            })
                            .collect();
                        if ready.is_empty() { None } else { Some(ready) }
                    })
                } else {
                    None
                }
            };

            if let Some(peers) = due_peers
                && let Some(local_id) = self.inner.promises.local_identity_cached()
            {
                {
                    let (lock, _) = &self.inner.worker_wake;
                    lock.lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .syncing = true;
                }
                self.emit_sync_updated();

                let mut ok_count = 0usize;
                let attempted = peers.len();
                for peer in &peers {
                    if self.inner.stop.load(Ordering::Acquire) {
                        break;
                    }
                    let outcome = self.sync_with_peer(&local_id, peer);
                    let (lock, _) = &self.inner.worker_wake;
                    let mut st = lock
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    if outcome.success {
                        ok_count += 1;
                        st.peer_backoff.remove(&peer.info.device_id);
                    } else {
                        let b = st
                            .peer_backoff
                            .entry(peer.info.device_id.clone())
                            .or_default();
                        let idx = (b.consecutive_failures as usize).min(BACKOFF_STEPS_MS.len() - 1);
                        b.next_retry_at_ms = now_unix_ms().saturating_add(BACKOFF_STEPS_MS[idx]);
                        b.consecutive_failures = b.consecutive_failures.saturating_add(1);
                    }
                }

                let _ = self
                    .inner
                    .promises
                    .retire_acknowledged_tombstones_blocking(now_unix_ms());

                {
                    let (lock, _) = &self.inner.worker_wake;
                    let mut st = lock
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    st.syncing = false;
                    st.last_sync_at_ms = Some(now_unix_ms());
                    st.last_sync_message = Some(format!(
                        "Background sync finished ({ok_count}/{attempted} reachable)."
                    ));
                }
                self.emit_sync_updated();
            }
        }
    }

    pub fn shutdown(&self) {
        if self.inner.stop.swap(true, Ordering::AcqRel) {
            return;
        }
        self.inner.pairing.shutdown();
        self.inner
            .discovery
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .shutdown();
        {
            let (lock, cvar) = &self.inner.worker_wake;
            // Acquire the predicate mutex before notifying so shutdown cannot
            // race with a worker transitioning into Condvar::wait.
            let _guard = lock
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            cvar.notify_all();
        }
        if let Some(port) = self.listen_port() {
            let wake_ip = if self.inner.config.bind_ip.is_unspecified() {
                IpAddr::V4(Ipv4Addr::LOCALHOST)
            } else {
                self.inner.config.bind_ip
            };
            let _ = TcpStream::connect_timeout(
                &SocketAddr::new(wake_ip, port),
                Duration::from_millis(200),
            );
        }
        let handles = {
            let mut guard = self
                .inner
                .threads
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            std::mem::take(&mut *guard)
        };
        for h in handles {
            let _ = h.join();
        }
    }
}

fn send_sync_msg(
    ts: &mut snow::TransportState,
    stream: &mut TcpStream,
    msg: &SyncMessage,
) -> Result<(), String> {
    let bytes = encode_wire_json(msg)?;
    noise_transport_write(ts, stream, &bytes)
}

fn recv_sync_msg(
    ts: &mut snow::TransportState,
    stream: &mut TcpStream,
) -> Result<SyncMessage, String> {
    let plain = noise_transport_read(ts, stream)?;
    let msg: SyncMessage = decode_wire_json(&plain)?;
    validate_sync_message(&msg)?;
    Ok(msg)
}

fn send_batches_loop(
    promises: &PromiseService,
    ts: &mut snow::TransportState,
    stream: &mut TcpStream,
    peer_device_id: &str,
    peer_have_heads: &mut BTreeMap<String, u64>,
) -> Result<(), String> {
    let mut batch_index = 0u32;
    loop {
        if batch_index >= MAX_BATCHES_PER_TURN {
            return Err("exceeded maximum outbound sync batch limit per session".to_owned());
        }
        let (changes, has_more) = promises
            .list_unsynced_changes_for_peer_blocking(
                peer_have_heads,
                MAX_SYNC_BATCH_CHANGES,
                MAX_SYNC_BATCH_BYTES,
            )
            .map_err(|e| e.to_user_message())?;

        for ch in &changes {
            let entry = peer_have_heads
                .entry(ch.origin_device_id.clone())
                .or_insert(0);
            if ch.origin_seq > *entry {
                *entry = ch.origin_seq;
            }
        }

        send_sync_msg(
            ts,
            stream,
            &SyncMessage::ChangeBatch {
                batch_index,
                changes,
                has_more,
            },
        )?;

        match recv_sync_msg(ts, stream)? {
            SyncMessage::BatchAck {
                batch_index: ack_idx,
                acked_heads,
                ..
            } => {
                if ack_idx != batch_index {
                    return Err("mismatched BatchAck sequence index from peer".to_owned());
                }
                promises
                    .record_peer_acked_heads_blocking(peer_device_id, &acked_heads)
                    .map_err(|e| e.to_user_message())?;
                for (origin, seq) in acked_heads {
                    let entry = peer_have_heads.entry(origin).or_insert(0);
                    if seq > *entry {
                        *entry = seq;
                    }
                }
            }
            SyncMessage::Error { message, .. } => return Err(message),
            _ => return Err("unexpected message waiting for BatchAck".to_owned()),
        }

        if !has_more {
            break;
        }
        batch_index += 1;
    }
    Ok(())
}

#[cfg(test)]
mod retry_tests {
    use super::*;

    #[test]
    fn revoked_or_removed_peer_does_not_leave_a_hot_retry() {
        let mut state = WorkerControlState::default();
        for id in ["revoked", "removed", "trusted"] {
            state.peer_backoff.insert(
                id.into(),
                BackoffState {
                    consecutive_failures: 2,
                    next_retry_at_ms: 100,
                },
            );
        }
        state.reconcile_retries(Some(&HashSet::from(["trusted"])), 200);
        assert_eq!(state.peer_backoff.len(), 1);
        assert_eq!(state.peer_backoff["trusted"].next_retry_at_ms, 100);
        assert_eq!(state.peer_backoff["trusted"].consecutive_failures, 2);
        state.reconcile_retries(Some(&HashSet::new()), 200);
        assert!(state.peer_backoff.is_empty());
    }

    #[test]
    fn temporarily_unavailable_vault_defers_due_retries_without_forgetting_them() {
        let mut state = WorkerControlState::default();
        for (id, next_retry_at_ms) in [("due", 100), ("future", 50_000), ("reset", 0)] {
            state.peer_backoff.insert(
                id.into(),
                BackoffState {
                    consecutive_failures: 3,
                    next_retry_at_ms,
                },
            );
        }
        state.reconcile_retries(None, 200);
        assert_eq!(state.peer_backoff.len(), 3);
        assert_eq!(state.peer_backoff["due"].next_retry_at_ms, 10_200);
        assert_eq!(state.peer_backoff["reset"].next_retry_at_ms, 10_200);
        assert_eq!(state.peer_backoff["future"].next_retry_at_ms, 50_000);
        assert_eq!(state.peer_backoff["due"].consecutive_failures, 3);
    }
}
