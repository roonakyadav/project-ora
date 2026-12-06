use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};

use mdns_sd::{ServiceDaemon, ServiceEvent, ServiceInfo};

use crate::domain::sync::parse_uuid_canonical;
use crate::sync::crypto::is_allowed_sync_ip;

pub const ORA_MDNS_SERVICE_TYPE: &str = "_ora-sync._tcp.local.";

/// Privacy-preserving LAN mDNS advertiser and event-driven peer browser.
/// Never advertises promise contents, counterparty names, human device names, or keys.
pub struct LanDiscovery {
    daemon: Option<ServiceDaemon>,
    registered_fullname: Option<String>,
    browser_thread: Option<JoinHandle<()>>,
    discovered_endpoints: Arc<Mutex<HashMap<String, Vec<String>>>>,
}

impl LanDiscovery {
    pub fn disabled() -> Self {
        Self {
            daemon: None,
            registered_fullname: None,
            browser_thread: None,
            discovered_endpoints: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    pub fn start<F>(
        local_device_id: &str,
        local_fingerprint: &str,
        sync_port: u16,
        allow_loopback: bool,
        on_update: F,
    ) -> Self
    where
        F: Fn() + Send + Sync + 'static,
    {
        let Ok(daemon) = ServiceDaemon::new() else {
            return Self::disabled();
        };

        let short_id = local_device_id.get(..8).unwrap_or(local_device_id);
        let instance_name = format!("ora-{short_id}");
        let host_name = format!("ora-{short_id}.local.");
        let fp_prefix = local_fingerprint.get(..16).unwrap_or(local_fingerprint);
        let props = [("v", "1"), ("id", local_device_id), ("fp", fp_prefix)];

        let mut registered_fullname = None;
        if let Ok(info) = ServiceInfo::new(
            ORA_MDNS_SERVICE_TYPE,
            &instance_name,
            &host_name,
            "",
            sync_port,
            &props[..],
        ) {
            let info = info.enable_addr_auto();
            let fullname = info.get_fullname().to_owned();
            if daemon.register(info).is_ok() {
                registered_fullname = Some(fullname);
            }
        }

        let discovered_endpoints: Arc<Mutex<HashMap<String, Vec<String>>>> =
            Arc::new(Mutex::new(HashMap::new()));

        let browser_thread = match daemon.browse(ORA_MDNS_SERVICE_TYPE) {
            Ok(rx) => {
                let map_ref = Arc::clone(&discovered_endpoints);
                let local_id = local_device_id.to_owned();
                let cb = Arc::new(on_update);
                thread::Builder::new()
                    .name("ora-mdns-browse".to_owned())
                    .spawn(move || {
                        let mut fullname_to_id: HashMap<String, String> = HashMap::new();
                        while let Ok(event) = rx.recv() {
                            match event {
                                ServiceEvent::ServiceResolved(info) => {
                                    let Some(raw_dev_id) = info.get_property_val_str("id") else {
                                        continue;
                                    };
                                    let Ok(dev_id) = parse_uuid_canonical(raw_dev_id, "mdns.id")
                                    else {
                                        continue;
                                    };
                                    if dev_id == local_id {
                                        continue;
                                    }
                                    let port = info.get_port();
                                    if port == 0 {
                                        continue;
                                    }
                                    let mut endpoints = Vec::new();
                                    for ip in info.get_addresses() {
                                        let addr = ip.to_ip_addr();
                                        if is_allowed_sync_ip(addr, allow_loopback) {
                                            endpoints.push(SocketAddr::new(addr, port).to_string());
                                        }
                                    }
                                    if endpoints.is_empty() {
                                        continue;
                                    }
                                    fullname_to_id
                                        .insert(info.get_fullname().to_owned(), dev_id.clone());
                                    map_ref
                                        .lock()
                                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                                        .insert(dev_id, endpoints);
                                    cb();
                                }
                                ServiceEvent::ServiceRemoved(_, fullname) => {
                                    if let Some(dev_id) = fullname_to_id.remove(&fullname) {
                                        map_ref
                                            .lock()
                                            .unwrap_or_else(std::sync::PoisonError::into_inner)
                                            .remove(&dev_id);
                                        cb();
                                    }
                                }
                                _ => {}
                            }
                        }
                    })
                    .ok()
            }
            Err(_) => None,
        };

        Self {
            daemon: Some(daemon),
            registered_fullname,
            browser_thread,
            discovered_endpoints,
        }
    }

    pub fn is_active(&self) -> bool {
        self.daemon.is_some()
    }

    pub fn endpoints_for(&self, device_id: &str) -> Vec<String> {
        self.discovered_endpoints
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(device_id)
            .cloned()
            .unwrap_or_default()
    }

    pub fn shutdown(&mut self) {
        if let Some(daemon) = self.daemon.take() {
            if let Some(fullname) = self.registered_fullname.take() {
                let _ = daemon.unregister(&fullname);
            }
            let _ = daemon.stop_browse(ORA_MDNS_SERVICE_TYPE);
            let _ = daemon.shutdown();
        }
        if let Some(handle) = self.browser_thread.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for LanDiscovery {
    fn drop(&mut self) {
        self.shutdown();
    }
}
