use std::net::SocketAddr;

use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use serde::{Deserialize, Serialize};
use shardnote_core::PairedPeerRecord;

use crate::error::{Result, SyncError};

const TICKET_PREFIX: &str = "shardnote://v1/";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PairingTicket {
    pub version: u8,
    pub node_id: String,
    pub device_name: String,
    pub direct_addrs: Vec<SocketAddr>,
    pub shared_secret: [u8; 32],
}

impl PairingTicket {
    pub fn new(
        node_id: String,
        device_name: String,
        direct_addrs: Vec<SocketAddr>,
        shared_secret: [u8; 32],
    ) -> Self {
        Self {
            version: 1,
            node_id,
            device_name,
            direct_addrs,
            shared_secret,
        }
    }

    pub fn encode(&self) -> Result<String> {
        let bytes = bincode::serialize(self)?;
        Ok(format!("{TICKET_PREFIX}{}", URL_SAFE_NO_PAD.encode(bytes)))
    }

    pub fn decode(raw: &str) -> Result<Self> {
        let trimmed = raw.trim();
        let payload = trimmed
            .strip_prefix(TICKET_PREFIX)
            .ok_or_else(|| SyncError::InvalidTicket("Brak prefiksu shardnote://v1/".into()))?;
        let bytes = URL_SAFE_NO_PAD
            .decode(payload)
            .map_err(|e| SyncError::InvalidTicket(format!("Błąd base64: {e}")))?;
        let ticket: Self = bincode::deserialize(&bytes)
            .map_err(|e| SyncError::InvalidTicket(format!("Błąd dekodowania: {e}")))?;
        if ticket.version != 1 {
            return Err(SyncError::InvalidTicket(format!(
                "Nieobsługiwana wersja ticketu: {}",
                ticket.version
            )));
        }
        if ticket.node_id.is_empty() {
            return Err(SyncError::InvalidTicket("Pusty NodeId".into()));
        }
        Ok(ticket)
    }

    pub fn to_peer_record(&self) -> PairedPeerRecord {
        PairedPeerRecord {
            node_id: self.node_id.clone(),
            device_name: self.device_name.clone(),
            direct_addrs: self.direct_addrs.iter().map(|a| a.to_string()).collect(),
            shared_secret: self.shared_secret,
            last_synced_at: None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ticket_encode_decode_roundtrip() {
        let ticket = PairingTicket::new(
            "abc123nodeid".into(),
            "CachyOS-Desktop".into(),
            vec!["192.168.1.42:41999".parse().unwrap()],
            [7u8; 32],
        );
        let encoded = ticket.encode().unwrap();
        assert!(encoded.starts_with("shardnote://v1/"));
        let decoded = PairingTicket::decode(&encoded).unwrap();
        assert_eq!(ticket, decoded);
    }
}
