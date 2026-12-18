use std::sync::{Arc, Mutex};

use chrono::{DateTime, Local, Utc};
use shardnote_core::{
    compute_text_stats, count_markdown_tasks, extract_outline, parse_markdown_blocks, Attachment,
    CanvasDoc, CanvasEngine, MarkdownBlock, Note, NoteKind, PairedPeerRecord, Storage, StorageMode,
    SyncDigest, CANVAS_BG_DARK, CANVAS_BG_LIGHT,
};
use shardnote_sync::{SyncError, SyncNode, SyncStore};
use slint::{ComponentHandle, Image, ModelRc, Rgba8Pixel, SharedPixelBuffer, SharedString, VecModel};
use uuid::Uuid;

use crate::{
    AttachmentData, BacklinkData, ChecklistItemData, DiscoveredPeerData, LayerData, MainWindow,
    NoteSummary, OutlineItemData, PaletteItemData, PeerData, PreviewBlockData, Theme,
};

pub const CANVAS_PALETTE: [[u8; 4]; 9] = [
    [241, 245, 249, 255], // #F1F5F9
    [0, 0, 0, 255],       // #000000
    [99, 102, 241, 255],  // #6366F1
    [56, 189, 248, 255],  // #38BDF8
    [34, 197, 94, 255],   // #22C55E
    [250, 204, 21, 255],  // #FACC15
    [251, 146, 60, 255],  // #FB923C
    [244, 63, 94, 255],   // #F43F5E
    [192, 132, 252, 255], // #C084FC
];

pub struct StorageSyncAdapter {
    storage: Arc<Mutex<Storage>>,
    pairing_secret: [u8; 32],
}

impl StorageSyncAdapter {
    pub fn new(storage: Arc<Mutex<Storage>>, sync_key: [u8; 32]) -> Self {
        let pairing_secret =
            *blake3::keyed_hash(&sync_key, b"shardnote-local-pairing-secret-v1").as_bytes();
        Self {
            storage,
            pairing_secret,
        }
    }
}

impl SyncStore for StorageSyncAdapter {
    fn device_name(&self) -> String {
        self.storage
            .lock()
            .map(|s| s.config().device_name.clone())
            .unwrap_or_else(|_| "ShardNote".into())
    }

    fn list_digests(&self) -> shardnote_sync::Result<Vec<SyncDigest>> {
        let guard = self
            .storage
            .lock()
            .map_err(|_| SyncError::Protocol("Storage lock poisoned".into()))?;
        Ok(guard.all_digests()?)
    }

    fn load_note(&self, id: Uuid) -> shardnote_sync::Result<Option<Note>> {
        let guard = self
            .storage
            .lock()
            .map_err(|_| SyncError::Protocol("Storage lock poisoned".into()))?;
        Ok(guard.load_note_for_sync(id)?)
    }

    fn apply_synced_note(&self, note: Note) -> shardnote_sync::Result<bool> {
        let mut guard = self
            .storage
            .lock()
            .map_err(|_| SyncError::Protocol("Storage lock poisoned".into()))?;
        Ok(guard.save_synced_note(note)?)
    }

    fn load_attachment(&self, att: &Attachment) -> shardnote_sync::Result<Option<Vec<u8>>> {
        let guard = self
            .storage
            .lock()
            .map_err(|_| SyncError::Protocol("Storage lock poisoned".into()))?;
        match guard.read_attachment_bytes(att) {
            Ok(bytes) => Ok(Some(bytes)),
            Err(_) => Ok(None),
        }
    }

    fn store_attachment(&self, att: &Attachment, bytes: &[u8]) -> shardnote_sync::Result<()> {
        let guard = self
            .storage
            .lock()
            .map_err(|_| SyncError::Protocol("Storage lock poisoned".into()))?;
        guard.store_synced_attachment(att, bytes)?;
        Ok(())
    }

    fn peer_secret(&self, remote_node_id: &str) -> Option<[u8; 32]> {
        self.storage.lock().ok().and_then(|s| {
            s.config()
                .paired_peers
                .iter()
                .find(|p| p.node_id == remote_node_id)
                .map(|p| p.shared_secret)
        })
    }

    fn local_pairing_secret(&self) -> [u8; 32] {
        self.pairing_secret
    }

    fn register_paired_peer(&self, peer: PairedPeerRecord) -> shardnote_sync::Result<()> {
        let mut guard = self
            .storage
            .lock()
            .map_err(|_| SyncError::Protocol("Storage lock poisoned".into()))?;
        guard.upsert_paired_peer(peer)?;
        Ok(())
    }
}

pub struct AppState {
    pub storage: Arc<Mutex<Storage>>,
    pub active_note: Option<Note>,
    pub loaded_note_title: String,
    pub last_deleted_note: Option<Note>,
    pub pending_unlock_note_id: Option<Uuid>,
    pub nav_history: Vec<Uuid>,
    pub nav_index: Option<usize>,
    pub canvas: CanvasEngine,
    pub canvas_viewport: (u32, u32),
    pub search_query: String,
    pub sync_node: Option<Arc<SyncNode>>,
    pub rt: Arc<tokio::runtime::Runtime>,
}

impl AppState {
    pub fn new(storage: Arc<Mutex<Storage>>, rt: Arc<tokio::runtime::Runtime>) -> Self {
        Self {
            storage,
            active_note: None,
            loaded_note_title: String::new(),
            last_deleted_note: None,
            pending_unlock_note_id: None,
            nav_history: Vec::new(),
            nav_index: None,
            canvas: CanvasEngine::default(),
            canvas_viewport: (960, 620),
            search_query: String::new(),
            sync_node: None,
            rt,
        }
    }

    pub fn push_history(&mut self, id: Uuid, ui: &MainWindow) {
        if let Some(idx) = self.nav_index {
            if self.nav_history.get(idx).copied() == Some(id) {
                self.sync_nav_ui(ui);
                return;
            }
            self.nav_history.truncate(idx + 1);
        }
        self.nav_history.push(id);
        if self.nav_history.len() > 64 {
            self.nav_history.remove(0);
        }
        self.nav_index = Some(self.nav_history.len().saturating_sub(1));
        self.sync_nav_ui(ui);
    }

    pub fn step_history(&mut self, delta: isize) -> Option<Uuid> {
        let idx = self.nav_index?;
        let next = if delta < 0 {
            idx.checked_sub(delta.unsigned_abs())?
        } else {
            let candidate = idx + delta as usize;
            if candidate >= self.nav_history.len() {
                return None;
            }
            candidate
        };
        self.nav_index = Some(next);
        self.nav_history.get(next).copied()
    }

    pub fn sync_nav_ui(&self, ui: &MainWindow) {
        let can_back = self.nav_index.is_some_and(|i| i > 0);
        let can_fwd = self
            .nav_index
            .is_some_and(|i| i + 1 < self.nav_history.len());
        ui.set_can_go_back(can_back);
        ui.set_can_go_forward(can_fwd);
    }

    /// Flushes any uncommitted UI editor/canvas changes to disk and propagates `[[title]]` renames.
    pub fn flush_active_note(&mut self, ui: &MainWindow) {
        let mut dirty = self.canvas.take_dirty();
        let mut rename_info: Option<(Uuid, String, String)> = None;

        if let Some(note) = &mut self.active_note {
            let ui_title = ui.get_note_title().to_string();
            let ui_body = ui.get_note_body().to_string();
            let ui_tags: Vec<String> = ui
                .get_note_tags()
                .split(',')
                .map(|t| t.trim().trim_start_matches('#').to_string())
                .filter(|t| !t.is_empty())
                .collect();

            if note.title != ui_title {
                note.title = ui_title;
                dirty = true;
            }
            if note.body != ui_body {
                note.body = ui_body;
                dirty = true;
            }
            if note.tags != ui_tags {
                note.tags = ui_tags;
                dirty = true;
            }
            if note.kind == NoteKind::Canvas || note.canvas.is_some() {
                if note.canvas.as_ref() != Some(&self.canvas.doc) {
                    note.canvas = Some(self.canvas.doc.clone());
                    dirty = true;
                }
            }

            let old_t = self.loaded_note_title.trim().to_string();
            let new_t = note.title.trim().to_string();
            if !old_t.is_empty()
                && !new_t.is_empty()
                && old_t.to_lowercase() != new_t.to_lowercase()
            {
                rename_info = Some((note.id, old_t, new_t));
            }
        }

        if dirty {
            self.save_active_note(ui);
        }

        if let Some((id, old_t, new_t)) = rename_info {
            if let Ok(mut store) = self.storage.lock() {
                let _ = store.propagate_title_rename(id, &old_t, &new_t);
            }
            self.loaded_note_title = new_t;
            self.refresh_notes_list(ui);
            self.refresh_preview_and_backlinks(ui);
        }
    }

    pub fn sync_security_ui(&self, ui: &MainWindow) {
        if let Ok(store) = self.storage.lock() {
            let cfg = store.config();
            ui.set_vault_locked(store.is_locked());
            ui.set_vault_encrypted(cfg.storage_mode == StorageMode::EncryptedVault);
            ui.set_app_lock_enabled(cfg.app_lock_enabled);
            ui.set_dark_theme(cfg.dark_theme);
            ui.global::<Theme>().set_dark_mode(cfg.dark_theme);
            ui.set_default_canvas_light(cfg.default_canvas_light);
            ui.set_data_dir(SharedString::from(store.root_dir().display().to_string()));
        }
    }

    pub fn refresh_notes_list(&self, ui: &MainWindow) {
        let notes = match self.storage.lock() {
            Ok(store) => store.list_notes(&self.search_query, None).unwrap_or_default(),
            Err(_) => Vec::new(),
        };

        let items: Vec<NoteSummary> = notes
            .into_iter()
            .map(|m| NoteSummary {
                id: SharedString::from(m.id.to_string()),
                title: SharedString::from(m.title),
                preview: SharedString::from(m.preview),
                updated_at: SharedString::from(format_time(m.updated_at)),
                tags: SharedString::from(
                    m.tags
                        .iter()
                        .map(|t| format!("#{t}"))
                        .collect::<Vec<_>>()
                        .join(" "),
                ),
                tag_list: ModelRc::new(VecModel::from(
                    m.tags
                        .iter()
                        .take(3)
                        .map(|t| SharedString::from(t.as_str()))
                        .collect::<Vec<_>>(),
                )),
                is_locked: m.locked,
                is_encrypted: m.encrypted,
                is_canvas: m.kind == NoteKind::Canvas,
                is_pinned: m.pinned,
                checklist_done: m.checklist_done as i32,
                checklist_total: m.checklist_total as i32,
            })
            .collect();

        ui.set_notes(ModelRc::new(VecModel::from(items)));
        let sel = self
            .active_note
            .as_ref()
            .map(|n| n.id.to_string())
            .unwrap_or_default();
        ui.set_selected_note_id(SharedString::from(sel));
    }

    pub fn load_active_note_into_ui(&mut self, ui: &MainWindow) {
        let Some(note) = &self.active_note else {
            self.loaded_note_title.clear();
            ui.set_has_active_note(false);
            ui.set_selected_note_id(SharedString::new());
            ui.set_editor_stats(SharedString::new());
            self.sync_nav_ui(ui);
            return;
        };

        self.loaded_note_title = note.title.clone();
        ui.set_has_active_note(true);
        ui.set_selected_note_id(SharedString::from(note.id.to_string()));
        ui.set_note_title(SharedString::from(note.title.clone()));
        ui.set_note_tags(SharedString::from(note.tags.join(", ")));
        ui.set_note_body(SharedString::from(note.body.clone()));
        ui.set_note_is_locked(note.locked);
        ui.set_note_is_pinned(note.pinned);
        ui.set_active_mode(if note.kind == NoteKind::Canvas { 1 } else { 0 });
        self.sync_nav_ui(ui);

        let chk: Vec<ChecklistItemData> = note
            .checklist
            .iter()
            .map(|c| ChecklistItemData {
                id: SharedString::from(c.id.to_string()),
                text: SharedString::from(c.text.clone()),
                checked: c.checked,
            })
            .collect();
        ui.set_checklist(ModelRc::new(VecModel::from(chk)));

        let atts: Vec<AttachmentData> = note
            .attachments
            .iter()
            .map(|a| AttachmentData {
                id: SharedString::from(a.id.to_string()),
                filename: SharedString::from(a.filename.clone()),
                size_label: SharedString::from(format_bytes(a.size_bytes)),
                mime_type: SharedString::from(a.mime_type.clone()),
            })
            .collect();
        ui.set_attachments(ModelRc::new(VecModel::from(atts)));

        let doc = note.canvas.clone().unwrap_or_else(|| {
            let mut d = CanvasDoc::default();
            if let Ok(store) = self.storage.lock() {
                d.background = if store.config().default_canvas_light {
                    CANVAS_BG_LIGHT
                } else {
                    CANVAS_BG_DARK
                };
            }
            d
        });
        self.canvas = CanvasEngine::new(doc);
        if self.canvas.is_light_background() {
            self.canvas.color = CANVAS_PALETTE[1];
            ui.set_canvas_color_idx(1);
        } else {
            self.canvas.color = CANVAS_PALETTE[0];
            ui.set_canvas_color_idx(0);
        }
        self.render_canvas_to_ui(ui);
        self.refresh_layers_ui(ui);
        self.refresh_preview_and_backlinks(ui);
    }

    pub fn refresh_preview_and_backlinks(&self, ui: &MainWindow) {
        let Some(note) = &self.active_note else {
            ui.set_preview_blocks(ModelRc::new(VecModel::<PreviewBlockData>::default()));
            ui.set_preview_task_done(0);
            ui.set_preview_task_total(0);
            ui.set_editor_stats(SharedString::new());
            ui.set_note_outline(ModelRc::new(VecModel::<OutlineItemData>::default()));
            ui.set_note_backlinks(ModelRc::new(VecModel::<BacklinkData>::default()));
            return;
        };

        let stats = compute_text_stats(&note.body);
        ui.set_editor_stats(SharedString::from(stats.format_compact()));

        let (task_done, task_total) = count_markdown_tasks(&note.body);
        ui.set_preview_task_done(task_done as i32);
        ui.set_preview_task_total(task_total as i32);

        let blocks: Vec<PreviewBlockData> = parse_markdown_blocks(&note.body)
            .into_iter()
            .map(|b| match b {
                MarkdownBlock::Paragraph { text } => PreviewBlockData {
                    kind: 0,
                    text: SharedString::from(text),
                    meta: SharedString::new(),
                    checked: false,
                    line_index: -1,
                },
                MarkdownBlock::Heading { level, text } => PreviewBlockData {
                    kind: level as i32,
                    text: SharedString::from(text),
                    meta: SharedString::new(),
                    checked: false,
                    line_index: -1,
                },
                MarkdownBlock::Bullet { text } => PreviewBlockData {
                    kind: 4,
                    text: SharedString::from(text),
                    meta: SharedString::new(),
                    checked: false,
                    line_index: -1,
                },
                MarkdownBlock::Task {
                    text,
                    checked,
                    line_index,
                } => PreviewBlockData {
                    kind: 5,
                    text: SharedString::from(text),
                    meta: SharedString::new(),
                    checked,
                    line_index: line_index as i32,
                },
                MarkdownBlock::Quote { text } => PreviewBlockData {
                    kind: 6,
                    text: SharedString::from(text),
                    meta: SharedString::new(),
                    checked: false,
                    line_index: -1,
                },
                MarkdownBlock::CodeBlock { lang, code } => PreviewBlockData {
                    kind: 7,
                    text: SharedString::from(code),
                    meta: SharedString::from(lang),
                    checked: false,
                    line_index: -1,
                },
                MarkdownBlock::WikiLink { target, label } => PreviewBlockData {
                    kind: 8,
                    text: SharedString::from(label),
                    meta: SharedString::from(target),
                    checked: false,
                    line_index: -1,
                },
                MarkdownBlock::HorizontalRule => PreviewBlockData {
                    kind: 9,
                    text: SharedString::new(),
                    meta: SharedString::new(),
                    checked: false,
                    line_index: -1,
                },
                MarkdownBlock::Numbered { number, text } => PreviewBlockData {
                    kind: 10,
                    text: SharedString::from(text),
                    meta: SharedString::from(number),
                    checked: false,
                    line_index: -1,
                },
                MarkdownBlock::TableRow { text, is_header } => PreviewBlockData {
                    kind: 11,
                    text: SharedString::from(text),
                    meta: SharedString::new(),
                    checked: is_header,
                    line_index: -1,
                },
            })
            .collect();
        ui.set_preview_blocks(ModelRc::new(VecModel::from(blocks)));

        let outline: Vec<OutlineItemData> = extract_outline(&note.body)
            .into_iter()
            .map(|o| OutlineItemData {
                level: o.level as i32,
                title: SharedString::from(o.title),
                line: o.line as i32,
            })
            .collect();
        ui.set_note_outline(ModelRc::new(VecModel::from(outline)));

        let backlinks: Vec<BacklinkData> = self
            .storage
            .lock()
            .ok()
            .and_then(|s| s.find_backlinks(note.id, &note.title).ok())
            .unwrap_or_default()
            .into_iter()
            .map(|bl| BacklinkData {
                id: SharedString::from(bl.id.to_string()),
                title: SharedString::from(bl.title),
                snippet: SharedString::from(bl.snippet),
            })
            .collect();
        ui.set_note_backlinks(ModelRc::new(VecModel::from(backlinks)));
    }

    pub fn refresh_palette_items(&self, ui: &MainWindow, mode: i32, query: &str) {
        let q = query.trim();
        let q_lc = q.to_lowercase();

        let items: Vec<PaletteItemData> = if mode == 0 {
            // Quick Switcher (Ctrl+O): jump by title or #tag, or create new note
            let tag_mode = q_lc.starts_with('#');
            let needle = q_lc.trim_start_matches('#');
            let all_notes = self
                .storage
                .lock()
                .ok()
                .and_then(|s| s.list_notes("", None).ok())
                .unwrap_or_default();

            let mut exact_match = false;
            let mut list: Vec<PaletteItemData> = all_notes
                .into_iter()
                .filter(|m| {
                    if needle.is_empty() {
                        return true;
                    }
                    if tag_mode {
                        m.tags.iter().any(|t| t.to_lowercase().contains(needle))
                    } else {
                        m.title.to_lowercase().contains(needle)
                            || m.tags.iter().any(|t| t.to_lowercase().contains(needle))
                            || m.preview.to_lowercase().contains(needle)
                    }
                })
                .map(|m| {
                    if !tag_mode && m.title.trim().to_lowercase() == needle {
                        exact_match = true;
                    }
                    let tags_str = m
                        .tags
                        .iter()
                        .map(|t| format!("#{t}"))
                        .collect::<Vec<_>>()
                        .join(" ");
                    let badge = if m.pinned {
                        "★ PIN"
                    } else if m.kind == NoteKind::Canvas {
                        "SZKIC"
                    } else if m.locked {
                        "LOCK"
                    } else {
                        "MD"
                    };
                    PaletteItemData {
                        id: SharedString::from(format!("note:{}", m.id)),
                        title: SharedString::from(if m.title.is_empty() {
                            "Bez tytułu".into()
                        } else {
                            m.title
                        }),
                        subtitle: SharedString::from(if tags_str.is_empty() {
                            m.preview
                        } else {
                            format!("{tags_str} · {}", m.preview)
                        }),
                        badge: SharedString::from(badge),
                    }
                })
                .collect();

            if !q.is_empty() && !tag_mode && !exact_match {
                list.push(PaletteItemData {
                    id: SharedString::from(format!("create:{q}")),
                    title: SharedString::from(format!("+ Utwórz notatkę „{q}”")),
                    subtitle: SharedString::from("Nowa notatka Markdown o tym tytule"),
                    badge: SharedString::from("NOWA"),
                });
            }
            list
        } else if mode == 2 {
            // Note Templates Picker
            let templates = [
                ("tpl:blank", "Pusta notatka", "Czysty dokument Markdown (.md)", "PUSTA"),
                (
                    "tpl:daily",
                    "Notatka dzienna (Daily Note)",
                    "Dzisiejsza data YYYY-MM-DD, sekcja zadań i notatek (#daily)",
                    "Ctrl+D",
                ),
                (
                    "tpl:checklist",
                    "Lista zadań (To-Do)",
                    "Gotowa lista z checkboxami - [ ] (#todo)",
                    "LISTA",
                ),
                (
                    "tpl:technical",
                    "Notatka techniczna",
                    "Problem / objawy / rozwiązanie / blok komend / [[powiązane]] (#tech)",
                    "TECH",
                ),
            ];
            templates
                .into_iter()
                .filter(|(_, title, sub, badge)| {
                    q_lc.is_empty()
                        || title.to_lowercase().contains(&q_lc)
                        || sub.to_lowercase().contains(&q_lc)
                        || badge.to_lowercase().contains(&q_lc)
                })
                .map(|(id, title, sub, badge)| PaletteItemData {
                    id: SharedString::from(id),
                    title: SharedString::from(title),
                    subtitle: SharedString::from(sub),
                    badge: SharedString::from(badge),
                })
                .collect()
        } else {
            // Command Palette (Ctrl+P)
            let is_pinned = self
                .active_note
                .as_ref()
                .map(|n| n.pinned)
                .unwrap_or(false);
            let commands = [
                ("cmd:daily_note", "Notatka dzienna (Daily Note)", "Otwórz lub utwórz dzisiejszą notatkę YYYY-MM-DD", "Ctrl+D"),
                ("cmd:templates", "Nowa notatka z szablonu...", "Pusta, Dzienna, Lista zadań, Notatka techniczna", "SZABLON"),
                ("tpl:technical", "Szablon: Notatka techniczna", "Problem / rozwiązanie / komendy (#tech)", "TECH"),
                ("cmd:new_note", "Nowa notatka Markdown", "Utwórz pusty dokument .md", "Ctrl+N"),
                ("cmd:new_checklist_note", "Nowa lista zadań (+ Lista)", "Utwórz notatkę-listę z szablonem - [ ]", "LISTA"),
                ("cmd:new_canvas", "Nowy szkic wektorowy", "Utwórz nowe płótno tiny-skia", "SZKIC"),
                (
                    "cmd:toggle_preview",
                    "Przełącz Edycja / Split / Podgląd",
                    "Cykl trybów edytora i żywego podglądu Markdown",
                    "SPLIT",
                ),
                (
                    "cmd:toggle_pin",
                    if is_pinned {
                        "Odepnij bieżącą notatkę"
                    } else {
                        "Przypnij bieżącą notatkę"
                    },
                    "Przypięte notatki są zawsze na górze listy",
                    "★ PIN",
                ),
                (
                    "cmd:export_note",
                    "Eksportuj bieżącą notatkę do .md",
                    "Zapisz czystą lokalną kopię Markdown",
                    "EKSPORT",
                ),
                (
                    "cmd:export_all",
                    "Eksportuj całą bazę lokalnie (.md)",
                    "Lokalna kopia wszystkich notatek i załączników bez chmury",
                    "BACKUP",
                ),
                (
                    "cmd:toggle_theme",
                    "Przełącz motyw (Ciemny / Jasny)",
                    "Zmień kolorystykę interfejsu i zapisz w konfiguracji",
                    "MOTYW",
                ),
                (
                    "cmd:open_sync",
                    "Otwórz Synchronizację P2P (iroh)",
                    "Parowanie urządzeń przez QR / token i sync LAN",
                    "SYNC",
                ),
                (
                    "cmd:open_settings",
                    "Otwórz Ustawienia",
                    "Szyfrowany Vault, hasła, tło płótna i skróty",
                    "UST.",
                ),
                (
                    "cmd:switch_canvas",
                    "Przełącz notatkę na Płótno / Markdown",
                    "Przełącz tryb pracy bieżącej notatki",
                    "TRYB",
                ),
                ("cmd:save_note", "Zapisz bieżącą notatkę", "Zapisz zmiany na dysku", "Ctrl+S"),
            ];

            commands
                .into_iter()
                .filter(|(_, title, sub, badge)| {
                    q_lc.is_empty()
                        || title.to_lowercase().contains(&q_lc)
                        || sub.to_lowercase().contains(&q_lc)
                        || badge.to_lowercase().contains(&q_lc)
                })
                .map(|(id, title, sub, badge)| PaletteItemData {
                    id: SharedString::from(id),
                    title: SharedString::from(title),
                    subtitle: SharedString::from(sub),
                    badge: SharedString::from(badge),
                })
                .collect()
        };

        ui.set_palette_items(ModelRc::new(VecModel::from(items)));
        ui.set_palette_selected_index(0);
    }

    pub fn save_active_note(&mut self, ui: &MainWindow) {
        if let Some(note) = &mut self.active_note {
            if note.kind == NoteKind::Canvas || note.canvas.is_some() {
                note.canvas = Some(self.canvas.doc.clone());
            }
            if let Ok(mut store) = self.storage.lock() {
                match store.save_note(note) {
                    Ok(()) => {
                        ui.set_editor_status(SharedString::from(format!(
                            "Zapisano {}",
                            Local::now().format("%H:%M:%S")
                        )));
                    }
                    Err(e) => {
                        ui.set_editor_status(SharedString::from(format!("Błąd zapisu: {e}")));
                    }
                }
            }
        }
        self.refresh_notes_list(ui);
        self.refresh_preview_and_backlinks(ui);
    }

    pub fn ensure_canvas_doc(&mut self) {
        let default_light = self
            .storage
            .lock()
            .map(|s| s.config().default_canvas_light)
            .unwrap_or(false);
        if let Some(note) = &mut self.active_note {
            if note.canvas.is_none() {
                let mut doc = CanvasDoc::default();
                doc.background = if default_light {
                    CANVAS_BG_LIGHT
                } else {
                    CANVAS_BG_DARK
                };
                self.canvas = CanvasEngine::new(doc.clone());
                if default_light {
                    self.canvas.color = CANVAS_PALETTE[1];
                }
                note.canvas = Some(doc);
            }
        }
    }

    pub fn render_canvas_to_ui(&self, ui: &MainWindow) {
        let (w, h) = self.canvas_viewport;
        let (rgba, rw, rh) = self.canvas.render_rgba(w, h);
        let buf = SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(&rgba, rw, rh);
        ui.set_canvas_image(Image::from_rgba8_premultiplied(buf));
        ui.set_canvas_can_undo(self.canvas.can_undo());
        ui.set_canvas_can_redo(self.canvas.can_redo());
        ui.set_canvas_light_bg(self.canvas.is_light_background());
        ui.set_canvas_zoom_label(SharedString::from(format!(
            "{}%",
            (self.canvas.doc.zoom * 100.0).round() as i32
        )));
    }

    pub fn refresh_layers_ui(&self, ui: &MainWindow) {
        let layers: Vec<LayerData> = self
            .canvas
            .doc
            .layers
            .iter()
            .enumerate()
            .map(|(i, l)| LayerData {
                index: i as i32,
                name: SharedString::from(l.name.clone()),
                visible: l.visible,
                active: i == self.canvas.doc.active_layer,
                stroke_count: l.strokes.len() as i32,
            })
            .collect();
        ui.set_canvas_layers(ModelRc::new(VecModel::from(layers)));
    }

    pub fn refresh_peers_ui(&self, ui: &MainWindow) {
        if let Ok(store) = self.storage.lock() {
            let peers: Vec<PeerData> = store
                .config()
                .paired_peers
                .iter()
                .map(|p| PeerData {
                    node_id: SharedString::from(p.node_id.clone()),
                    device_name: SharedString::from(p.device_name.clone()),
                    addrs: SharedString::from(p.direct_addrs.join(", ")),
                    last_synced: SharedString::from(
                        p.last_synced_at
                            .map(format_time)
                            .unwrap_or_else(|| "Nigdy".into()),
                    ),
                })
                .collect();
            ui.set_paired_peers(ModelRc::new(VecModel::from(peers)));
        }

        let lan: Vec<DiscoveredPeerData> = self
            .sync_node
            .as_ref()
            .map(|n| {
                n.discovered_lan_peers()
                    .into_iter()
                    .map(|dp| DiscoveredPeerData {
                        node_id: SharedString::from(dp.node_id),
                        device_name: SharedString::from(dp.device_name),
                        addrs: SharedString::from(
                            dp.addrs
                                .iter()
                                .map(|a| a.to_string())
                                .collect::<Vec<_>>()
                                .join(", "),
                        ),
                    })
                    .collect()
            })
            .unwrap_or_default();
        ui.set_lan_peers(ModelRc::new(VecModel::from(lan)));
    }
}

fn format_time(dt: DateTime<Utc>) -> String {
    let local: DateTime<Local> = dt.into();
    local.format("%d.%m %H:%M").to_string()
}

fn format_bytes(bytes: u64) -> String {
    if bytes < 1024 {
        format!("{bytes} B")
    } else if bytes < 1024 * 1024 {
        format!("{:.1} KB", bytes as f64 / 1024.0)
    } else {
        format!("{:.1} MB", bytes as f64 / (1024.0 * 1024.0))
    }
}
