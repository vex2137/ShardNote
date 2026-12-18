use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

use chrono::{DateTime, Utc};
use rusqlite::{params, Connection};
use uuid::Uuid;
use zeroize::Zeroizing;

use crate::crypto::{
    self, LockedNoteEnvelope, SecretKeyBytes, VaultEnvelope, ENVELOPE_MAGIC_LOCKED,
    ENVELOPE_MAGIC_VAULT,
};
use crate::error::{CoreError, Result};
use crate::markdown::{extract_wikilinks, rewrite_wikilinks, BacklinkEntry};
use crate::model::{
    AppConfig, Attachment, CanvasDoc, Note, NoteKind, NoteMetadata, PairedPeerRecord, StorageMode,
    SyncDigest,
};

pub struct Storage {
    root_dir: PathBuf,
    config: AppConfig,
    conn: Connection,
    vault_key: Option<SecretKeyBytes>,
    unlocked_note_keys: HashMap<Uuid, (SecretKeyBytes, [u8; 16], [u8; 32])>,
}

impl Storage {
    pub fn default_data_dir() -> PathBuf {
        if let Ok(custom) = std::env::var("SHARDNOTE_DATA_DIR") {
            return PathBuf::from(custom);
        }
        if let Some(proj) = directories::ProjectDirs::from("dev", "shardnote", "ShardNote") {
            return proj.data_local_dir().to_path_buf();
        }
        PathBuf::from("./shardnote_data")
    }

    pub fn open(root_dir: impl AsRef<Path>) -> Result<Self> {
        let root_dir = root_dir.as_ref().to_path_buf();
        fs::create_dir_all(root_dir.join("notes"))?;
        fs::create_dir_all(root_dir.join("attachments"))?;

        let config_path = root_dir.join("config.json");
        let config: AppConfig = if config_path.exists() {
            let raw = fs::read_to_string(&config_path)?;
            serde_json::from_str(&raw)?
        } else {
            let cfg = AppConfig::default();
            fs::write(&config_path, serde_json::to_string_pretty(&cfg)?)?;
            cfg
        };

        let conn = Self::open_index(&root_dir, config.storage_mode)?;

        let mut storage = Self {
            root_dir,
            config,
            conn,
            vault_key: None,
            unlocked_note_keys: HashMap::new(),
        };

        if !storage.is_locked() {
            storage.rebuild_index()?;
        }

        Ok(storage)
    }

    fn open_index(root_dir: &Path, mode: StorageMode) -> Result<Connection> {
        let conn = match mode {
            StorageMode::PlainFiles => Connection::open(root_dir.join("index.db"))?,
            StorageMode::EncryptedVault => {
                // Keep zero plaintext on disk in EncryptedVault mode by keeping FTS5 purely in RAM.
                let disk_index = root_dir.join("index.db");
                if disk_index.exists() {
                    let _ = fs::remove_file(&disk_index);
                }
                Connection::open_in_memory()?
            }
        };
        Self::init_schema(&conn)?;
        Ok(conn)
    }

    fn init_schema(conn: &Connection) -> Result<()> {
        conn.execute_batch(
            r#"
            CREATE TABLE IF NOT EXISTS notes_meta (
                id TEXT PRIMARY KEY,
                title TEXT NOT NULL,
                preview TEXT NOT NULL,
                tags_json TEXT NOT NULL,
                kind TEXT NOT NULL,
                created_at TEXT NOT NULL,
                updated_at TEXT NOT NULL,
                content_hash TEXT NOT NULL,
                lamport_clock INTEGER NOT NULL,
                origin_device TEXT NOT NULL,
                deleted INTEGER NOT NULL,
                locked INTEGER NOT NULL,
                encrypted INTEGER NOT NULL,
                pinned INTEGER NOT NULL DEFAULT 0,
                links_json TEXT NOT NULL DEFAULT '[]',
                checklist_done INTEGER NOT NULL,
                checklist_total INTEGER NOT NULL
            );

            CREATE VIRTUAL TABLE IF NOT EXISTS notes_fts USING fts5(
                id UNINDEXED,
                title,
                body,
                tags,
                checklist_text,
                tokenize='unicode61'
            );
            "#,
        )?;
        // Idempotent schema migrations for pre-existing local index.db files.
        let _ = conn.execute(
            "ALTER TABLE notes_meta ADD COLUMN pinned INTEGER NOT NULL DEFAULT 0",
            [],
        );
        let _ = conn.execute(
            "ALTER TABLE notes_meta ADD COLUMN links_json TEXT NOT NULL DEFAULT '[]'",
            [],
        );
        Ok(())
    }

    pub fn root_dir(&self) -> &Path {
        &self.root_dir
    }

    pub fn config(&self) -> &AppConfig {
        &self.config
    }

    pub fn config_mut(&mut self) -> &mut AppConfig {
        &mut self.config
    }

    pub fn save_config(&self) -> Result<()> {
        let path = self.root_dir.join("config.json");
        fs::write(path, serde_json::to_string_pretty(&self.config)?)?;
        Ok(())
    }

    pub fn get_or_init_sync_secret_key(&mut self) -> Result<[u8; 32]> {
        if let Some(key) = self.config.sync_secret_key {
            return Ok(key);
        }
        let key = crypto::generate_random_secret_32();
        self.config.sync_secret_key = Some(key);
        self.save_config()?;
        Ok(key)
    }

    pub fn upsert_paired_peer(&mut self, peer: PairedPeerRecord) -> Result<()> {
        if let Some(existing) = self
            .config
            .paired_peers
            .iter_mut()
            .find(|p| p.node_id == peer.node_id)
        {
            *existing = peer;
        } else {
            self.config.paired_peers.push(peer);
        }
        self.save_config()
    }

    pub fn remove_paired_peer(&mut self, node_id: &str) -> Result<()> {
        self.config.paired_peers.retain(|p| p.node_id != node_id);
        self.save_config()
    }

    pub fn is_locked(&self) -> bool {
        (self.config.app_lock_enabled || self.config.storage_mode == StorageMode::EncryptedVault)
            && self.vault_key.is_none()
    }

    pub fn has_master_password(&self) -> bool {
        self.config.vault_salt.is_some() && self.config.vault_verifier.is_some()
    }

    pub fn unlock_vault(&mut self, password: &str) -> Result<()> {
        let password_z = Zeroizing::new(password.as_bytes().to_vec());
        let salt = self
            .config
            .vault_salt
            .ok_or_else(|| CoreError::InvalidData("Master password not configured".into()))?;
        let verifier = self
            .config
            .vault_verifier
            .ok_or_else(|| CoreError::InvalidData("Master verifier missing".into()))?;

        let key = crypto::derive_key(&password_z, &salt)?;
        if !crypto::verify_key(&key, &verifier) {
            return Err(CoreError::InvalidPassword);
        }

        self.vault_key = Some(key);
        self.rebuild_index()?;
        Ok(())
    }

    pub fn lock_vault(&mut self) {
        self.vault_key = None;
        self.unlocked_note_keys.clear();
        if self.config.storage_mode == StorageMode::EncryptedVault {
            if let Ok(mem) = Connection::open_in_memory() {
                if Self::init_schema(&mem).is_ok() {
                    self.conn = mem;
                }
            }
        }
    }

    pub fn set_master_password(&mut self, password: &str) -> Result<()> {
        if password.is_empty() {
            return Err(CoreError::InvalidData(
                "Hasło nie może być puste".into(),
            ));
        }
        let password_z = Zeroizing::new(password.as_bytes().to_vec());
        let salt = crypto::generate_salt();
        let key = crypto::derive_key(&password_z, &salt)?;
        let verifier = crypto::compute_verifier(&key);

        let old_mode = self.config.storage_mode;
        let existing_notes = if !self.is_locked() {
            self.load_all_unencrypted_notes()?
        } else {
            Vec::new()
        };

        self.config.vault_salt = Some(salt);
        self.config.vault_verifier = Some(verifier);
        self.vault_key = Some(key);
        self.save_config()?;

        if old_mode == StorageMode::EncryptedVault {
            for note in existing_notes {
                self.write_note_to_disk(&note)?;
            }
        }
        Ok(())
    }

    pub fn enable_app_lock(&mut self, password: &str) -> Result<()> {
        if !self.has_master_password() {
            self.set_master_password(password)?;
        } else if self.vault_key.is_none() {
            self.unlock_vault(password)?;
        }
        self.config.app_lock_enabled = true;
        self.save_config()
    }

    pub fn disable_app_lock(&mut self, current_password: &str) -> Result<()> {
        if self.has_master_password() {
            self.unlock_vault(current_password)?;
        }
        self.config.app_lock_enabled = false;
        self.save_config()
    }

    /// Switches between PlainFiles (.md + .canvas.bin) and EncryptedVault (.snenc), migrating notes.
    pub fn set_storage_mode(&mut self, target: StorageMode, password: Option<&str>) -> Result<()> {
        if self.config.storage_mode == target {
            return Ok(());
        }
        if self.is_locked() {
            return Err(CoreError::VaultLocked);
        }

        if target == StorageMode::EncryptedVault {
            if let Some(pwd) = password {
                if !pwd.is_empty() {
                    self.set_master_password(pwd)?;
                }
            }
            if self.vault_key.is_none() {
                return Err(CoreError::InvalidData(
                    "Wymagane hasło główne do włączenia szyfrowanego Vaulta".into(),
                ));
            }
        }

        let notes = self.load_all_unencrypted_notes()?;
        let locked_ids = self.list_per_note_locked_ids()?;

        // Clean up old format note files (keep per-note .snlock untouched)
        for note in &notes {
            if !locked_ids.contains(&note.id) {
                self.remove_note_files_except_lock(note.id)?;
            }
        }

        self.config.storage_mode = target;
        self.save_config()?;

        self.conn = Self::open_index(&self.root_dir, target)?;

        for note in &notes {
            if !locked_ids.contains(&note.id) {
                self.write_note_to_disk(note)?;
            }
        }

        self.rebuild_index()?;
        Ok(())
    }

    fn list_per_note_locked_ids(&self) -> Result<Vec<Uuid>> {
        let mut ids = Vec::new();
        for entry in fs::read_dir(self.notes_dir())? {
            let entry = entry?;
            let path = entry.path();
            if path.extension().and_then(|s| s.to_str()) == Some("snlock") {
                if let Some(stem) = path.file_stem().and_then(|s| s.to_str()) {
                    if let Ok(id) = Uuid::parse_str(stem) {
                        ids.push(id);
                    }
                }
            }
        }
        Ok(ids)
    }

    fn load_all_unencrypted_notes(&self) -> Result<Vec<Note>> {
        let mut notes = Vec::new();
        let mut seen = std::collections::HashSet::new();

        for entry in fs::read_dir(self.notes_dir())? {
            let entry = entry?;
            let path = entry.path();
            let ext = path.extension().and_then(|s| s.to_str());
            let stem = match path.file_stem().and_then(|s| s.to_str()) {
                Some(s) => s,
                None => continue,
            };
            let id = match Uuid::parse_str(stem) {
                Ok(u) => u,
                Err(_) => continue,
            };
            if !seen.insert(id) {
                continue;
            }
            match ext {
                Some("md") | Some("snenc") => {
                    if let Ok(note) = self.read_note_from_disk(id) {
                        notes.push(note);
                    }
                }
                _ => {}
            }
        }
        Ok(notes)
    }

    fn notes_dir(&self) -> PathBuf {
        self.root_dir.join("notes")
    }

    fn attachments_dir(&self) -> PathBuf {
        self.root_dir.join("attachments")
    }

    fn md_path(&self, id: Uuid) -> PathBuf {
        self.notes_dir().join(format!("{id}.md"))
    }

    fn canvas_path(&self, id: Uuid) -> PathBuf {
        self.notes_dir().join(format!("{id}.canvas.bin"))
    }

    fn enc_path(&self, id: Uuid) -> PathBuf {
        self.notes_dir().join(format!("{id}.snenc"))
    }

    fn lock_path(&self, id: Uuid) -> PathBuf {
        self.notes_dir().join(format!("{id}.snlock"))
    }

    fn remove_note_files_except_lock(&self, id: Uuid) -> Result<()> {
        for p in [self.md_path(id), self.canvas_path(id), self.enc_path(id)] {
            if p.exists() {
                fs::remove_file(p)?;
            }
        }
        Ok(())
    }

    pub fn save_note(&mut self, note: &mut Note) -> Result<()> {
        if self.is_locked() {
            return Err(CoreError::VaultLocked);
        }
        let dev = self.config.device_id.clone();
        note.touch(&dev);

        if note.locked {
            if let Some((key, salt, verifier)) = self.unlocked_note_keys.get(&note.id).cloned() {
                self.write_per_note_locked(note, &key, salt, verifier)?;
                self.index_note(note, true, false)?;
                return Ok(());
            } else {
                return Err(CoreError::NoteLocked(note.id));
            }
        }

        self.write_note_to_disk(note)?;
        let encrypted = self.config.storage_mode == StorageMode::EncryptedVault;
        self.index_note(note, encrypted, true)?;
        Ok(())
    }

    /// Merges a note received over P2P sync using deterministic LWW-CRDT ordering.
    /// Returns true if the incoming note was accepted and saved.
    pub fn save_synced_note(&mut self, incoming: Note) -> Result<bool> {
        if self.is_locked() {
            return Err(CoreError::VaultLocked);
        }

        if let Some(local_digest) = self.get_digest(incoming.id)? {
            let incoming_digest = incoming.digest();
            if !local_digest.superseded_by(&incoming_digest) {
                return Ok(false);
            }
        }

        // If the incoming note is not locked, write in current storage mode.
        if !incoming.locked {
            if self.lock_path(incoming.id).exists() {
                let _ = fs::remove_file(self.lock_path(incoming.id));
            }
            self.write_note_to_disk(&incoming)?;
            let encrypted = self.config.storage_mode == StorageMode::EncryptedVault;
            self.index_note(&incoming, encrypted, true)?;
            return Ok(true);
        }

        // If locked note already has unlocked key locally, re-encrypt with it; otherwise keep metadata.
        if let Some((key, salt, verifier)) = self.unlocked_note_keys.get(&incoming.id).cloned() {
            self.write_per_note_locked(&incoming, &key, salt, verifier)?;
            self.index_note(&incoming, true, false)?;
            return Ok(true);
        }

        // Store synced payload in vault/plain if unlocked in transit (locked flag preserved).
        self.write_note_to_disk(&incoming)?;
        let encrypted = self.config.storage_mode == StorageMode::EncryptedVault;
        self.index_note(&incoming, encrypted, !incoming.locked)?;
        Ok(true)
    }

    fn write_note_to_disk(&self, note: &Note) -> Result<()> {
        match self.config.storage_mode {
            StorageMode::PlainFiles => {
                let enc = self.enc_path(note.id);
                if enc.exists() {
                    fs::remove_file(enc)?;
                }
                let md = note.to_markdown_string()?;
                fs::write(self.md_path(note.id), md)?;
                if let Some(canvas) = &note.canvas {
                    let bytes = bincode::serialize(canvas)?;
                    fs::write(self.canvas_path(note.id), bytes)?;
                } else if self.canvas_path(note.id).exists() {
                    fs::remove_file(self.canvas_path(note.id))?;
                }
            }
            StorageMode::EncryptedVault => {
                let key = self.vault_key.as_ref().ok_or(CoreError::VaultLocked)?;
                for old in [self.md_path(note.id), self.canvas_path(note.id)] {
                    if old.exists() {
                        fs::remove_file(old)?;
                    }
                }
                let plain = Zeroizing::new(note.to_bincode()?);
                let payload = crypto::encrypt(key, &plain, note.id.as_bytes())?;
                let env = VaultEnvelope {
                    magic: ENVELOPE_MAGIC_VAULT,
                    version: 1,
                    id: note.id,
                    payload,
                };
                let bytes = bincode::serialize(&env)?;
                fs::write(self.enc_path(note.id), bytes)?;
            }
        }
        Ok(())
    }

    fn write_per_note_locked(
        &self,
        note: &Note,
        key: &SecretKeyBytes,
        salt: [u8; 16],
        verifier: [u8; 32],
    ) -> Result<()> {
        self.remove_note_files_except_lock(note.id)?;
        let plain = Zeroizing::new(note.to_bincode()?);
        let payload = crypto::encrypt(key, &plain, note.id.as_bytes())?;
        let env = LockedNoteEnvelope {
            magic: ENVELOPE_MAGIC_LOCKED,
            version: 1,
            header: note.metadata(true),
            salt,
            verifier,
            payload,
        };
        fs::write(self.lock_path(note.id), bincode::serialize(&env)?)?;
        Ok(())
    }

    pub fn load_note(&self, id: Uuid) -> Result<Note> {
        if self.is_locked() {
            return Err(CoreError::VaultLocked);
        }

        let lock_file = self.lock_path(id);
        if lock_file.exists() {
            let (key, _, _) = self
                .unlocked_note_keys
                .get(&id)
                .ok_or(CoreError::NoteLocked(id))?;
            let raw = fs::read(&lock_file)?;
            let env: LockedNoteEnvelope = bincode::deserialize(&raw)?;
            if env.magic != ENVELOPE_MAGIC_LOCKED {
                return Err(CoreError::InvalidData("Invalid locked note magic".into()));
            }
            let plain = crypto::decrypt(key, &env.payload, id.as_bytes())?;
            return Note::from_bincode(&plain);
        }

        self.read_note_from_disk(id)
    }

    fn read_note_from_disk(&self, id: Uuid) -> Result<Note> {
        let enc_file = self.enc_path(id);
        if enc_file.exists() {
            let key = self.vault_key.as_ref().ok_or(CoreError::VaultLocked)?;
            let raw = fs::read(&enc_file)?;
            let env: VaultEnvelope = bincode::deserialize(&raw)?;
            if env.magic != ENVELOPE_MAGIC_VAULT {
                return Err(CoreError::InvalidData("Invalid vault note magic".into()));
            }
            let plain = crypto::decrypt(key, &env.payload, id.as_bytes())?;
            return Note::from_bincode(&plain);
        }

        let md_file = self.md_path(id);
        if md_file.exists() {
            let raw = fs::read_to_string(&md_file)?;
            let canvas = if self.canvas_path(id).exists() {
                let cbytes = fs::read(self.canvas_path(id))?;
                Some(bincode::deserialize::<CanvasDoc>(&cbytes)?)
            } else {
                None
            };
            return Note::from_markdown_string(&raw, canvas);
        }

        Err(CoreError::NotFound(id))
    }

    pub fn lock_note_with_password(&mut self, id: Uuid, password: &str) -> Result<()> {
        if password.is_empty() {
            return Err(CoreError::InvalidData(
                "Hasło notatki nie może być puste".into(),
            ));
        }
        let mut note = self.load_note(id)?;
        let password_z = Zeroizing::new(password.as_bytes().to_vec());
        let salt = crypto::generate_salt();
        let key = crypto::derive_key(&password_z, &salt)?;
        let verifier = crypto::compute_verifier(&key);

        note.locked = true;
        let dev = self.config.device_id.clone();
        note.touch(&dev);

        self.write_per_note_locked(&note, &key, salt, verifier)?;
        self.unlocked_note_keys.remove(&id);
        self.index_note(&note, true, false)?;
        Ok(())
    }

    pub fn unlock_note_with_password(&mut self, id: Uuid, password: &str) -> Result<Note> {
        let lock_file = self.lock_path(id);
        if !lock_file.exists() {
            return self.load_note(id);
        }
        let raw = fs::read(&lock_file)?;
        let env: LockedNoteEnvelope = bincode::deserialize(&raw)?;
        if env.magic != ENVELOPE_MAGIC_LOCKED {
            return Err(CoreError::InvalidData("Invalid locked note magic".into()));
        }

        let password_z = Zeroizing::new(password.as_bytes().to_vec());
        let key = crypto::derive_key(&password_z, &env.salt)?;
        if !crypto::verify_key(&key, &env.verifier) {
            return Err(CoreError::InvalidPassword);
        }

        let plain = crypto::decrypt(&key, &env.payload, id.as_bytes())?;
        let note = Note::from_bincode(&plain)?;
        self.unlocked_note_keys
            .insert(id, (key, env.salt, env.verifier));
        Ok(note)
    }

    pub fn remove_note_password(&mut self, id: Uuid, password: &str) -> Result<()> {
        let mut note = self.unlock_note_with_password(id, password)?;
        note.locked = false;
        self.unlocked_note_keys.remove(&id);
        let lock_file = self.lock_path(id);
        if lock_file.exists() {
            fs::remove_file(lock_file)?;
        }
        self.save_note(&mut note)
    }

    pub fn relock_note(&mut self, id: Uuid) {
        self.unlocked_note_keys.remove(&id);
    }

    pub fn is_note_currently_locked(&self, id: Uuid) -> bool {
        self.lock_path(id).exists() && !self.unlocked_note_keys.contains_key(&id)
    }

    pub fn delete_note(&mut self, id: Uuid) -> Result<()> {
        if self.is_locked() {
            return Err(CoreError::VaultLocked);
        }
        // Tombstone for P2P sync propagation
        let mut tombstone = match self.load_note(id) {
            Ok(mut n) => {
                n.deleted = true;
                n.body.clear();
                n.checklist.clear();
                n.canvas = None;
                n.locked = false;
                n
            }
            Err(_) => {
                let mut n = Note::new_markdown("", self.config.device_id.clone());
                n.id = id;
                n.deleted = true;
                n
            }
        };
        if self.lock_path(id).exists() {
            let _ = fs::remove_file(self.lock_path(id));
            self.unlocked_note_keys.remove(&id);
        }
        self.save_note(&mut tombstone)
    }

    pub fn add_attachment(&mut self, note: &mut Note, source_path: &Path) -> Result<Attachment> {
        let bytes = fs::read(source_path)?;
        let filename = source_path
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("attachment.bin");
        self.add_attachment_bytes(note, filename, &bytes)
    }

    pub fn add_attachment_bytes(
        &mut self,
        note: &mut Note,
        filename: &str,
        bytes: &[u8],
    ) -> Result<Attachment> {
        if self.is_locked() {
            return Err(CoreError::VaultLocked);
        }
        let hash = blake3::hash(bytes).to_hex().to_string();
        let sanitized: String = filename
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_') {
                    c
                } else {
                    '_'
                }
            })
            .collect();
        let hash_prefix = hash.get(..16).unwrap_or(hash.as_str());
        let rel_name = match self.config.storage_mode {
            StorageMode::PlainFiles => format!("{hash_prefix}_{sanitized}"),
            StorageMode::EncryptedVault => format!("{hash_prefix}_{sanitized}.snatt"),
        };
        let target = self.attachments_dir().join(&rel_name);
        match self.config.storage_mode {
            StorageMode::PlainFiles => {
                fs::write(&target, bytes)?;
            }
            StorageMode::EncryptedVault => {
                let key = self.vault_key.as_ref().ok_or(CoreError::VaultLocked)?;
                let blob = crypto::encrypt(key, bytes, hash.as_bytes())?;
                fs::write(&target, bincode::serialize(&blob)?)?;
            }
        }

        let mime_type = guess_mime(filename).to_string();
        let att = Attachment {
            id: Uuid::new_v4(),
            filename: filename.to_string(),
            mime_type,
            size_bytes: bytes.len() as u64,
            blake3_hash: hash,
            stored_rel_path: rel_name,
            created_at: Utc::now(),
        };
        note.attachments.push(att.clone());
        self.save_note(note)?;
        Ok(att)
    }

    pub fn read_attachment_bytes(&self, att: &Attachment) -> Result<Vec<u8>> {
        let path = self.attachments_dir().join(&att.stored_rel_path);
        let raw = fs::read(&path)?;
        if att.stored_rel_path.ends_with(".snatt") {
            let key = self.vault_key.as_ref().ok_or(CoreError::VaultLocked)?;
            let blob: crypto::EncryptedBlob = bincode::deserialize(&raw)?;
            let plain = crypto::decrypt(key, &blob, att.blake3_hash.as_bytes())?;
            Ok(plain.to_vec())
        } else {
            Ok(raw)
        }
    }

    pub fn store_synced_attachment(&self, att: &Attachment, bytes: &[u8]) -> Result<()> {
        let actual_hash = blake3::hash(bytes).to_hex().to_string();
        if actual_hash != att.blake3_hash {
            return Err(CoreError::InvalidData(
                "Attachment BLAKE3 checksum mismatch".into(),
            ));
        }
        // Prevent path traversal from untrusted P2P attachment relative paths.
        let rel = Path::new(&att.stored_rel_path);
        if att.stored_rel_path.is_empty()
            || att.stored_rel_path.contains('/')
            || att.stored_rel_path.contains('\\')
            || rel.file_name().and_then(|n| n.to_str()) != Some(att.stored_rel_path.as_str())
        {
            return Err(CoreError::InvalidData(
                "Invalid attachment relative path".into(),
            ));
        }
        let target = self.attachments_dir().join(rel);
        if att.stored_rel_path.ends_with(".snatt") {
            let key = self.vault_key.as_ref().ok_or(CoreError::VaultLocked)?;
            let blob = crypto::encrypt(key, bytes, att.blake3_hash.as_bytes())?;
            fs::write(&target, bincode::serialize(&blob)?)?;
        } else {
            fs::write(&target, bytes)?;
        }
        Ok(())
    }

    pub fn remove_attachment(&mut self, note: &mut Note, att_id: Uuid) -> Result<()> {
        note.attachments.retain(|a| a.id != att_id);
        self.save_note(note)
    }

    pub fn rebuild_index(&mut self) -> Result<()> {
        if self.is_locked() {
            return Ok(());
        }
        self.conn
            .execute_batch("DELETE FROM notes_meta; DELETE FROM notes_fts;")?;

        let mut seen = std::collections::HashSet::new();
        let encrypted_vault = self.config.storage_mode == StorageMode::EncryptedVault;

        for entry in fs::read_dir(self.notes_dir())? {
            let entry = entry?;
            let path = entry.path();
            let ext = path.extension().and_then(|s| s.to_str());
            let stem = match path.file_stem().and_then(|s| s.to_str()) {
                Some(s) => s,
                None => continue,
            };
            let id = match Uuid::parse_str(stem) {
                Ok(u) => u,
                Err(_) => continue,
            };
            if !seen.insert(id) {
                continue;
            }

            match ext {
                Some("snlock") => {
                    if let Ok(raw) = fs::read(&path) {
                        if let Ok(env) = bincode::deserialize::<LockedNoteEnvelope>(&raw) {
                            if env.magic == ENVELOPE_MAGIC_LOCKED {
                                self.index_metadata_only(&env.header)?;
                            }
                        }
                    }
                }
                Some("md") | Some("snenc") => {
                    if let Ok(note) = self.read_note_from_disk(id) {
                        self.index_note(&note, encrypted_vault, true)?;
                    }
                }
                _ => {}
            }
        }
        Ok(())
    }

    fn index_metadata_only(&self, meta: &NoteMetadata) -> Result<()> {
        let tags_json = serde_json::to_string(&meta.tags)?;
        let kind_str = match meta.kind {
            NoteKind::Markdown => "markdown",
            NoteKind::Canvas => "canvas",
        };
        self.conn.execute(
            r#"
            INSERT OR REPLACE INTO notes_meta
            (id, title, preview, tags_json, kind, created_at, updated_at, content_hash,
             lamport_clock, origin_device, deleted, locked, encrypted, pinned, links_json,
             checklist_done, checklist_total)
            VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, '[]', ?15, ?16)
            "#,
            params![
                meta.id.to_string(),
                meta.title,
                meta.preview,
                tags_json,
                kind_str,
                meta.created_at.to_rfc3339(),
                meta.updated_at.to_rfc3339(),
                meta.content_hash,
                meta.lamport_clock as i64,
                meta.origin_device,
                meta.deleted as i32,
                meta.locked as i32,
                meta.encrypted as i32,
                meta.pinned as i32,
                meta.checklist_done as i64,
                meta.checklist_total as i64,
            ],
        )?;
        self.conn.execute(
            "DELETE FROM notes_fts WHERE id = ?1",
            params![meta.id.to_string()],
        )?;
        if !meta.deleted {
            let tags_joined = meta.tags.join(" ");
            self.conn.execute(
                "INSERT INTO notes_fts (id, title, body, tags, checklist_text) VALUES (?1, ?2, '', ?3, '')",
                params![meta.id.to_string(), meta.title, tags_joined],
            )?;
        }
        Ok(())
    }

    fn index_note(&self, note: &Note, encrypted: bool, index_body: bool) -> Result<()> {
        let meta = note.metadata(encrypted);
        let tags_json = serde_json::to_string(&meta.tags)?;
        let kind_str = match meta.kind {
            NoteKind::Markdown => "markdown",
            NoteKind::Canvas => "canvas",
        };
        let links_json = if index_body && !note.locked && !note.deleted {
            let links = extract_wikilinks(&note.body);
            serde_json::to_string(&links)?
        } else {
            "[]".to_string()
        };
        self.conn.execute(
            r#"
            INSERT OR REPLACE INTO notes_meta
            (id, title, preview, tags_json, kind, created_at, updated_at, content_hash,
             lamport_clock, origin_device, deleted, locked, encrypted, pinned, links_json,
             checklist_done, checklist_total)
            VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17)
            "#,
            params![
                meta.id.to_string(),
                meta.title,
                meta.preview,
                tags_json,
                kind_str,
                meta.created_at.to_rfc3339(),
                meta.updated_at.to_rfc3339(),
                meta.content_hash,
                meta.lamport_clock as i64,
                meta.origin_device,
                meta.deleted as i32,
                meta.locked as i32,
                meta.encrypted as i32,
                meta.pinned as i32,
                links_json,
                meta.checklist_done as i64,
                meta.checklist_total as i64,
            ],
        )?;

        self.conn.execute(
            "DELETE FROM notes_fts WHERE id = ?1",
            params![note.id.to_string()],
        )?;
        if !note.deleted {
            let tags_joined = note.tags.join(" ");
            let (body_str, chk_str) = if index_body && !note.locked {
                let chk = note
                    .checklist
                    .iter()
                    .map(|c| c.text.as_str())
                    .collect::<Vec<_>>()
                    .join(" ");
                (note.body.as_str(), chk)
            } else {
                ("", String::new())
            };
            self.conn.execute(
                "INSERT INTO notes_fts (id, title, body, tags, checklist_text) VALUES (?1, ?2, ?3, ?4, ?5)",
                params![note.id.to_string(), note.title, body_str, tags_joined, chk_str],
            )?;
        }
        Ok(())
    }

    pub fn list_notes(&self, query: &str, tag_filter: Option<&str>) -> Result<Vec<NoteMetadata>> {
        if self.is_locked() {
            return Ok(Vec::new());
        }

        // Split `#tag` tokens out of the query for instant tag filtering alongside FTS5 search.
        let mut query_tags: Vec<String> = Vec::new();
        let mut text_terms: Vec<&str> = Vec::new();
        for tok in query.split_whitespace() {
            if let Some(t) = tok.strip_prefix('#') {
                let clean = t.trim().to_lowercase();
                if !clean.is_empty() {
                    query_tags.push(clean);
                }
            } else {
                text_terms.push(tok);
            }
        }
        let text_query = text_terms.join(" ");
        let trimmed = text_query.trim();

        let mut results = if trimmed.is_empty() {
            let mut stmt = self.conn.prepare(
                r#"
                SELECT id, title, preview, tags_json, kind, created_at, updated_at, content_hash,
                       lamport_clock, origin_device, deleted, locked, encrypted, pinned,
                       checklist_done, checklist_total
                FROM notes_meta
                WHERE deleted = 0
                ORDER BY pinned DESC, updated_at DESC
                "#,
            )?;
            let rows = stmt.query_map([], map_meta_row)?;
            rows.collect::<std::result::Result<Vec<_>, _>>()?
        } else {
            let fts_res: Option<std::result::Result<Vec<NoteMetadata>, rusqlite::Error>> =
                build_fts5_query(trimmed).map(|fts_query| {
                    let mut stmt = self.conn.prepare(
                        r#"
                        SELECT m.id, m.title, m.preview, m.tags_json, m.kind, m.created_at, m.updated_at, m.content_hash,
                               m.lamport_clock, m.origin_device, m.deleted, m.locked, m.encrypted, m.pinned,
                               m.checklist_done, m.checklist_total
                        FROM notes_fts f
                        JOIN notes_meta m ON m.id = f.id
                        WHERE notes_fts MATCH ?1 AND m.deleted = 0
                        ORDER BY m.pinned DESC, bm25(notes_fts), m.updated_at DESC
                        "#,
                    )?;
                    let rows = stmt.query_map(params![fts_query], map_meta_row)?;
                    rows.collect()
                });

            match fts_res {
                Some(Ok(list)) => list,
                _ => {
                    let escaped = escape_like_pattern(&trimmed.to_lowercase());
                    let like = format!("%{escaped}%");
                    let mut stmt = self.conn.prepare(
                        r#"
                        SELECT id, title, preview, tags_json, kind, created_at, updated_at, content_hash,
                               lamport_clock, origin_device, deleted, locked, encrypted, pinned,
                               checklist_done, checklist_total
                        FROM notes_meta
                        WHERE deleted = 0 AND (
                            lower(title) LIKE ?1 ESCAPE '\'
                            OR lower(preview) LIKE ?1 ESCAPE '\'
                            OR lower(tags_json) LIKE ?1 ESCAPE '\'
                        )
                        ORDER BY pinned DESC, updated_at DESC
                        "#,
                    )?;
                    let rows = stmt.query_map(params![like], map_meta_row)?;
                    rows.collect::<std::result::Result<Vec<_>, _>>()?
                }
            }
        };

        if let Some(tag) = tag_filter.map(str::trim).filter(|t| !t.is_empty()) {
            query_tags.push(tag.to_lowercase());
        }

        for req_tag in &query_tags {
            results.retain(|n| {
                n.tags
                    .iter()
                    .any(|t| t.to_lowercase().contains(req_tag.as_str()))
            });
        }

        Ok(results)
    }

    pub fn all_digests(&self) -> Result<Vec<SyncDigest>> {
        if self.is_locked() {
            return Err(CoreError::VaultLocked);
        }
        let mut stmt = self.conn.prepare(
            "SELECT id, lamport_clock, updated_at, content_hash, deleted FROM notes_meta",
        )?;
        let rows = stmt.query_map([], |row| {
            let id_s: String = row.get(0)?;
            let clock: i64 = row.get(1)?;
            let updated_s: String = row.get(2)?;
            let hash: String = row.get(3)?;
            let deleted: i32 = row.get(4)?;
            let id = Uuid::parse_str(&id_s).unwrap_or_default();
            let updated_at = DateTime::parse_from_rfc3339(&updated_s)
                .map(|d| d.with_timezone(&Utc))
                .unwrap_or_else(|_| Utc::now());
            Ok(SyncDigest {
                id,
                lamport_clock: clock as u64,
                updated_at_ms: updated_at.timestamp_millis(),
                content_hash: hash,
                deleted: deleted != 0,
            })
        })?;
        Ok(rows.collect::<std::result::Result<Vec<_>, _>>()?)
    }

    pub fn get_digest(&self, id: Uuid) -> Result<Option<SyncDigest>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, lamport_clock, updated_at, content_hash, deleted FROM notes_meta WHERE id = ?1",
        )?;
        let mut rows = stmt.query(params![id.to_string()])?;
        if let Some(row) = rows.next()? {
            let clock: i64 = row.get(1)?;
            let updated_s: String = row.get(2)?;
            let hash: String = row.get(3)?;
            let deleted: i32 = row.get(4)?;
            let updated_at = DateTime::parse_from_rfc3339(&updated_s)
                .map(|d| d.with_timezone(&Utc))
                .unwrap_or_else(|_| Utc::now());
            Ok(Some(SyncDigest {
                id,
                lamport_clock: clock as u64,
                updated_at_ms: updated_at.timestamp_millis(),
                content_hash: hash,
                deleted: deleted != 0,
            }))
        } else {
            Ok(None)
        }
    }

    pub fn load_note_for_sync(&self, id: Uuid) -> Result<Option<Note>> {
        match self.load_note(id) {
            Ok(n) => Ok(Some(n)),
            Err(CoreError::NotFound(_)) | Err(CoreError::NoteLocked(_)) => Ok(None),
            Err(e) => Err(e),
        }
    }

    pub fn find_note_by_title(&self, title: &str) -> Result<Option<Uuid>> {
        if self.is_locked() {
            return Ok(None);
        }
        let target = title.trim().to_lowercase();
        if target.is_empty() {
            return Ok(None);
        }
        let mut stmt = self.conn.prepare(
            "SELECT id, title FROM notes_meta WHERE deleted = 0 ORDER BY pinned DESC, updated_at DESC",
        )?;
        let rows = stmt.query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })?;
        for row in rows.flatten() {
            if row.1.trim().to_lowercase() == target {
                if let Ok(id) = Uuid::parse_str(&row.0) {
                    return Ok(Some(id));
                }
            }
        }
        Ok(None)
    }

    /// Returns all non-deleted notes whose `[[...]]` links point to `target_title`.
    pub fn find_backlinks(&self, target_id: Uuid, target_title: &str) -> Result<Vec<BacklinkEntry>> {
        if self.is_locked() {
            return Ok(Vec::new());
        }
        let needle = target_title.trim().to_lowercase();
        if needle.is_empty() {
            return Ok(Vec::new());
        }
        let mut stmt = self.conn.prepare(
            r#"
            SELECT id, title, preview, links_json
            FROM notes_meta
            WHERE deleted = 0 AND id != ?1
            ORDER BY pinned DESC, updated_at DESC
            "#,
        )?;
        let rows = stmt.query_map(params![target_id.to_string()], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?,
            ))
        })?;

        let mut out = Vec::new();
        for row in rows.flatten() {
            let links: Vec<String> = serde_json::from_str(&row.3).unwrap_or_default();
            if links.iter().any(|l| l.trim().to_lowercase() == needle) {
                if let Ok(id) = Uuid::parse_str(&row.0) {
                    out.push(BacklinkEntry {
                        id,
                        title: row.1,
                        snippet: row.2,
                    });
                }
            }
        }
        Ok(out)
    }

    /// Updates `[[old_title]]` links across all unlocked backlinking notes when a note is renamed.
    pub fn propagate_title_rename(
        &mut self,
        renamed_id: Uuid,
        old_title: &str,
        new_title: &str,
    ) -> Result<usize> {
        let old_clean = old_title.trim();
        let new_clean = new_title.trim();
        if self.is_locked()
            || old_clean.is_empty()
            || new_clean.is_empty()
            || old_clean.to_lowercase() == new_clean.to_lowercase()
        {
            return Ok(0);
        }
        let backlinks = self.find_backlinks(renamed_id, old_clean)?;
        let mut updated_count = 0usize;
        for bl in backlinks {
            if let Ok(mut note) = self.load_note(bl.id) {
                if let Some(updated_body) = rewrite_wikilinks(&note.body, old_clean, new_clean) {
                    note.body = updated_body;
                    self.save_note(&mut note)?;
                    updated_count += 1;
                }
            }
        }
        Ok(updated_count)
    }

    /// Exports a single note as clean, portable Markdown (compatible with Obsidian & standard editors).
    pub fn export_note_markdown(&self, note: &Note, dest_path: &Path) -> Result<()> {
        if let Some(parent) = dest_path.parent() {
            if !parent.as_os_str().is_empty() {
                fs::create_dir_all(parent)?;
            }
        }
        let mut out = String::new();
        out.push_str("---\n");
        out.push_str(&format!("title: \"{}\"\n", note.title.replace('"', "\\\"")));
        if !note.tags.is_empty() {
            out.push_str(&format!("tags: [{}]\n", note.tags.join(", ")));
        }
        out.push_str(&format!("created: {}\n", note.created_at.to_rfc3339()));
        out.push_str(&format!("updated: {}\n", note.updated_at.to_rfc3339()));
        out.push_str("---\n\n");
        out.push_str(&note.body);
        if !note.checklist.is_empty() {
            if !out.ends_with('\n') {
                out.push('\n');
            }
            out.push_str("\n## Checklista\n");
            for item in &note.checklist {
                let mark = if item.checked { "x" } else { " " };
                out.push_str(&format!("- [{mark}] {}\n", item.text));
            }
        }
        fs::write(dest_path, out)?;
        Ok(())
    }

    /// Exports all unlocked non-deleted notes + attachments into a clean local directory (no cloud).
    pub fn export_all_to_folder(&self, dest_dir: &Path) -> Result<usize> {
        if self.is_locked() {
            return Err(CoreError::VaultLocked);
        }
        fs::create_dir_all(dest_dir)?;
        let list = self.list_notes("", None)?;
        let mut used_names = std::collections::HashSet::new();
        let mut exported = 0usize;

        for meta in list {
            if meta.locked {
                continue;
            }
            let Ok(note) = self.load_note(meta.id) else {
                continue;
            };
            let base = sanitize_export_filename(&note.title);
            let mut filename = format!("{base}.md");
            let mut n = 2u32;
            while !used_names.insert(filename.to_lowercase()) {
                filename = format!("{base}_{n}.md");
                n += 1;
            }
            self.export_note_markdown(&note, &dest_dir.join(&filename))?;

            if !note.attachments.is_empty() {
                let att_out = dest_dir.join("attachments");
                fs::create_dir_all(&att_out)?;
                for att in &note.attachments {
                    if let Ok(bytes) = self.read_attachment_bytes(att) {
                        let safe_att = sanitize_export_filename(&att.filename);
                        let _ = fs::write(att_out.join(safe_att), bytes);
                    }
                }
            }
            exported += 1;
        }
        Ok(exported)
    }
}

fn map_meta_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<NoteMetadata> {
    let id_str: String = row.get(0)?;
    let title: String = row.get(1)?;
    let preview: String = row.get(2)?;
    let tags_json: String = row.get(3)?;
    let kind_str: String = row.get(4)?;
    let created_str: String = row.get(5)?;
    let updated_str: String = row.get(6)?;
    let content_hash: String = row.get(7)?;
    let lamport_clock: i64 = row.get(8)?;
    let origin_device: String = row.get(9)?;
    let deleted: i32 = row.get(10)?;
    let locked: i32 = row.get(11)?;
    let encrypted: i32 = row.get(12)?;
    let pinned: i32 = row.get(13)?;
    let checklist_done: i64 = row.get(14)?;
    let checklist_total: i64 = row.get(15)?;

    Ok(NoteMetadata {
        id: Uuid::parse_str(&id_str).unwrap_or_default(),
        title,
        preview,
        tags: serde_json::from_str(&tags_json).unwrap_or_default(),
        kind: if kind_str == "canvas" {
            NoteKind::Canvas
        } else {
            NoteKind::Markdown
        },
        created_at: DateTime::parse_from_rfc3339(&created_str)
            .map(|d| d.with_timezone(&Utc))
            .unwrap_or_else(|_| Utc::now()),
        updated_at: DateTime::parse_from_rfc3339(&updated_str)
            .map(|d| d.with_timezone(&Utc))
            .unwrap_or_else(|_| Utc::now()),
        content_hash,
        lamport_clock: lamport_clock as u64,
        origin_device,
        deleted: deleted != 0,
        locked: locked != 0,
        encrypted: encrypted != 0,
        pinned: pinned != 0,
        checklist_done: checklist_done as u32,
        checklist_total: checklist_total as u32,
    })
}

fn build_fts5_query(input: &str) -> Option<String> {
    let tokens: Vec<String> = input
        .split_whitespace()
        .map(|w| {
            w.chars()
                .filter(|c| c.is_alphanumeric() || *c == '_')
                .collect::<String>()
        })
        .filter(|w| !w.is_empty() && w.chars().any(|c| c.is_alphanumeric()))
        .map(|w| format!("\"{}\"*", w.replace('"', "\"\"")))
        .collect();
    if tokens.is_empty() {
        None
    } else {
        Some(tokens.join(" AND "))
    }
}

fn escape_like_pattern(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        match ch {
            '\\' | '%' | '_' => {
                out.push('\\');
                out.push(ch);
            }
            _ => out.push(ch),
        }
    }
    out
}

pub fn sanitize_export_filename(name: &str) -> String {
    let cleaned: String = name
        .trim()
        .chars()
        .map(|c| {
            if c.is_alphanumeric() || matches!(c, ' ' | '-' | '_' | '.') {
                c
            } else {
                '_'
            }
        })
        .collect();
    let trimmed = cleaned.trim().trim_matches('.');
    if trimmed.is_empty() {
        "Bez_tytulu".to_string()
    } else {
        trimmed.chars().take(80).collect()
    }
}

fn guess_mime(filename: &str) -> &'static str {
    let ext = Path::new(filename)
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    match ext.as_str() {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "webp" => "image/webp",
        "pdf" => "application/pdf",
        "md" => "text/markdown",
        "txt" => "text/plain",
        "json" => "application/json",
        _ => "application/octet-stream",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::ChecklistItem;
    use tempfile::TempDir;

    #[test]
    fn plain_storage_and_fts5_search() {
        let dir = TempDir::new().unwrap();
        let mut store = Storage::open(dir.path()).unwrap();

        let mut note = Note::new_markdown("Architektura CachyOS", &store.config().device_id);
        note.body = "Konfiguracja Wayland oraz BTRFS snapshoty.".into();
        note.tags = vec!["linux".into(), "cachyos".into()];
        note.checklist.push(ChecklistItem::new("Włączyć snapper"));
        store.save_note(&mut note).unwrap();

        assert!(dir.path().join("notes").join(format!("{}.md", note.id)).exists());

        let found = store.list_notes("BTRFS", None).unwrap();
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].id, note.id);

        let by_chk = store.list_notes("snapper", None).unwrap();
        assert_eq!(by_chk.len(), 1);

        // Edge-case FTS5 special chars must never panic or error.
        for tricky in ["\"", "*", "***", "NEAR", "AND OR NOT", "---", "#linux", "100%", "_test"] {
            let res = store.list_notes(tricky, None);
            assert!(res.is_ok(), "query {tricky:?} failed: {res:?}");
        }
        assert_eq!(store.list_notes("#linux", None).unwrap().len(), 1);
    }

    #[test]
    fn backlinks_polish_rename_and_local_export() {
        let dir = TempDir::new().unwrap();
        let mut store = Storage::open(dir.path()).unwrap();

        let mut target = Note::new_markdown("Łódź", &store.config().device_id);
        target.body = "Notatka docelowa.".into();
        store.save_note(&mut target).unwrap();

        let mut source = Note::new_markdown("Plan podróży", &store.config().device_id);
        source.body = "Odwiedzić [[łódź]] oraz [[Łódź|Centrum]].".into();
        store.save_note(&mut source).unwrap();

        let bls = store.find_backlinks(target.id, &target.title).unwrap();
        assert_eq!(bls.len(), 1);
        assert_eq!(bls[0].id, source.id);

        let updated = store
            .propagate_title_rename(target.id, "Łódź", "Gdańsk")
            .unwrap();
        assert_eq!(updated, 1);
        target.title = "Gdańsk".into();
        store.save_note(&mut target).unwrap();

        let bls_after = store.find_backlinks(target.id, "Gdańsk").unwrap();
        assert_eq!(bls_after.len(), 1);
        let reloaded_src = store.load_note(source.id).unwrap();
        assert!(reloaded_src.body.contains("[[Gdańsk]]"));
        assert!(reloaded_src.body.contains("[[Gdańsk|Centrum]]"));

        let export_dir = TempDir::new().unwrap();
        let count = store.export_all_to_folder(export_dir.path()).unwrap();
        assert_eq!(count, 2);
        assert!(export_dir.path().join("Gdańsk.md").exists());
    }

    #[test]
    fn encrypted_vault_migration_and_unlock() {
        let dir = TempDir::new().unwrap();
        let mut store = Storage::open(dir.path()).unwrap();

        let mut note = Note::new_markdown("Sekretne klucze", &store.config().device_id);
        note.body = "Tajna treść tylko dla mnie".into();
        store.save_note(&mut note).unwrap();

        store
            .set_storage_mode(StorageMode::EncryptedVault, Some("super-tajne-haslo"))
            .unwrap();

        assert!(!dir.path().join("notes").join(format!("{}.md", note.id)).exists());
        assert!(dir.path().join("notes").join(format!("{}.snenc", note.id)).exists());
        assert!(!dir.path().join("index.db").exists());

        let raw_enc = fs::read(dir.path().join("notes").join(format!("{}.snenc", note.id))).unwrap();
        assert!(!String::from_utf8_lossy(&raw_enc).contains("Tajna treść"));

        store.lock_vault();
        assert!(store.is_locked());
        assert!(store.load_note(note.id).is_err());

        assert!(store.unlock_vault("zle-haslo").is_err());
        store.unlock_vault("super-tajne-haslo").unwrap();

        let loaded = store.load_note(note.id).unwrap();
        assert_eq!(loaded.body, "Tajna treść tylko dla mnie");
    }

    #[test]
    fn per_note_password_lock_unlock() {
        let dir = TempDir::new().unwrap();
        let mut store = Storage::open(dir.path()).unwrap();

        let mut note = Note::new_markdown("Prywatna notatka", &store.config().device_id);
        note.body = "Kod PIN 9999".into();
        store.save_note(&mut note).unwrap();

        store.lock_note_with_password(note.id, "note-pass-123").unwrap();
        assert!(matches!(store.load_note(note.id), Err(CoreError::NoteLocked(_))));

        assert!(store.unlock_note_with_password(note.id, "wrong").is_err());
        let unlocked = store.unlock_note_with_password(note.id, "note-pass-123").unwrap();
        assert_eq!(unlocked.body, "Kod PIN 9999");

        store.remove_note_password(note.id, "note-pass-123").unwrap();
        let plain = store.load_note(note.id).unwrap();
        assert!(!plain.locked);
    }
}
