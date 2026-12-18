use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::error::{CoreError, Result};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum NoteKind {
    #[default]
    Markdown,
    Canvas,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChecklistItem {
    pub id: Uuid,
    pub text: String,
    pub checked: bool,
}

impl ChecklistItem {
    pub fn new(text: impl Into<String>) -> Self {
        Self {
            id: Uuid::new_v4(),
            text: text.into(),
            checked: false,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Attachment {
    pub id: Uuid,
    pub filename: String,
    pub mime_type: String,
    pub size_bytes: u64,
    pub blake3_hash: String,
    pub stored_rel_path: String,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Point {
    pub x: f32,
    pub y: f32,
    pub pressure: f32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum StrokeTool {
    #[default]
    Pen,
    Highlighter,
    Eraser,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Stroke {
    pub id: Uuid,
    pub tool: StrokeTool,
    pub color: [u8; 4],
    pub width: f32,
    pub points: Vec<Point>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Layer {
    pub id: Uuid,
    pub name: String,
    pub visible: bool,
    pub opacity: f32,
    pub strokes: Vec<Stroke>,
}

impl Layer {
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            id: Uuid::new_v4(),
            name: name.into(),
            visible: true,
            opacity: 1.0,
            strokes: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CanvasDoc {
    pub width: u32,
    pub height: u32,
    pub background: [u8; 4],
    pub layers: Vec<Layer>,
    pub active_layer: usize,
    pub pan_x: f32,
    pub pan_y: f32,
    pub zoom: f32,
}

impl Default for CanvasDoc {
    fn default() -> Self {
        Self {
            width: 1280,
            height: 720,
            background: [18, 20, 28, 255],
            layers: vec![Layer::new("Warstwa 1")],
            active_layer: 0,
            pan_x: 0.0,
            pan_y: 0.0,
            zoom: 1.0,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Note {
    pub id: Uuid,
    pub title: String,
    pub body: String,
    pub tags: Vec<String>,
    pub checklist: Vec<ChecklistItem>,
    pub attachments: Vec<Attachment>,
    pub canvas: Option<CanvasDoc>,
    pub kind: NoteKind,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    pub content_hash: String,
    pub lamport_clock: u64,
    pub origin_device: String,
    pub deleted: bool,
    pub locked: bool,
    #[serde(default)]
    pub pinned: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NoteMetadata {
    pub id: Uuid,
    pub title: String,
    pub preview: String,
    pub tags: Vec<String>,
    pub kind: NoteKind,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    pub content_hash: String,
    pub lamport_clock: u64,
    pub origin_device: String,
    pub deleted: bool,
    pub locked: bool,
    pub encrypted: bool,
    #[serde(default)]
    pub pinned: bool,
    pub checklist_done: u32,
    pub checklist_total: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncDigest {
    pub id: Uuid,
    pub lamport_clock: u64,
    pub updated_at_ms: i64,
    pub content_hash: String,
    pub deleted: bool,
}

impl SyncDigest {
    /// Deterministic LWW-CRDT ordering: returns true if `other` supersedes `self`.
    pub fn superseded_by(&self, other: &SyncDigest) -> bool {
        (other.lamport_clock, other.updated_at_ms, &other.content_hash)
            > (self.lamport_clock, self.updated_at_ms, &self.content_hash)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct MarkdownFrontmatter {
    id: Uuid,
    title: String,
    tags: Vec<String>,
    kind: NoteKind,
    created_at: DateTime<Utc>,
    updated_at: DateTime<Utc>,
    content_hash: String,
    lamport_clock: u64,
    origin_device: String,
    deleted: bool,
    locked: bool,
    #[serde(default)]
    pinned: bool,
    checklist: Vec<ChecklistItem>,
    attachments: Vec<Attachment>,
    has_canvas: bool,
}

const FRONTMATTER_OPEN: &str = "<!-- SHARDNOTE_META_V1\n";
const FRONTMATTER_CLOSE: &str = "\nSHARDNOTE_META_V1 -->\n";

impl Note {
    pub fn new_markdown(title: impl Into<String>, device_id: impl Into<String>) -> Self {
        let now = Utc::now();
        let mut note = Self {
            id: Uuid::new_v4(),
            title: title.into(),
            body: String::new(),
            tags: Vec::new(),
            checklist: Vec::new(),
            attachments: Vec::new(),
            canvas: None,
            kind: NoteKind::Markdown,
            created_at: now,
            updated_at: now,
            content_hash: String::new(),
            lamport_clock: 1,
            origin_device: device_id.into(),
            deleted: false,
            locked: false,
            pinned: false,
        };
        note.recompute_hash();
        note
    }

    pub fn new_canvas(title: impl Into<String>, device_id: impl Into<String>) -> Self {
        let now = Utc::now();
        let mut note = Self {
            id: Uuid::new_v4(),
            title: title.into(),
            body: String::new(),
            tags: Vec::new(),
            checklist: Vec::new(),
            attachments: Vec::new(),
            canvas: Some(CanvasDoc::default()),
            kind: NoteKind::Canvas,
            created_at: now,
            updated_at: now,
            content_hash: String::new(),
            lamport_clock: 1,
            origin_device: device_id.into(),
            deleted: false,
            locked: false,
            pinned: false,
        };
        note.recompute_hash();
        note
    }

    pub fn touch(&mut self, device_id: &str) {
        self.updated_at = Utc::now();
        self.lamport_clock = self.lamport_clock.saturating_add(1);
        self.origin_device = device_id.to_string();
        self.recompute_hash();
    }

    pub fn recompute_hash(&mut self) {
        let mut hasher = blake3::Hasher::new();
        hasher.update(self.id.as_bytes());
        hasher.update(self.title.as_bytes());
        hasher.update(&[0]);
        hasher.update(self.body.as_bytes());
        hasher.update(&[0]);
        for tag in &self.tags {
            hasher.update(tag.as_bytes());
            hasher.update(&[1]);
        }
        if let Ok(chk) = bincode::serialize(&self.checklist) {
            hasher.update(&chk);
        }
        if let Ok(att) = bincode::serialize(&self.attachments) {
            hasher.update(&att);
        }
        if let Some(canvas) = &self.canvas {
            if let Ok(cbytes) = bincode::serialize(canvas) {
                hasher.update(&cbytes);
            }
        }
        hasher.update(&[self.deleted as u8, self.locked as u8, self.pinned as u8]);
        self.content_hash = hasher.finalize().to_hex().to_string();
    }

    pub fn digest(&self) -> SyncDigest {
        SyncDigest {
            id: self.id,
            lamport_clock: self.lamport_clock,
            updated_at_ms: self.updated_at.timestamp_millis(),
            content_hash: self.content_hash.clone(),
            deleted: self.deleted,
        }
    }

    pub fn metadata(&self, encrypted: bool) -> NoteMetadata {
        let preview = if self.locked {
            "Zaszyfrowana notatka — odblokuj hasłem".to_string()
        } else if self.kind == NoteKind::Canvas && self.body.trim().is_empty() {
            let stroke_count: usize = self
                .canvas
                .as_ref()
                .map(|c| c.layers.iter().map(|l| l.strokes.len()).sum())
                .unwrap_or(0);
            format!("Szkic wektorowy ({} pociągnięć)", stroke_count)
        } else {
            let cleaned: String = self
                .body
                .lines()
                .map(str::trim)
                .filter(|l| !l.is_empty())
                .take(2)
                .collect::<Vec<_>>()
                .join(" ");
            if cleaned.chars().count() > 96 {
                let mut s: String = cleaned.chars().take(93).collect();
                s.push_str("...");
                s
            } else if cleaned.is_empty() && !self.checklist.is_empty() {
                let done = self.checklist.iter().filter(|i| i.checked).count();
                format!("Checklista ({}/{})", done, self.checklist.len())
            } else {
                cleaned
            }
        };

        let (md_done, md_total) = if self.locked {
            (0, 0)
        } else {
            crate::markdown::count_markdown_tasks(&self.body)
        };
        let checklist_done =
            self.checklist.iter().filter(|i| i.checked).count() as u32 + md_done;
        let checklist_total = self.checklist.len() as u32 + md_total;

        NoteMetadata {
            id: self.id,
            title: self.title.clone(),
            preview,
            tags: self.tags.clone(),
            kind: self.kind,
            created_at: self.created_at,
            updated_at: self.updated_at,
            content_hash: self.content_hash.clone(),
            lamport_clock: self.lamport_clock,
            origin_device: self.origin_device.clone(),
            deleted: self.deleted,
            locked: self.locked,
            encrypted,
            pinned: self.pinned,
            checklist_done,
            checklist_total,
        }
    }

    pub fn to_markdown_string(&self) -> Result<String> {
        let fm = MarkdownFrontmatter {
            id: self.id,
            title: self.title.clone(),
            tags: self.tags.clone(),
            kind: self.kind,
            created_at: self.created_at,
            updated_at: self.updated_at,
            content_hash: self.content_hash.clone(),
            lamport_clock: self.lamport_clock,
            origin_device: self.origin_device.clone(),
            deleted: self.deleted,
            locked: self.locked,
            pinned: self.pinned,
            checklist: self.checklist.clone(),
            attachments: self.attachments.clone(),
            has_canvas: self.canvas.is_some(),
        };
        let meta_json = serde_json::to_string_pretty(&fm)?;
        let mut out = String::with_capacity(meta_json.len() + self.body.len() + 64);
        out.push_str(FRONTMATTER_OPEN);
        out.push_str(&meta_json);
        out.push_str(FRONTMATTER_CLOSE);
        out.push_str(&self.body);
        Ok(out)
    }

    pub fn from_markdown_string(raw: &str, canvas: Option<CanvasDoc>) -> Result<Self> {
        if let Some(rest) = raw.strip_prefix(FRONTMATTER_OPEN) {
            if let Some((meta_str, body)) = rest.split_once(FRONTMATTER_CLOSE) {
                let fm: MarkdownFrontmatter = serde_json::from_str(meta_str)?;
                return Ok(Self {
                    id: fm.id,
                    title: fm.title,
                    body: body.to_string(),
                    tags: fm.tags,
                    checklist: fm.checklist,
                    attachments: fm.attachments,
                    canvas: if fm.has_canvas {
                        canvas.or_else(|| Some(CanvasDoc::default()))
                    } else {
                        canvas
                    },
                    kind: fm.kind,
                    created_at: fm.created_at,
                    updated_at: fm.updated_at,
                    content_hash: fm.content_hash,
                    lamport_clock: fm.lamport_clock,
                    origin_device: fm.origin_device,
                    deleted: fm.deleted,
                    locked: fm.locked,
                    pinned: fm.pinned,
                });
            }
        }
        Err(CoreError::InvalidData(
            "Missing or malformed SHARDNOTE_META_V1 header".into(),
        ))
    }

    pub fn to_bincode(&self) -> Result<Vec<u8>> {
        Ok(bincode::serialize(self)?)
    }

    pub fn from_bincode(bytes: &[u8]) -> Result<Self> {
        Ok(bincode::deserialize(bytes)?)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum StorageMode {
    #[default]
    PlainFiles,
    EncryptedVault,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PairedPeerRecord {
    pub node_id: String,
    pub device_name: String,
    pub direct_addrs: Vec<String>,
    pub shared_secret: [u8; 32],
    pub last_synced_at: Option<DateTime<Utc>>,
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AppConfig {
    pub device_id: String,
    pub device_name: String,
    pub storage_mode: StorageMode,
    pub app_lock_enabled: bool,
    pub vault_salt: Option<[u8; 16]>,
    pub vault_verifier: Option<[u8; 32]>,
    pub sync_secret_key: Option<[u8; 32]>,
    pub paired_peers: Vec<PairedPeerRecord>,
    #[serde(default = "default_true")]
    pub dark_theme: bool,
    #[serde(default)]
    pub default_canvas_light: bool,
}

impl Default for AppConfig {
    fn default() -> Self {
        let host = std::env::var("HOSTNAME")
            .or_else(|_| std::env::var("COMPUTERNAME"))
            .unwrap_or_else(|_| "ShardNote-Device".to_string());
        Self {
            device_id: Uuid::new_v4().to_string(),
            device_name: host,
            storage_mode: StorageMode::PlainFiles,
            app_lock_enabled: false,
            vault_salt: None,
            vault_verifier: None,
            sync_secret_key: None,
            paired_peers: Vec::new(),
            dark_theme: true,
            default_canvas_light: false,
        }
    }
}
