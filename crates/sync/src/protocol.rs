use std::collections::HashMap;
use std::net::SocketAddr;

use iroh::endpoint::{RecvStream, SendStream};
use serde::{Deserialize, Serialize};
use shardnote_core::{Attachment, Note, PairedPeerRecord, SyncDigest};
use uuid::Uuid;

use crate::error::{Result, SyncError};

pub const SHARDNOTE_ALPN: &[u8] = b"shardnote/sync/1";
const PROTOCOL_VERSION: u16 = 1;
const MAX_FRAME_BYTES: usize = 64 * 1024 * 1024;

pub trait SyncStore: Send + Sync {
    fn device_name(&self) -> String;
    fn list_digests(&self) -> Result<Vec<SyncDigest>>;
    fn load_note(&self, id: Uuid) -> Result<Option<Note>>;
    fn apply_synced_note(&self, note: Note) -> Result<bool>;
    fn load_attachment(&self, att: &Attachment) -> Result<Option<Vec<u8>>>;
    fn store_attachment(&self, att: &Attachment, bytes: &[u8]) -> Result<()>;
    fn peer_secret(&self, remote_node_id: &str) -> Option<[u8; 32]>;
    fn local_pairing_secret(&self) -> [u8; 32];
    fn register_paired_peer(&self, peer: PairedPeerRecord) -> Result<()>;
}

#[derive(Debug, Serialize, Deserialize)]
pub enum WireMessage {
    Hello {
        protocol_version: u16,
        node_id: String,
        device_name: String,
        auth_mac: [u8; 32],
        direct_addrs: Vec<SocketAddr>,
    },
    AuthAck {
        accepted: bool,
        device_name: String,
        auth_mac: [u8; 32],
    },
    Digests(Vec<SyncDigest>),
    RequestNotes(Vec<Uuid>),
    NotesBatch {
        notes: Vec<Note>,
        attachments: Vec<(Attachment, Vec<u8>)>,
    },
    Done,
}

pub fn compute_auth_mac(secret: &[u8; 32], initiator_id: &str, responder_id: &str) -> [u8; 32] {
    let mut hasher = blake3::Hasher::new_keyed(secret);
    hasher.update(b"shardnote-p2p-auth-v1");
    hasher.update(initiator_id.as_bytes());
    hasher.update(&[0]);
    hasher.update(responder_id.as_bytes());
    *hasher.finalize().as_bytes()
}

pub fn constant_time_eq_32(a: &[u8; 32], b: &[u8; 32]) -> bool {
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

pub async fn write_frame(send: &mut SendStream, msg: &WireMessage) -> Result<()> {
    let payload = bincode::serialize(msg)?;
    if payload.len() > MAX_FRAME_BYTES {
        return Err(SyncError::Protocol("Frame exceeds 64 MiB limit".into()));
    }
    let len = (payload.len() as u32).to_be_bytes();
    send.write_all(&len)
        .await
        .map_err(|e| SyncError::Transport(e.to_string()))?;
    send.write_all(&payload)
        .await
        .map_err(|e| SyncError::Transport(e.to_string()))?;
    Ok(())
}

pub async fn read_frame(recv: &mut RecvStream) -> Result<WireMessage> {
    let mut len_buf = [0u8; 4];
    recv.read_exact(&mut len_buf)
        .await
        .map_err(|e| SyncError::Transport(e.to_string()))?;
    let len = u32::from_be_bytes(len_buf) as usize;
    if len > MAX_FRAME_BYTES {
        return Err(SyncError::Protocol("Incoming frame too large".into()));
    }
    let mut buf = vec![0u8; len];
    recv.read_exact(&mut buf)
        .await
        .map_err(|e| SyncError::Transport(e.to_string()))?;
    Ok(bincode::deserialize(&buf)?)
}

pub fn diff_missing_or_newer(local: &[SyncDigest], remote: &[SyncDigest]) -> Vec<Uuid> {
    let local_map: HashMap<Uuid, &SyncDigest> = local.iter().map(|d| (d.id, d)).collect();
    let mut wanted = Vec::new();
    for rd in remote {
        match local_map.get(&rd.id) {
            None => wanted.push(rd.id),
            Some(ld) if ld.superseded_by(rd) => wanted.push(rd.id),
            _ => {}
        }
    }
    wanted
}

pub async fn run_initiator_session(
    send: &mut SendStream,
    recv: &mut RecvStream,
    local_node_id: &str,
    local_addrs: Vec<SocketAddr>,
    remote_node_id: &str,
    shared_secret: [u8; 32],
    store: &dyn SyncStore,
) -> Result<(usize, usize)> {
    let auth_mac = compute_auth_mac(&shared_secret, local_node_id, remote_node_id);
    write_frame(
        send,
        &WireMessage::Hello {
            protocol_version: PROTOCOL_VERSION,
            node_id: local_node_id.to_string(),
            device_name: store.device_name(),
            auth_mac,
            direct_addrs: local_addrs,
        },
    )
    .await?;

    match read_frame(recv).await? {
        WireMessage::AuthAck {
            accepted,
            auth_mac: ack_mac,
            ..
        } => {
            let expected = compute_auth_mac(&shared_secret, remote_node_id, local_node_id);
            if !accepted || !constant_time_eq_32(&ack_mac, &expected) {
                return Err(SyncError::AuthFailed(remote_node_id.to_string()));
            }
        }
        _ => return Err(SyncError::Protocol("Expected AuthAck".into())),
    }

    let local_digests = store.list_digests()?;
    write_frame(send, &WireMessage::Digests(local_digests.clone())).await?;

    let remote_digests = match read_frame(recv).await? {
        WireMessage::Digests(d) => d,
        _ => return Err(SyncError::Protocol("Expected Digests".into())),
    };

    let wanted = diff_missing_or_newer(&local_digests, &remote_digests);
    write_frame(send, &WireMessage::RequestNotes(wanted)).await?;

    let remote_wants = match read_frame(recv).await? {
        WireMessage::RequestNotes(ids) => ids,
        _ => return Err(SyncError::Protocol("Expected RequestNotes".into())),
    };

    let (push_notes, push_atts) = collect_notes_and_attachments(&remote_wants, store)?;
    let pushed = push_notes.len();
    write_frame(
        send,
        &WireMessage::NotesBatch {
            notes: push_notes,
            attachments: push_atts,
        },
    )
    .await?;

    let mut pulled = 0usize;
    match read_frame(recv).await? {
        WireMessage::NotesBatch { notes, attachments } => {
            for (att, bytes) in attachments {
                let _ = store.store_attachment(&att, &bytes);
            }
            for note in notes {
                if store.apply_synced_note(note)? {
                    pulled += 1;
                }
            }
        }
        _ => return Err(SyncError::Protocol("Expected NotesBatch".into())),
    }

    write_frame(send, &WireMessage::Done).await?;
    let _ = read_frame(recv).await;
    let _ = send.finish();

    Ok((pulled, pushed))
}

pub async fn run_responder_session(
    send: &mut SendStream,
    recv: &mut RecvStream,
    local_node_id: &str,
    verified_remote_node_id: &str,
    store: &dyn SyncStore,
) -> Result<(String, usize, usize)> {
    let (remote_name, matched_secret, remote_addrs) = match read_frame(recv).await? {
        WireMessage::Hello {
            protocol_version,
            node_id,
            device_name,
            auth_mac,
            direct_addrs,
        } => {
            if protocol_version != PROTOCOL_VERSION || node_id != verified_remote_node_id {
                return Err(SyncError::AuthFailed(verified_remote_node_id.to_string()));
            }
            let existing_secret = store.peer_secret(verified_remote_node_id);
            let pairing_secret = store.local_pairing_secret();

            let matched = if let Some(sec) = existing_secret {
                let exp = compute_auth_mac(&sec, verified_remote_node_id, local_node_id);
                if constant_time_eq_32(&auth_mac, &exp) {
                    Some((sec, false))
                } else {
                    None
                }
            } else {
                None
            }
            .or_else(|| {
                let exp = compute_auth_mac(&pairing_secret, verified_remote_node_id, local_node_id);
                if constant_time_eq_32(&auth_mac, &exp) {
                    Some((pairing_secret, true))
                } else {
                    None
                }
            });

            match matched {
                Some((sec, is_new_pairing)) => {
                    if is_new_pairing {
                        let _ = store.register_paired_peer(PairedPeerRecord {
                            node_id: verified_remote_node_id.to_string(),
                            device_name: device_name.clone(),
                            direct_addrs: direct_addrs.iter().map(|a| a.to_string()).collect(),
                            shared_secret: sec,
                            last_synced_at: Some(chrono::Utc::now()),
                        });
                    }
                    (device_name, sec, direct_addrs)
                }
                None => {
                    let _ = write_frame(
                        send,
                        &WireMessage::AuthAck {
                            accepted: false,
                            device_name: store.device_name(),
                            auth_mac: [0u8; 32],
                        },
                    )
                    .await;
                    return Err(SyncError::AuthFailed(verified_remote_node_id.to_string()));
                }
            }
        }
        _ => return Err(SyncError::Protocol("Expected Hello".into())),
    };
    let _ = remote_addrs;

    let ack_mac = compute_auth_mac(&matched_secret, local_node_id, verified_remote_node_id);
    write_frame(
        send,
        &WireMessage::AuthAck {
            accepted: true,
            device_name: store.device_name(),
            auth_mac: ack_mac,
        },
    )
    .await?;

    let remote_digests = match read_frame(recv).await? {
        WireMessage::Digests(d) => d,
        _ => return Err(SyncError::Protocol("Expected Digests".into())),
    };

    let local_digests = store.list_digests()?;
    write_frame(send, &WireMessage::Digests(local_digests.clone())).await?;

    let remote_wants = match read_frame(recv).await? {
        WireMessage::RequestNotes(ids) => ids,
        _ => return Err(SyncError::Protocol("Expected RequestNotes".into())),
    };

    let local_wants = diff_missing_or_newer(&local_digests, &remote_digests);
    write_frame(send, &WireMessage::RequestNotes(local_wants)).await?;

    let mut pulled = 0usize;
    match read_frame(recv).await? {
        WireMessage::NotesBatch { notes, attachments } => {
            for (att, bytes) in attachments {
                let _ = store.store_attachment(&att, &bytes);
            }
            for note in notes {
                if store.apply_synced_note(note)? {
                    pulled += 1;
                }
            }
        }
        _ => return Err(SyncError::Protocol("Expected NotesBatch".into())),
    }

    let (push_notes, push_atts) = collect_notes_and_attachments(&remote_wants, store)?;
    let pushed = push_notes.len();
    write_frame(
        send,
        &WireMessage::NotesBatch {
            notes: push_notes,
            attachments: push_atts,
        },
    )
    .await?;

    let _ = read_frame(recv).await;
    write_frame(send, &WireMessage::Done).await?;
    let _ = send.finish();

    Ok((remote_name, pulled, pushed))
}

fn collect_notes_and_attachments(
    ids: &[Uuid],
    store: &dyn SyncStore,
) -> Result<(Vec<Note>, Vec<(Attachment, Vec<u8>)>)> {
    let mut notes = Vec::new();
    let mut attachments = Vec::new();
    for id in ids {
        if let Some(note) = store.load_note(*id)? {
            for att in &note.attachments {
                if let Some(bytes) = store.load_attachment(att)? {
                    attachments.push((att.clone(), bytes));
                }
            }
            notes.push(note);
        }
    }
    Ok((notes, attachments))
}
