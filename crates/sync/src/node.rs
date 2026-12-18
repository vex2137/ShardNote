use std::collections::BTreeSet;
use std::net::SocketAddr;
use std::str::FromStr;
use std::sync::Arc;

use iroh::{Endpoint, NodeAddr, NodeId, RelayMode, SecretKey};
use shardnote_core::PairedPeerRecord;
use tokio::sync::broadcast;
use tokio::task::JoinHandle;

use crate::discovery::{DiscoveredPeer, LanDiscovery};
use crate::error::{Result, SyncError};
use crate::protocol::{
    run_initiator_session, run_responder_session, SyncStore, SHARDNOTE_ALPN,
};
use crate::ticket::PairingTicket;

#[derive(Debug, Clone)]
pub struct SyncSummary {
    pub peer_name: String,
    pub peer_node_id: String,
    pub pulled: usize,
    pub pushed: usize,
}

#[derive(Debug, Clone)]
pub enum SyncEvent {
    Started { node_id: String },
    Synced(SyncSummary),
    Error(String),
}

pub struct SyncNode {
    endpoint: Endpoint,
    store: Arc<dyn SyncStore>,
    discovery: Option<LanDiscovery>,
    events_tx: broadcast::Sender<SyncEvent>,
    accept_task: JoinHandle<()>,
}

impl SyncNode {
    pub async fn start(
        secret_key_bytes: [u8; 32],
        store: Arc<dyn SyncStore>,
        enable_mdns: bool,
    ) -> Result<Self> {
        let secret_key = SecretKey::from_bytes(&secret_key_bytes);

        // Strictly zero-cloud P2P: RelayMode::Disabled ensures traffic stays direct over QUIC/TLS 1.3.
        let endpoint = Endpoint::builder()
            .secret_key(secret_key)
            .alpns(vec![SHARDNOTE_ALPN.to_vec()])
            .relay_mode(RelayMode::Disabled)
            .bind()
            .await
            .map_err(|e| SyncError::Transport(format!("iroh bind failed: {e}")))?;

        let local_node_id = endpoint.node_id().to_string();
        let (events_tx, _) = broadcast::channel(64);
        let _ = events_tx.send(SyncEvent::Started {
            node_id: local_node_id.clone(),
        });

        let port = endpoint.bound_sockets().0.port();
        let discovery = if enable_mdns {
            LanDiscovery::start(&local_node_id, &store.device_name(), port).ok()
        } else {
            None
        };

        let ep_bg = endpoint.clone();
        let store_bg = Arc::clone(&store);
        let tx_bg = events_tx.clone();
        let local_id_bg = local_node_id.clone();

        let accept_task = tokio::spawn(async move {
            while let Some(incoming) = ep_bg.accept().await {
                let store_conn = Arc::clone(&store_bg);
                let tx_conn = tx_bg.clone();
                let local_id = local_id_bg.clone();
                tokio::spawn(async move {
                    let conn = match incoming.await {
                        Ok(c) => c,
                        Err(e) => {
                            let _ = tx_conn.send(SyncEvent::Error(format!(
                                "Błąd połączenia przychodzącego: {e}"
                            )));
                            return;
                        }
                    };
                    let remote_id = match conn.remote_node_id() {
                        Ok(id) => id.to_string(),
                        Err(e) => {
                            let _ = tx_conn.send(SyncEvent::Error(e.to_string()));
                            return;
                        }
                    };
                    let (mut send, mut recv) = match conn.accept_bi().await {
                        Ok(pair) => pair,
                        Err(e) => {
                            let _ = tx_conn.send(SyncEvent::Error(e.to_string()));
                            return;
                        }
                    };
                    match run_responder_session(
                        &mut send,
                        &mut recv,
                        &local_id,
                        &remote_id,
                        store_conn.as_ref(),
                    )
                    .await
                    {
                        Ok((peer_name, pulled, pushed)) => {
                            let _ = tx_conn.send(SyncEvent::Synced(SyncSummary {
                                peer_name,
                                peer_node_id: remote_id,
                                pulled,
                                pushed,
                            }));
                        }
                        Err(e) => {
                            let _ = tx_conn.send(SyncEvent::Error(format!(
                                "Sync z {remote_id} nie powiódł się: {e}"
                            )));
                        }
                    }
                });
            }
        });

        Ok(Self {
            endpoint,
            store,
            discovery,
            events_tx,
            accept_task,
        })
    }

    pub fn node_id(&self) -> String {
        self.endpoint.node_id().to_string()
    }

    pub fn subscribe(&self) -> broadcast::Receiver<SyncEvent> {
        self.events_tx.subscribe()
    }

    pub fn discovered_lan_peers(&self) -> Vec<DiscoveredPeer> {
        self.discovery
            .as_ref()
            .map(|d| d.discovered_peers())
            .unwrap_or_default()
    }

    pub async fn local_direct_addrs(&self) -> Vec<SocketAddr> {
        let mut addrs = Vec::new();
        if let Ok(na) = self.endpoint.node_addr().await {
            addrs.extend(na.direct_addresses.into_iter());
        }
        if addrs.is_empty() {
            let (v4, v6) = self.endpoint.bound_sockets();
            addrs.push(v4);
            if let Some(v6_addr) = v6 {
                addrs.push(v6_addr);
            }
        }
        addrs
    }

    pub async fn create_pairing_ticket(&self) -> Result<PairingTicket> {
        let addrs = self.local_direct_addrs().await;
        Ok(PairingTicket::new(
            self.node_id(),
            self.store.device_name(),
            addrs,
            self.store.local_pairing_secret(),
        ))
    }

    pub async fn sync_with_peer(&self, peer: &PairedPeerRecord) -> Result<SyncSummary> {
        let node_id = NodeId::from_str(&peer.node_id)
            .map_err(|e| SyncError::InvalidTicket(format!("Niepoprawny NodeId: {e}")))?;

        let mut addrs: BTreeSet<SocketAddr> = peer
            .direct_addrs
            .iter()
            .filter_map(|s| s.parse::<SocketAddr>().ok())
            .collect();

        // Supplement with fresh LAN mDNS addresses if discovered locally.
        for dp in self.discovered_lan_peers() {
            if dp.node_id == peer.node_id {
                addrs.extend(dp.addrs);
            }
        }

        if addrs.is_empty() {
            return Err(SyncError::Transport(
                "Brak bezpośredniego adresu sieciowego dla urządzenia".into(),
            ));
        }

        let node_addr = NodeAddr::from_parts(node_id, None, addrs);
        let conn = self
            .endpoint
            .connect(node_addr, SHARDNOTE_ALPN)
            .await
            .map_err(|e| SyncError::Transport(format!("Nie udało się połączyć z peerem: {e}")))?;

        let (mut send, mut recv) = conn
            .open_bi()
            .await
            .map_err(|e| SyncError::Transport(e.to_string()))?;

        let local_addrs = self.local_direct_addrs().await;
        let (pulled, pushed) = run_initiator_session(
            &mut send,
            &mut recv,
            &self.node_id(),
            local_addrs,
            &peer.node_id,
            peer.shared_secret,
            self.store.as_ref(),
        )
        .await?;

        let summary = SyncSummary {
            peer_name: peer.device_name.clone(),
            peer_node_id: peer.node_id.clone(),
            pulled,
            pushed,
        };
        let _ = self.events_tx.send(SyncEvent::Synced(summary.clone()));
        Ok(summary)
    }

    pub async fn shutdown(self) {
        self.accept_task.abort();
        self.endpoint.close().await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use shardnote_core::{Attachment, Note, SyncDigest};
    use std::collections::HashMap;
    use std::sync::Mutex;
    use uuid::Uuid;

    struct MemStore {
        name: String,
        pairing_secret: [u8; 32],
        notes: Mutex<HashMap<Uuid, Note>>,
        peers: Mutex<HashMap<String, PairedPeerRecord>>,
    }

    impl MemStore {
        fn new(name: &str, secret: [u8; 32]) -> Self {
            Self {
                name: name.into(),
                pairing_secret: secret,
                notes: Mutex::new(HashMap::new()),
                peers: Mutex::new(HashMap::new()),
            }
        }
    }

    impl SyncStore for MemStore {
        fn device_name(&self) -> String {
            self.name.clone()
        }
        fn list_digests(&self) -> Result<Vec<SyncDigest>> {
            Ok(self
                .notes
                .lock()
                .unwrap()
                .values()
                .map(|n| n.digest())
                .collect())
        }
        fn load_note(&self, id: Uuid) -> Result<Option<Note>> {
            Ok(self.notes.lock().unwrap().get(&id).cloned())
        }
        fn apply_synced_note(&self, note: Note) -> Result<bool> {
            let mut map = self.notes.lock().unwrap();
            if let Some(existing) = map.get(&note.id) {
                if !existing.digest().superseded_by(&note.digest()) {
                    return Ok(false);
                }
            }
            map.insert(note.id, note);
            Ok(true)
        }
        fn load_attachment(&self, _att: &Attachment) -> Result<Option<Vec<u8>>> {
            Ok(None)
        }
        fn store_attachment(&self, _att: &Attachment, _bytes: &[u8]) -> Result<()> {
            Ok(())
        }
        fn peer_secret(&self, remote_node_id: &str) -> Option<[u8; 32]> {
            self.peers
                .lock()
                .unwrap()
                .get(remote_node_id)
                .map(|p| p.shared_secret)
        }
        fn local_pairing_secret(&self) -> [u8; 32] {
            self.pairing_secret
        }
        fn register_paired_peer(&self, peer: PairedPeerRecord) -> Result<()> {
            self.peers
                .lock()
                .unwrap()
                .insert(peer.node_id.clone(), peer);
            Ok(())
        }
    }

    #[tokio::test]
    async fn end_to_end_p2p_quic_sync_between_two_nodes() {
        let store_a = Arc::new(MemStore::new("CachyOS", [11u8; 32]));
        let store_b = Arc::new(MemStore::new("POCO-X7-Pro", [22u8; 32]));

        let mut note_a = Note::new_markdown("Notatka z CachyOS", "dev-a");
        note_a.body = "Zsynchronizowana bezpośrednio przez iroh QUIC".into();
        note_a.recompute_hash();
        store_a.notes.lock().unwrap().insert(note_a.id, note_a.clone());

        let mut note_b = Note::new_markdown("Notatka z POCO", "dev-b");
        note_b.body = "Wpis z telefonu Android".into();
        note_b.recompute_hash();
        store_b.notes.lock().unwrap().insert(note_b.id, note_b.clone());

        let node_a = SyncNode::start([1u8; 32], store_a.clone(), false)
            .await
            .unwrap();
        let node_b = SyncNode::start([2u8; 32], store_b.clone(), false)
            .await
            .unwrap();

        let mut ticket_a = node_a.create_pairing_ticket().await.unwrap();
        // Ensure loopback address is present for deterministic CI tests.
        let port_a = node_a.endpoint.bound_sockets().0.port();
        ticket_a
            .direct_addrs
            .push(SocketAddr::from(([127, 0, 0, 1], port_a)));

        let encoded = ticket_a.encode().unwrap();
        let decoded = PairingTicket::decode(&encoded).unwrap();
        let peer_a = decoded.to_peer_record();

        let summary = node_b.sync_with_peer(&peer_a).await.unwrap();
        assert_eq!(summary.pulled, 1);
        assert_eq!(summary.pushed, 1);

        assert!(store_a.notes.lock().unwrap().contains_key(&note_b.id));
        assert!(store_b.notes.lock().unwrap().contains_key(&note_a.id));

        node_a.shutdown().await;
        node_b.shutdown().await;
    }
}
