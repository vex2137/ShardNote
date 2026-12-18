use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};

use mdns_sd::{ServiceDaemon, ServiceEvent, ServiceInfo};
use serde::{Deserialize, Serialize};

use crate::error::{Result, SyncError};

const MDNS_SERVICE_TYPE: &str = "_shardnote._udp.local.";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiscoveredPeer {
    pub node_id: String,
    pub device_name: String,
    pub addrs: Vec<SocketAddr>,
}

pub struct LanDiscovery {
    daemon: ServiceDaemon,
    peers: Arc<Mutex<HashMap<String, DiscoveredPeer>>>,
}

impl LanDiscovery {
    pub fn start(local_node_id: &str, device_name: &str, port: u16) -> Result<Self> {
        let daemon = ServiceDaemon::new()
            .map_err(|e| SyncError::Discovery(format!("mDNS daemon start failed: {e}")))?;

        let short_id: String = local_node_id.chars().take(12).collect();
        let instance_name = format!("shardnote-{short_id}");
        let host_name = format!("{instance_name}.local.");
        let props = [("node_id", local_node_id), ("device", device_name)];

        let service_info =
            ServiceInfo::new(MDNS_SERVICE_TYPE, &instance_name, &host_name, "", port, &props[..])
                .map_err(|e| SyncError::Discovery(format!("mDNS service info error: {e}")))?
                .enable_addr_auto();

        daemon
            .register(service_info)
            .map_err(|e| SyncError::Discovery(format!("mDNS register error: {e}")))?;

        let receiver = daemon
            .browse(MDNS_SERVICE_TYPE)
            .map_err(|e| SyncError::Discovery(format!("mDNS browse error: {e}")))?;

        let peers = Arc::new(Mutex::new(HashMap::new()));
        let peers_bg = Arc::clone(&peers);
        let own_id = local_node_id.to_string();

        std::thread::Builder::new()
            .name("shardnote-mdns".into())
            .spawn(move || {
                while let Ok(event) = receiver.recv() {
                    match event {
                        ServiceEvent::ServiceResolved(info) => {
                            let Some(node_id) = info.get_property_val_str("node_id") else {
                                continue;
                            };
                            if node_id == own_id {
                                continue;
                            }
                            let device_name = info
                                .get_property_val_str("device")
                                .unwrap_or("Urządzenie LAN")
                                .to_string();
                            let port = info.get_port();
                            let addrs: Vec<SocketAddr> = info
                                .get_addresses()
                                .iter()
                                .map(|ip| SocketAddr::new(*ip, port))
                                .collect();
                            if !addrs.is_empty() {
                                if let Ok(mut guard) = peers_bg.lock() {
                                    guard.insert(
                                        node_id.to_string(),
                                        DiscoveredPeer {
                                            node_id: node_id.to_string(),
                                            device_name,
                                            addrs,
                                        },
                                    );
                                }
                            }
                        }
                        ServiceEvent::ServiceRemoved(_, fullname) => {
                            if let Ok(mut guard) = peers_bg.lock() {
                                guard.retain(|k, _| {
                                    let prefix: String = k.chars().take(12).collect();
                                    !fullname.contains(&prefix)
                                });
                            }
                        }
                        _ => {}
                    }
                }
            })
            .map_err(|e| SyncError::Discovery(e.to_string()))?;

        Ok(Self { daemon, peers })
    }

    pub fn discovered_peers(&self) -> Vec<DiscoveredPeer> {
        self.peers
            .lock()
            .map(|g| g.values().cloned().collect())
            .unwrap_or_default()
    }
}

impl Drop for LanDiscovery {
    fn drop(&mut self) {
        let _ = self.daemon.shutdown();
    }
}
