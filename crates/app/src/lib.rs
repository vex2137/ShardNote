mod qr;
mod state;

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::{Arc, Mutex};

use chrono::{Local, Utc};
use shardnote_core::{
    sanitize_export_filename, toggle_markdown_task_line, CanvasTool, ChecklistItem, CoreError,
    Note, NoteKind, NoteTemplate, Storage, StorageMode, CANVAS_BG_DARK, CANVAS_BG_LIGHT,
};
use shardnote_sync::{PairingTicket, SyncEvent, SyncNode};
use slint::{ComponentHandle, SharedString};
use uuid::Uuid;

use crate::qr::render_qr_image;
use crate::state::{AppState, StorageSyncAdapter, CANVAS_PALETTE};

slint::include_modules!();

#[cfg(target_os = "android")]
#[no_mangle]
pub fn android_main(app: slint::android::AndroidApp) {
    if let Some(dir) = app
        .internal_data_path()
        .or_else(|| app.external_data_path())
    {
        std::env::set_var("SHARDNOTE_DATA_DIR", dir);
    }
    if let Err(err) = slint::android::init(app) {
        eprintln!("ShardNote Android backend init error: {err}");
        return;
    }
    if let Err(err) = run() {
        eprintln!("ShardNote Android runtime error: {err}");
    }
}

pub fn run() -> Result<(), slint::PlatformError> {
    let rt = Arc::new(
        tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .map_err(|e| slint::PlatformError::Other(format!("Tokio runtime error: {e}")))?,
    );

    let data_dir = Storage::default_data_dir();
    let mut storage = Storage::open(&data_dir)
        .map_err(|e| slint::PlatformError::Other(format!("Storage open error: {e}")))?;
    let sync_key = storage
        .get_or_init_sync_secret_key()
        .map_err(|e| slint::PlatformError::Other(format!("Sync key init error: {e}")))?;

    // Seed an initial local welcome note on first start if unlocked and empty.
    if !storage.is_locked() {
        let existing = storage.list_notes("", None).unwrap_or_default();
        if existing.is_empty() {
            let mut welcome = Note::new_markdown("Witaj w ShardNote", &storage.config().device_id);
            welcome.body = "# ShardNote\n\nPrywatny, local-first notatnik bez chmury i bez WebView.\n\n- Lokalne pliki `.md` lub zaszyfrowany Vault (`XChaCha20-Poly1305` + `Argon2id`)\n- Błyskawiczne wyszukiwanie pełnotekstowe SQLite FTS5\n- Wektorowe płótno odręczne (`tiny-skia`) z warstwami i zoomem\n- Szyfrowany sync P2P bez logowania (`iroh` QUIC + `mDNS`)".into();
            welcome.tags = vec!["start".into(), "local-first".into()];
            welcome
                .checklist
                .push(ChecklistItem::new("Przetestuj płótno wektorowe (+ Szkic)"));
            welcome
                .checklist
                .push(ChecklistItem::new("Skonfiguruj szyfrowanie lub parowanie P2P"));
            let _ = storage.save_note(&mut welcome);
        }
    }

    let storage = Arc::new(Mutex::new(storage));
    let sync_adapter = Arc::new(StorageSyncAdapter::new(Arc::clone(&storage), sync_key));

    let window = MainWindow::new()?;
    let state = Rc::new(RefCell::new(AppState::new(
        Arc::clone(&storage),
        Arc::clone(&rt),
    )));

    {
        let mut st = state.borrow_mut();
        st.sync_security_ui(&window);
        st.refresh_notes_list(&window);
        st.refresh_peers_ui(&window);
        // Auto-open the most recent unlocked note on startup.
        if let Ok(guard) = storage.lock() {
            if !guard.is_locked() {
                if let Ok(list) = guard.list_notes("", None) {
                    if let Some(first) = list.first() {
                        if !first.locked {
                            if let Ok(note) = guard.load_note(first.id) {
                                let id = note.id;
                                drop(guard);
                                st.active_note = Some(note);
                                st.push_history(id, &window);
                                st.load_active_note_into_ui(&window);
                            }
                        }
                    }
                }
            }
        }
    }

    // Start iroh P2P SyncNode asynchronously without blocking UI startup.
    {
        let ui_weak = window.as_weak();
        let state_ref = Rc::clone(&state);
        let rt_clone = Arc::clone(&rt);
        let adapter_clone = Arc::clone(&sync_adapter);

        let (tx_node, rx_node) = tokio::sync::oneshot::channel::<Arc<SyncNode>>();

        rt_clone.spawn(async move {
            match SyncNode::start(sync_key, adapter_clone, true).await {
                Ok(node) => {
                    let node = Arc::new(node);
                    let node_id = node.node_id();
                    let ticket_str = node
                        .create_pairing_ticket()
                        .await
                        .and_then(|t| t.encode())
                        .unwrap_or_default();

                    let mut rx_ev = node.subscribe();
                    let _ = tx_node.send(Arc::clone(&node));

                    let ui_init = ui_weak.clone();
                    let _ = slint::invoke_from_event_loop(move || {
                        if let Some(ui) = ui_init.upgrade() {
                            ui.set_local_node_id(SharedString::from(node_id));
                            ui.set_local_ticket(SharedString::from(ticket_str.clone()));
                            ui.set_qr_image(render_qr_image(&ticket_str, 240));
                            ui.set_sync_status(SharedString::from(
                                "Węzeł P2P iroh QUIC aktywny (tryb bezpośredni, bez chmury).",
                            ));
                        }
                    });

                    while let Ok(ev) = rx_ev.recv().await {
                        let ui_ev = ui_weak.clone();
                        let _ = slint::invoke_from_event_loop(move || {
                            if let Some(ui) = ui_ev.upgrade() {
                                match ev {
                                    SyncEvent::Synced(sum) => {
                                        ui.set_sync_status(SharedString::from(format!(
                                            "Zsynchronizowano z {}: pobrano {}, wysłano {}.",
                                            sum.peer_name, sum.pulled, sum.pushed
                                        )));
                                        ui.invoke_refresh_sync_info();
                                    }
                                    SyncEvent::Error(err) => {
                                        ui.set_sync_status(SharedString::from(err));
                                    }
                                    SyncEvent::Started { .. } => {}
                                }
                            }
                        });
                    }
                }
                Err(e) => {
                    let ui_err = ui_weak.clone();
                    let msg = format!("Błąd startu węzła P2P: {e}");
                    let _ = slint::invoke_from_event_loop(move || {
                        if let Some(ui) = ui_err.upgrade() {
                            ui.set_sync_status(SharedString::from(msg));
                        }
                    });
                }
            }
        });

        // Attach SyncNode handle into UI-thread AppState once ready.
        let ui_poll = window.as_weak();
        let timer = slint::Timer::default();
        let rx_holder = Rc::new(RefCell::new(Some(rx_node)));
        timer.start(
            slint::TimerMode::Repeated,
            std::time::Duration::from_millis(120),
            move || {
                let mut opt = rx_holder.borrow_mut();
                if let Some(rx) = opt.as_mut() {
                    if let Ok(node) = rx.try_recv() {
                        state_ref.borrow_mut().sync_node = Some(node);
                        if let Some(ui) = ui_poll.upgrade() {
                            state_ref.borrow().refresh_peers_ui(&ui);
                        }
                        *opt = None;
                    }
                }
            },
        );
        // Keep timer alive for the lifetime of the UI event loop.
        std::mem::forget(timer);
    }

    // ---- Notes & Search Callbacks ----
    {
        let st = Rc::clone(&state);
        let ui_w = window.as_weak();
        window.on_search_changed(move |q| {
            let mut s = st.borrow_mut();
            s.search_query = q.to_string();
            if let Some(ui) = ui_w.upgrade() {
                s.refresh_notes_list(&ui);
            }
        });
    }

    {
        let st = Rc::clone(&state);
        let ui_w = window.as_weak();
        window.on_filter_by_tag(move |tag| {
            let Some(ui) = ui_w.upgrade() else { return };
            let q = format!("#{}", tag.trim().trim_start_matches('#'));
            ui.set_search_query(SharedString::from(q.clone()));
            let mut s = st.borrow_mut();
            s.search_query = q;
            s.refresh_notes_list(&ui);
        });
    }

    {
        let st = Rc::clone(&state);
        let ui_w = window.as_weak();
        window.on_new_markdown_note(move || {
            let Some(ui) = ui_w.upgrade() else { return };
            create_from_template(&st, &ui, &ui_w, NoteTemplate::Blank);
        });
    }

    {
        let st = Rc::clone(&state);
        let ui_w = window.as_weak();
        window.on_new_checklist_note(move || {
            let Some(ui) = ui_w.upgrade() else { return };
            create_from_template(&st, &ui, &ui_w, NoteTemplate::Checklist);
        });
    }

    {
        let st = Rc::clone(&state);
        let ui_w = window.as_weak();
        window.on_open_templates(move || {
            let Some(ui) = ui_w.upgrade() else { return };
            ui.set_palette_mode(2);
            ui.set_palette_query(SharedString::new());
            st.borrow().refresh_palette_items(&ui, 2, "");
            ui.set_show_palette_modal(true);
            let ui_f = ui_w.clone();
            let _ = slint::invoke_from_event_loop(move || {
                if let Some(u) = ui_f.upgrade() {
                    u.invoke_focus_palette_input();
                }
            });
        });
    }

    {
        let st = Rc::clone(&state);
        let ui_w = window.as_weak();
        window.on_open_daily_note(move || {
            let Some(ui) = ui_w.upgrade() else { return };
            create_from_template(&st, &ui, &ui_w, NoteTemplate::Daily);
        });
    }

    {
        let st = Rc::clone(&state);
        let ui_w = window.as_weak();
        window.on_new_canvas_note(move || {
            let Some(ui) = ui_w.upgrade() else { return };
            let mut s = st.borrow_mut();
            s.flush_active_note(&ui);
            let note = {
                let Ok(mut store) = s.storage.lock() else {
                    return;
                };
                if store.is_locked() {
                    return;
                }
                let mut n = Note::new_canvas("Nowy szkic", &store.config().device_id);
                if let Some(c) = &mut n.canvas {
                    c.background = if store.config().default_canvas_light {
                        CANVAS_BG_LIGHT
                    } else {
                        CANVAS_BG_DARK
                    };
                }
                let _ = store.save_note(&mut n);
                n
            };
            let id = note.id;
            s.active_note = Some(note);
            s.push_history(id, &ui);
            s.load_active_note_into_ui(&ui);
            s.refresh_notes_list(&ui);
        });
    }

    {
        let st = Rc::clone(&state);
        let ui_w = window.as_weak();
        window.on_select_note(move |id_str| {
            let Some(ui) = ui_w.upgrade() else { return };
            let Ok(id) = Uuid::parse_str(id_str.as_str()) else {
                return;
            };
            open_note_by_id(&st, &ui, id, true);
        });
    }

    {
        let st = Rc::clone(&state);
        let ui_w = window.as_weak();
        window.on_nav_back(move || {
            let Some(ui) = ui_w.upgrade() else { return };
            let target = {
                let mut s = st.borrow_mut();
                s.flush_active_note(&ui);
                let next = s.step_history(-1);
                s.sync_nav_ui(&ui);
                next
            };
            if let Some(id) = target {
                open_note_by_id(&st, &ui, id, false);
            }
        });
    }

    {
        let st = Rc::clone(&state);
        let ui_w = window.as_weak();
        window.on_nav_forward(move || {
            let Some(ui) = ui_w.upgrade() else { return };
            let target = {
                let mut s = st.borrow_mut();
                s.flush_active_note(&ui);
                let next = s.step_history(1);
                s.sync_nav_ui(&ui);
                next
            };
            if let Some(id) = target {
                open_note_by_id(&st, &ui, id, false);
            }
        });
    }

    {
        let st = Rc::clone(&state);
        let ui_w = window.as_weak();
        window.on_export_note(move || {
            let Some(ui) = ui_w.upgrade() else { return };
            let (note_opt, storage_arc, rt_arc) = {
                let mut s = st.borrow_mut();
                s.flush_active_note(&ui);
                (
                    s.active_note.clone(),
                    Arc::clone(&s.storage),
                    Arc::clone(&s.rt),
                )
            };
            let Some(note) = note_opt else { return };
            let suggested = format!("{}.md", sanitize_export_filename(&note.title));

            #[cfg(not(target_os = "android"))]
            {
                let ui_inner = ui_w.clone();
                rt_arc.spawn(async move {
                    if let Some(handle) = rfd::AsyncFileDialog::new()
                        .set_file_name(&suggested)
                        .add_filter("Markdown", &["md"])
                        .save_file()
                        .await
                    {
                        let dest = handle.path().to_path_buf();
                        let res = storage_arc
                            .lock()
                            .ok()
                            .map(|store| store.export_note_markdown(&note, &dest));
                        let _ = slint::invoke_from_event_loop(move || {
                            if let Some(u) = ui_inner.upgrade() {
                                match res {
                                    Some(Ok(())) => u.set_editor_status(SharedString::from(
                                        format!("Wyeksportowano: {}", dest.display()),
                                    )),
                                    Some(Err(e)) => u.set_editor_status(SharedString::from(
                                        format!("Błąd eksportu: {e}"),
                                    )),
                                    None => {}
                                }
                            }
                        });
                    }
                });
            }
            #[cfg(target_os = "android")]
            {
                let _ = rt_arc;
                let res = storage_arc.lock().ok().map(|store| {
                    let dest = store.root_dir().join("exports").join(&suggested);
                    store.export_note_markdown(&note, &dest).map(|_| dest)
                });
                match res {
                    Some(Ok(dest)) => ui.set_editor_status(SharedString::from(format!(
                        "Wyeksportowano: {}",
                        dest.display()
                    ))),
                    Some(Err(e)) => {
                        ui.set_editor_status(SharedString::from(format!("Błąd eksportu: {e}")))
                    }
                    None => {}
                }
            }
        });
    }

    {
        let st = Rc::clone(&state);
        let ui_w = window.as_weak();
        window.on_export_all_vault(move || {
            let Some(ui) = ui_w.upgrade() else { return };
            let (storage_arc, rt_arc) = {
                let mut s = st.borrow_mut();
                s.flush_active_note(&ui);
                (Arc::clone(&s.storage), Arc::clone(&s.rt))
            };

            #[cfg(not(target_os = "android"))]
            {
                let ui_inner = ui_w.clone();
                rt_arc.spawn(async move {
                    if let Some(handle) = rfd::AsyncFileDialog::new().pick_folder().await {
                        let stamp = Local::now().format("%Y-%m-%d_%H%M").to_string();
                        let dest = handle.path().join(format!("ShardNote_backup_{stamp}"));
                        let res = storage_arc
                            .lock()
                            .ok()
                            .map(|store| store.export_all_to_folder(&dest));
                        let _ = slint::invoke_from_event_loop(move || {
                            if let Some(u) = ui_inner.upgrade() {
                                match res {
                                    Some(Ok(count)) => {
                                        let msg = format!(
                                            "Wyeksportowano {count} notatek do {}",
                                            dest.display()
                                        );
                                        u.set_settings_feedback(SharedString::from(msg.clone()));
                                        u.set_editor_status(SharedString::from(msg));
                                    }
                                    Some(Err(e)) => {
                                        u.set_settings_feedback(SharedString::from(format!(
                                            "Błąd eksportu: {e}"
                                        )));
                                    }
                                    None => {}
                                }
                            }
                        });
                    }
                });
            }
            #[cfg(target_os = "android")]
            {
                let _ = rt_arc;
                let stamp = Local::now().format("%Y-%m-%d_%H%M").to_string();
                let res = storage_arc.lock().ok().map(|store| {
                    let dest = store
                        .root_dir()
                        .join("exports")
                        .join(format!("ShardNote_backup_{stamp}"));
                    store
                        .export_all_to_folder(&dest)
                        .map(|count| (count, dest))
                });
                match res {
                    Some(Ok((count, dest))) => {
                        let msg = format!("Wyeksportowano {count} notatek do {}", dest.display());
                        ui.set_settings_feedback(SharedString::from(msg.clone()));
                        ui.set_editor_status(SharedString::from(msg));
                    }
                    Some(Err(e)) => {
                        ui.set_settings_feedback(SharedString::from(format!("Błąd eksportu: {e}")))
                    }
                    None => {}
                }
            }
        });
    }

    {
        let st = Rc::clone(&state);
        let ui_w = window.as_weak();
        window.on_delete_note(move |id_str| {
            let Some(ui) = ui_w.upgrade() else { return };
            let Ok(id) = Uuid::parse_str(id_str.as_str()) else {
                return;
            };
            let mut s = st.borrow_mut();
            let backup = {
                if let Ok(mut store) = s.storage.lock() {
                    let loaded = store.load_note(id).ok();
                    let _ = store.delete_note(id);
                    loaded
                } else {
                    None
                }
            };
            if let Some(mut saved) = backup {
                saved.deleted = false;
                let title = if saved.title.trim().is_empty() {
                    "Bez tytułu".to_string()
                } else {
                    saved.title.clone()
                };
                s.last_deleted_note = Some(saved);
                ui.set_undo_delete_title(SharedString::from(title));
                ui.set_undo_delete_visible(true);
            }
            if s.active_note.as_ref().map(|n| n.id) == Some(id) {
                s.active_note = None;
                s.load_active_note_into_ui(&ui);
            }
            s.refresh_notes_list(&ui);
        });
    }

    {
        let st = Rc::clone(&state);
        let ui_w = window.as_weak();
        window.on_undo_delete_note(move || {
            let Some(ui) = ui_w.upgrade() else { return };
            let mut s = st.borrow_mut();
            let Some(mut restored) = s.last_deleted_note.take() else {
                ui.set_undo_delete_visible(false);
                return;
            };
            restored.deleted = false;
            if let Ok(mut store) = s.storage.lock() {
                let _ = store.save_note(&mut restored);
            }
            s.active_note = Some(restored);
            ui.set_undo_delete_visible(false);
            s.load_active_note_into_ui(&ui);
            s.refresh_notes_list(&ui);
        });
    }

    // ---- Editor & Checklist & Attachments Callbacks ----
    {
        let st = Rc::clone(&state);
        let ui_w = window.as_weak();
        window.on_title_edited(move |val| {
            let mut s = st.borrow_mut();
            if let Some(n) = &mut s.active_note {
                n.title = val.to_string();
            }
            if let Some(ui) = ui_w.upgrade() {
                s.save_active_note(&ui);
            }
        });
    }

    {
        let st = Rc::clone(&state);
        let ui_w = window.as_weak();
        window.on_tags_edited(move |val| {
            let mut s = st.borrow_mut();
            if let Some(n) = &mut s.active_note {
                n.tags = val
                    .split(',')
                    .map(|t| t.trim().trim_start_matches('#').to_string())
                    .filter(|t| !t.is_empty())
                    .collect();
            }
            if let Some(ui) = ui_w.upgrade() {
                s.save_active_note(&ui);
            }
        });
    }

    {
        let st = Rc::clone(&state);
        let ui_w = window.as_weak();
        window.on_body_edited(move |val| {
            let mut s = st.borrow_mut();
            if let Some(n) = &mut s.active_note {
                n.body = val.to_string();
            }
            if let Some(ui) = ui_w.upgrade() {
                s.save_active_note(&ui);
            }
        });
    }

    {
        let st = Rc::clone(&state);
        let ui_w = window.as_weak();
        window.on_markdown_insert(move |kind, anchor, cursor| {
            let Some(ui) = ui_w.upgrade() else { return };
            let mut s = st.borrow_mut();
            let mut new_sel: Option<(i32, i32)> = None;
            if let Some(n) = &mut s.active_note {
                // Keep in sync with any uncommitted text in the editor.
                let current_text = ui.get_note_body().to_string();
                let (updated, new_a, new_c) =
                    apply_markdown_format(&current_text, kind.as_str(), anchor, cursor);
                n.body = updated;
                ui.set_note_body(SharedString::from(n.body.clone()));
                new_sel = Some((new_a, new_c));
            }
            s.save_active_note(&ui);
            if let Some((na, nc)) = new_sel {
                let ui_focus = ui_w.clone();
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(u) = ui_focus.upgrade() {
                        u.invoke_focus_editor_selection(na, nc);
                    }
                });
            }
        });
    }

    {
        let ui_w = window.as_weak();
        window.on_body_copied(move || {
            if let Some(ui) = ui_w.upgrade() {
                ui.set_editor_status(SharedString::from("Skopiowano treść do schowka"));
            }
        });
    }

    {
        let st = Rc::clone(&state);
        let ui_w = window.as_weak();
        window.on_set_view_mode(move |mode| {
            let Some(ui) = ui_w.upgrade() else { return };
            let clamped = mode.clamp(0, 2);
            ui.set_view_mode(clamped);
            if clamped == 1 || clamped == 2 {
                st.borrow().refresh_preview_and_backlinks(&ui);
            }
        });
    }

    {
        let st = Rc::clone(&state);
        let ui_w = window.as_weak();
        window.on_toggle_pin_note(move || {
            let Some(ui) = ui_w.upgrade() else { return };
            let mut s = st.borrow_mut();
            if let Some(n) = &mut s.active_note {
                n.pinned = !n.pinned;
                ui.set_note_is_pinned(n.pinned);
            }
            s.save_active_note(&ui);
        });
    }

    {
        let st = Rc::clone(&state);
        let ui_w = window.as_weak();
        window.on_toggle_preview_task(move |line_idx| {
            let Some(ui) = ui_w.upgrade() else { return };
            if line_idx < 0 {
                return;
            }
            let mut s = st.borrow_mut();
            if let Some(n) = &mut s.active_note {
                n.body = toggle_markdown_task_line(&n.body, line_idx as usize);
                ui.set_note_body(SharedString::from(n.body.clone()));
            }
            s.save_active_note(&ui);
        });
    }

    {
        let st = Rc::clone(&state);
        let ui_w = window.as_weak();
        window.on_open_wikilink(move |target| {
            let Some(ui) = ui_w.upgrade() else { return };
            let title = target.trim().to_string();
            if title.is_empty() {
                return;
            }
            st.borrow_mut().flush_active_note(&ui);
            let existing_id = st
                .borrow()
                .storage
                .lock()
                .ok()
                .and_then(|store| store.find_note_by_title(&title).ok().flatten());
            if let Some(id) = existing_id {
                open_note_by_id(&st, &ui, id, true);
                return;
            }
            let mut s = st.borrow_mut();
            let note = {
                let Ok(mut store) = s.storage.lock() else {
                    return;
                };
                if store.is_locked() {
                    return;
                }
                let mut n = Note::new_markdown(title.clone(), &store.config().device_id);
                n.body = format!("# {title}\n\n");
                let _ = store.save_note(&mut n);
                n
            };
            let id = note.id;
            s.active_note = Some(note);
            s.push_history(id, &ui);
            ui.set_view_mode(0);
            s.load_active_note_into_ui(&ui);
            s.refresh_notes_list(&ui);
        });
    }

    // ---- Quick Switcher (Ctrl+O) & Command Palette (Ctrl+P) ----
    {
        let st = Rc::clone(&state);
        let ui_w = window.as_weak();
        window.on_open_quick_switcher(move || {
            let Some(ui) = ui_w.upgrade() else { return };
            ui.set_palette_mode(0);
            ui.set_palette_query(SharedString::new());
            st.borrow().refresh_palette_items(&ui, 0, "");
            ui.set_show_palette_modal(true);
            let ui_f = ui_w.clone();
            let _ = slint::invoke_from_event_loop(move || {
                if let Some(u) = ui_f.upgrade() {
                    u.invoke_focus_palette_input();
                }
            });
        });
    }

    {
        let st = Rc::clone(&state);
        let ui_w = window.as_weak();
        window.on_open_command_palette(move || {
            let Some(ui) = ui_w.upgrade() else { return };
            ui.set_palette_mode(1);
            ui.set_palette_query(SharedString::new());
            st.borrow().refresh_palette_items(&ui, 1, "");
            ui.set_show_palette_modal(true);
            let ui_f = ui_w.clone();
            let _ = slint::invoke_from_event_loop(move || {
                if let Some(u) = ui_f.upgrade() {
                    u.invoke_focus_palette_input();
                }
            });
        });
    }

    {
        let st = Rc::clone(&state);
        let ui_w = window.as_weak();
        window.on_palette_query_changed(move |q| {
            let Some(ui) = ui_w.upgrade() else { return };
            let mode = ui.get_palette_mode();
            st.borrow().refresh_palette_items(&ui, mode, q.as_str());
        });
    }

    {
        let st = Rc::clone(&state);
        let ui_w = window.as_weak();
        window.on_palette_execute(move |item_id| {
            let Some(ui) = ui_w.upgrade() else { return };
            ui.set_show_palette_modal(false);
            let id = item_id.as_str();
            if let Some(note_id) = id.strip_prefix("note:") {
                ui.invoke_select_note(SharedString::from(note_id));
            } else if let Some(title) = id.strip_prefix("create:") {
                ui.invoke_open_wikilink(SharedString::from(title));
            } else {
                match id {
                    "tpl:blank" => create_from_template(&st, &ui, &ui_w, NoteTemplate::Blank),
                    "tpl:daily" | "cmd:daily_note" => {
                        create_from_template(&st, &ui, &ui_w, NoteTemplate::Daily)
                    }
                    "tpl:checklist" | "cmd:new_checklist_note" => {
                        create_from_template(&st, &ui, &ui_w, NoteTemplate::Checklist)
                    }
                    "tpl:technical" => {
                        create_from_template(&st, &ui, &ui_w, NoteTemplate::Technical)
                    }
                    "cmd:templates" => ui.invoke_open_templates(),
                    "cmd:new_note" => ui.invoke_new_markdown_note(),
                    "cmd:new_canvas" => ui.invoke_new_canvas_note(),
                    "cmd:toggle_preview" => {
                        let next = (ui.get_view_mode() + 1) % 3;
                        ui.invoke_set_view_mode(next);
                    }
                    "cmd:toggle_pin" => ui.invoke_toggle_pin_note(),
                    "cmd:export_note" => ui.invoke_export_note(),
                    "cmd:export_all" => ui.invoke_export_all_vault(),
                    "cmd:toggle_theme" => {
                        let next = !ui.get_dark_theme();
                        ui.invoke_set_dark_theme(next);
                    }
                    "cmd:open_sync" => ui.invoke_open_sync_modal(),
                    "cmd:open_settings" => ui.set_show_settings_modal(true),
                    "cmd:switch_canvas" => {
                        let next = if ui.get_active_mode() == 0 { 1 } else { 0 };
                        ui.invoke_switch_mode(next);
                    }
                    "cmd:save_note" => ui.invoke_save_now(),
                    _ => {}
                }
            }
        });
    }

    {
        let st = Rc::clone(&state);
        let ui_w = window.as_weak();
        window.on_save_now(move || {
            if let Some(ui) = ui_w.upgrade() {
                let mut s = st.borrow_mut();
                s.flush_active_note(&ui);
                s.save_active_note(&ui);
            }
        });
    }

    {
        let st = Rc::clone(&state);
        let ui_w = window.as_weak();
        window.on_switch_mode(move |mode| {
            let Some(ui) = ui_w.upgrade() else { return };
            let mut s = st.borrow_mut();
            if mode == 1 {
                s.ensure_canvas_doc();
                if let Some(n) = &mut s.active_note {
                    n.kind = NoteKind::Canvas;
                }
                s.render_canvas_to_ui(&ui);
                s.refresh_layers_ui(&ui);
            } else {
                let doc = s.canvas.doc.clone();
                if let Some(n) = &mut s.active_note {
                    n.canvas = Some(doc);
                    n.kind = NoteKind::Markdown;
                }
            }
            ui.set_active_mode(mode);
            s.save_active_note(&ui);
        });
    }

    {
        let st = Rc::clone(&state);
        let ui_w = window.as_weak();
        window.on_add_checklist_item(move |text| {
            let Some(ui) = ui_w.upgrade() else { return };
            let mut s = st.borrow_mut();
            if let Some(n) = &mut s.active_note {
                n.checklist.push(ChecklistItem::new(text.trim()));
            }
            s.save_active_note(&ui);
            s.load_active_note_into_ui(&ui);
        });
    }

    {
        let st = Rc::clone(&state);
        let ui_w = window.as_weak();
        window.on_toggle_checklist_item(move |id_str| {
            let Some(ui) = ui_w.upgrade() else { return };
            let Ok(id) = Uuid::parse_str(id_str.as_str()) else {
                return;
            };
            let mut s = st.borrow_mut();
            if let Some(n) = &mut s.active_note {
                if let Some(item) = n.checklist.iter_mut().find(|c| c.id == id) {
                    item.checked = !item.checked;
                }
            }
            s.save_active_note(&ui);
            s.load_active_note_into_ui(&ui);
        });
    }

    {
        let st = Rc::clone(&state);
        let ui_w = window.as_weak();
        window.on_remove_checklist_item(move |id_str| {
            let Some(ui) = ui_w.upgrade() else { return };
            let Ok(id) = Uuid::parse_str(id_str.as_str()) else {
                return;
            };
            let mut s = st.borrow_mut();
            if let Some(n) = &mut s.active_note {
                n.checklist.retain(|c| c.id != id);
            }
            s.save_active_note(&ui);
            s.load_active_note_into_ui(&ui);
        });
    }

    {
        let st = Rc::clone(&state);
        let ui_w = window.as_weak();
        window.on_clear_completed_checklist(move || {
            let Some(ui) = ui_w.upgrade() else { return };
            let mut s = st.borrow_mut();
            if let Some(n) = &mut s.active_note {
                n.checklist.retain(|c| !c.checked);
            }
            s.save_active_note(&ui);
            s.load_active_note_into_ui(&ui);
        });
    }

    {
        let st = Rc::clone(&state);
        let ui_w = window.as_weak();
        window.on_attach_file(move || {
            #[cfg(not(target_os = "android"))]
            {
                let Some(ui) = ui_w.upgrade() else { return };
                let (note_id, storage_arc, rt_arc) = {
                    let mut s = st.borrow_mut();
                    s.flush_active_note(&ui);
                    let Some(id) = s.active_note.as_ref().map(|n| n.id) else {
                        return;
                    };
                    (id, Arc::clone(&s.storage), Arc::clone(&s.rt))
                };
                let ui_inner = ui_w.clone();
                rt_arc.spawn(async move {
                    if let Some(handle) = rfd::AsyncFileDialog::new().pick_file().await {
                        let path = handle.path().to_path_buf();
                        let res = {
                            storage_arc.lock().ok().and_then(|mut store| {
                                store.load_note(note_id).ok().map(|mut note| {
                                    store.add_attachment(&mut note, &path).map(|_| note)
                                })
                            })
                        };
                        let _ = slint::invoke_from_event_loop(move || {
                            if let Some(ui) = ui_inner.upgrade() {
                                match res {
                                    Some(Ok(_)) => {
                                        ui.invoke_refresh_sync_info();
                                    }
                                    Some(Err(e)) => {
                                        ui.set_editor_status(SharedString::from(format!(
                                            "Błąd załącznika: {e}"
                                        )));
                                    }
                                    None => {}
                                }
                            }
                        });
                    }
                });
            }
            #[cfg(target_os = "android")]
            {
                if let Some(ui) = ui_w.upgrade() {
                    ui.set_editor_status(SharedString::from(
                        "Wybór plików systemowych używa natywnego schowka/SAF na Androidzie.",
                    ));
                }
            }
        });
    }

    {
        let st = Rc::clone(&state);
        let ui_w = window.as_weak();
        window.on_remove_attachment(move |id_str| {
            let Some(ui) = ui_w.upgrade() else { return };
            let Ok(id) = Uuid::parse_str(id_str.as_str()) else {
                return;
            };
            let mut s = st.borrow_mut();
            let storage_arc = Arc::clone(&s.storage);
            if let Ok(mut store) = storage_arc.lock() {
                if let Some(note) = &mut s.active_note {
                    let _ = store.remove_attachment(note, id);
                }
            }
            s.load_active_note_into_ui(&ui);
        });
    }

    // ---- Canvas Callbacks ----
    {
        let st = Rc::clone(&state);
        let ui_w = window.as_weak();
        window.on_canvas_select_tool(move |t| {
            let mut s = st.borrow_mut();
            s.canvas.tool = match t {
                1 => CanvasTool::Highlighter,
                2 => CanvasTool::Eraser,
                3 => CanvasTool::Pan,
                _ => CanvasTool::Pen,
            };
            if let Some(ui) = ui_w.upgrade() {
                ui.set_canvas_tool(t);
            }
        });
    }

    {
        let st = Rc::clone(&state);
        let ui_w = window.as_weak();
        window.on_canvas_select_color(move |idx| {
            let mut s = st.borrow_mut();
            if let Some(col) = CANVAS_PALETTE.get(idx as usize) {
                s.canvas.color = *col;
                if let Some(ui) = ui_w.upgrade() {
                    ui.set_canvas_color_idx(idx);
                }
            }
        });
    }

    {
        let st = Rc::clone(&state);
        let ui_w = window.as_weak();
        window.on_canvas_select_width(move |w| {
            let mut s = st.borrow_mut();
            s.canvas.stroke_width = w.clamp(1.0, 48.0);
            if let Some(ui) = ui_w.upgrade() {
                ui.set_canvas_stroke_width(s.canvas.stroke_width);
            }
        });
    }

    {
        let st = Rc::clone(&state);
        let ui_w = window.as_weak();
        window.on_canvas_toggle_bg(move || {
            let Some(ui) = ui_w.upgrade() else { return };
            let mut s = st.borrow_mut();
            let to_light = !s.canvas.is_light_background();
            s.canvas.set_light_background(to_light);
            // Auto-flip white <-> black brush so stroke remains clearly visible.
            if to_light && s.canvas.color == CANVAS_PALETTE[0] {
                s.canvas.color = CANVAS_PALETTE[1];
                ui.set_canvas_color_idx(1);
            } else if !to_light && s.canvas.color == CANVAS_PALETTE[1] {
                s.canvas.color = CANVAS_PALETTE[0];
                ui.set_canvas_color_idx(0);
            }
            s.render_canvas_to_ui(&ui);
            s.save_active_note(&ui);
        });
    }

    {
        let st = Rc::clone(&state);
        let ui_w = window.as_weak();
        window.on_canvas_pointer_down(move |x, y, force_pan, vw, vh| {
            let Some(ui) = ui_w.upgrade() else { return };
            let mut s = st.borrow_mut();
            if vw > 64.0 && vh > 64.0 {
                s.canvas_viewport = (vw as u32, vh as u32);
            }
            s.canvas.pointer_down(x, y, force_pan);
            s.render_canvas_to_ui(&ui);
        });
    }

    {
        let st = Rc::clone(&state);
        let ui_w = window.as_weak();
        window.on_canvas_pointer_move(move |x, y, vw, vh| {
            let Some(ui) = ui_w.upgrade() else { return };
            let mut s = st.borrow_mut();
            if vw > 64.0 && vh > 64.0 {
                s.canvas_viewport = (vw as u32, vh as u32);
            }
            s.canvas.pointer_move(x, y);
            s.render_canvas_to_ui(&ui);
        });
    }

    {
        let st = Rc::clone(&state);
        let ui_w = window.as_weak();
        window.on_canvas_pointer_up(move |_x, _y| {
            let Some(ui) = ui_w.upgrade() else { return };
            let mut s = st.borrow_mut();
            if s.canvas.pointer_up() {
                s.render_canvas_to_ui(&ui);
                s.refresh_layers_ui(&ui);
                s.save_active_note(&ui);
            }
        });
    }

    {
        let st = Rc::clone(&state);
        let ui_w = window.as_weak();
        window.on_canvas_scroll(move |dy, x, y, vw, vh| {
            let Some(ui) = ui_w.upgrade() else { return };
            let mut s = st.borrow_mut();
            if vw > 64.0 && vh > 64.0 {
                s.canvas_viewport = (vw as u32, vh as u32);
            }
            let factor = if dy > 0.0 { 1.12 } else { 1.0 / 1.12 };
            s.canvas.zoom_at(factor, x, y);
            s.render_canvas_to_ui(&ui);
        });
    }

    {
        let st = Rc::clone(&state);
        let ui_w = window.as_weak();
        window.on_canvas_resized(move |vw, vh| {
            let Some(ui) = ui_w.upgrade() else { return };
            if vw > 64.0 && vh > 64.0 {
                let mut s = st.borrow_mut();
                let new_vp = (vw as u32, vh as u32);
                if new_vp != s.canvas_viewport {
                    s.canvas_viewport = new_vp;
                    s.render_canvas_to_ui(&ui);
                }
            }
        });
    }

    {
        let st = Rc::clone(&state);
        let ui_w = window.as_weak();
        window.on_canvas_undo(move || {
            let Some(ui) = ui_w.upgrade() else { return };
            let mut s = st.borrow_mut();
            if s.canvas.undo() {
                s.render_canvas_to_ui(&ui);
                s.refresh_layers_ui(&ui);
                s.save_active_note(&ui);
            }
        });
    }

    {
        let st = Rc::clone(&state);
        let ui_w = window.as_weak();
        window.on_canvas_redo(move || {
            let Some(ui) = ui_w.upgrade() else { return };
            let mut s = st.borrow_mut();
            if s.canvas.redo() {
                s.render_canvas_to_ui(&ui);
                s.refresh_layers_ui(&ui);
                s.save_active_note(&ui);
            }
        });
    }

    {
        let st = Rc::clone(&state);
        let ui_w = window.as_weak();
        window.on_canvas_zoom_in(move || {
            let Some(ui) = ui_w.upgrade() else { return };
            let mut s = st.borrow_mut();
            let (w, h) = s.canvas_viewport;
            s.canvas.zoom_at(1.2, w as f32 * 0.5, h as f32 * 0.5);
            s.render_canvas_to_ui(&ui);
        });
    }

    {
        let st = Rc::clone(&state);
        let ui_w = window.as_weak();
        window.on_canvas_zoom_out(move || {
            let Some(ui) = ui_w.upgrade() else { return };
            let mut s = st.borrow_mut();
            let (w, h) = s.canvas_viewport;
            s.canvas.zoom_at(1.0 / 1.2, w as f32 * 0.5, h as f32 * 0.5);
            s.render_canvas_to_ui(&ui);
        });
    }

    {
        let st = Rc::clone(&state);
        let ui_w = window.as_weak();
        window.on_canvas_reset_view(move || {
            let Some(ui) = ui_w.upgrade() else { return };
            let mut s = st.borrow_mut();
            s.canvas.reset_view();
            s.render_canvas_to_ui(&ui);
        });
    }

    {
        let st = Rc::clone(&state);
        let ui_w = window.as_weak();
        window.on_canvas_clear_layer(move || {
            let Some(ui) = ui_w.upgrade() else { return };
            let mut s = st.borrow_mut();
            s.canvas.clear_active_layer();
            s.render_canvas_to_ui(&ui);
            s.refresh_layers_ui(&ui);
            s.save_active_note(&ui);
        });
    }

    {
        let st = Rc::clone(&state);
        let ui_w = window.as_weak();
        window.on_canvas_add_layer(move || {
            let Some(ui) = ui_w.upgrade() else { return };
            let mut s = st.borrow_mut();
            s.canvas.add_layer();
            s.refresh_layers_ui(&ui);
            s.save_active_note(&ui);
        });
    }

    {
        let st = Rc::clone(&state);
        let ui_w = window.as_weak();
        window.on_canvas_remove_layer(move |idx| {
            let Some(ui) = ui_w.upgrade() else { return };
            let mut s = st.borrow_mut();
            if s.canvas.remove_layer(idx as usize) {
                s.render_canvas_to_ui(&ui);
                s.refresh_layers_ui(&ui);
                s.save_active_note(&ui);
            }
        });
    }

    {
        let st = Rc::clone(&state);
        let ui_w = window.as_weak();
        window.on_canvas_select_layer(move |idx| {
            let Some(ui) = ui_w.upgrade() else { return };
            let mut s = st.borrow_mut();
            s.canvas.select_layer(idx as usize);
            s.refresh_layers_ui(&ui);
        });
    }

    {
        let st = Rc::clone(&state);
        let ui_w = window.as_weak();
        window.on_canvas_toggle_layer_visibility(move |idx| {
            let Some(ui) = ui_w.upgrade() else { return };
            let mut s = st.borrow_mut();
            s.canvas.toggle_layer_visibility(idx as usize);
            s.render_canvas_to_ui(&ui);
            s.refresh_layers_ui(&ui);
            s.save_active_note(&ui);
        });
    }

    // ---- Security, Vault & Per-Note Lock Callbacks ----
    {
        let st = Rc::clone(&state);
        let ui_w = window.as_weak();
        window.on_unlock_vault(move |pwd| {
            let Some(ui) = ui_w.upgrade() else { return };
            let s = st.borrow();
            let res = {
                let Ok(mut store) = s.storage.lock() else {
                    return;
                };
                store.unlock_vault(pwd.as_str())
            };
            match res {
                Ok(()) => {
                    ui.set_unlock_error(SharedString::new());
                    s.sync_security_ui(&ui);
                    s.refresh_notes_list(&ui);
                }
                Err(e) => {
                    ui.set_unlock_error(SharedString::from(format!("Niepoprawne hasło: {e}")));
                }
            }
        });
    }

    {
        let st = Rc::clone(&state);
        let ui_w = window.as_weak();
        window.on_lock_app_now(move || {
            let Some(ui) = ui_w.upgrade() else { return };
            let mut s = st.borrow_mut();
            s.flush_active_note(&ui);
            if let Ok(mut store) = s.storage.lock() {
                store.lock_vault();
            }
            s.active_note = None;
            s.nav_history.clear();
            s.nav_index = None;
            s.load_active_note_into_ui(&ui);
            s.sync_security_ui(&ui);
            s.refresh_notes_list(&ui);
        });
    }

    {
        let st = Rc::clone(&state);
        let ui_w = window.as_weak();
        window.on_set_dark_theme(move |dark| {
            let Some(ui) = ui_w.upgrade() else { return };
            let s = st.borrow();
            if let Ok(mut store) = s.storage.lock() {
                store.config_mut().dark_theme = dark;
                let _ = store.save_config();
            }
            ui.set_dark_theme(dark);
            ui.global::<Theme>().set_dark_mode(dark);
        });
    }

    {
        let st = Rc::clone(&state);
        let ui_w = window.as_weak();
        window.on_set_default_canvas_light(move |light| {
            let Some(ui) = ui_w.upgrade() else { return };
            let s = st.borrow();
            if let Ok(mut store) = s.storage.lock() {
                store.config_mut().default_canvas_light = light;
                let _ = store.save_config();
            }
            ui.set_default_canvas_light(light);
            ui.set_settings_feedback(SharedString::from(if light {
                "Domyślne tło nowych szkiców: jasne (#F8FAFC)."
            } else {
                "Domyślne tło nowych szkiców: ciemne (#12141C)."
            }));
        });
    }

    {
        let st = Rc::clone(&state);
        let ui_w = window.as_weak();
        window.on_apply_storage_mode(move |encrypted, pwd| {
            let Some(ui) = ui_w.upgrade() else { return };
            let s = st.borrow();
            let mode = if encrypted {
                StorageMode::EncryptedVault
            } else {
                StorageMode::PlainFiles
            };
            let res = {
                let Ok(mut store) = s.storage.lock() else {
                    return;
                };
                let pwd_opt = if pwd.is_empty() {
                    None
                } else {
                    Some(pwd.as_str())
                };
                store.set_storage_mode(mode, pwd_opt)
            };
            match res {
                Ok(()) => {
                    ui.set_settings_feedback(SharedString::from(if encrypted {
                        "Przełączono na szyfrowany Vault (XChaCha20-Poly1305)."
                    } else {
                        "Przełączono na zwykłe pliki Markdown (.md)."
                    }));
                    s.sync_security_ui(&ui);
                    s.refresh_notes_list(&ui);
                }
                Err(e) => {
                    ui.set_settings_feedback(SharedString::from(format!("Błąd: {e}")));
                }
            }
        });
    }

    {
        let st = Rc::clone(&state);
        let ui_w = window.as_weak();
        window.on_toggle_app_lock(move |enable, pwd| {
            let Some(ui) = ui_w.upgrade() else { return };
            let s = st.borrow();
            let res = {
                let Ok(mut store) = s.storage.lock() else {
                    return;
                };
                if enable {
                    store.enable_app_lock(pwd.as_str())
                } else {
                    store.disable_app_lock(pwd.as_str())
                }
            };
            match res {
                Ok(()) => {
                    ui.set_settings_feedback(SharedString::from(if enable {
                        "Włączono blokadę całej aplikacji hasłem."
                    } else {
                        "Wyłączono blokadę całej aplikacji."
                    }));
                    s.sync_security_ui(&ui);
                }
                Err(e) => {
                    ui.set_settings_feedback(SharedString::from(format!("Błąd: {e}")));
                }
            }
        });
    }

    {
        let st = Rc::clone(&state);
        let ui_w = window.as_weak();
        window.on_set_note_lock(move |lock, pwd| {
            let Some(ui) = ui_w.upgrade() else { return };
            let mut s = st.borrow_mut();
            let Some(note_id) = s.active_note.as_ref().map(|n| n.id) else {
                return;
            };
            let res = {
                let Ok(mut store) = s.storage.lock() else {
                    return;
                };
                if lock {
                    store.lock_note_with_password(note_id, pwd.as_str())
                } else {
                    store.remove_note_password(note_id, pwd.as_str())
                }
            };
            match res {
                Ok(()) => {
                    if lock {
                        s.active_note = None;
                        s.load_active_note_into_ui(&ui);
                        ui.set_settings_feedback(SharedString::from(
                            "Notatka została zaszyfrowana i zablokowana hasłem.",
                        ));
                    } else {
                        let reloaded = s
                            .storage
                            .lock()
                            .ok()
                            .and_then(|store| store.load_note(note_id).ok());
                        if let Some(n) = reloaded {
                            s.active_note = Some(n);
                            s.load_active_note_into_ui(&ui);
                        }
                        ui.set_settings_feedback(SharedString::from(
                            "Zdjęto blokadę hasłem z notatki.",
                        ));
                    }
                    s.refresh_notes_list(&ui);
                }
                Err(e) => {
                    ui.set_settings_feedback(SharedString::from(format!("Błąd: {e}")));
                }
            }
        });
    }

    {
        let st = Rc::clone(&state);
        let ui_w = window.as_weak();
        window.on_unlock_locked_note(move |pwd| {
            let Some(ui) = ui_w.upgrade() else { return };
            let mut s = st.borrow_mut();
            let Some(id) = s.pending_unlock_note_id else {
                return;
            };
            let res = {
                let Ok(mut store) = s.storage.lock() else {
                    return;
                };
                store.unlock_note_with_password(id, pwd.as_str())
            };
            match res {
                Ok(note) => {
                    s.pending_unlock_note_id = None;
                    s.active_note = Some(note);
                    ui.set_unlock_error(SharedString::new());
                    ui.set_show_note_unlock_modal(false);
                    s.load_active_note_into_ui(&ui);
                }
                Err(_) => {
                    ui.set_unlock_error(SharedString::from("Nieprawidłowe hasło dla tej notatki."));
                }
            }
        });
    }

    {
        let st = Rc::clone(&state);
        let ui_w = window.as_weak();
        window.on_cancel_note_unlock(move || {
            st.borrow_mut().pending_unlock_note_id = None;
            if let Some(ui) = ui_w.upgrade() {
                ui.set_show_note_unlock_modal(false);
                ui.set_unlock_error(SharedString::new());
            }
        });
    }

    // ---- P2P Sync Modal Callbacks ----
    {
        let st = Rc::clone(&state);
        let ui_w = window.as_weak();
        window.on_open_sync_modal(move || {
            let Some(ui) = ui_w.upgrade() else { return };
            let s = st.borrow();
            s.refresh_peers_ui(&ui);
            ui.set_show_sync_modal(true);
            if let Some(node) = s.sync_node.clone() {
                let ui_inner = ui_w.clone();
                s.rt.spawn(async move {
                    if let Ok(ticket) = node.create_pairing_ticket().await {
                        if let Ok(encoded) = ticket.encode() {
                            let _ = slint::invoke_from_event_loop(move || {
                                if let Some(u) = ui_inner.upgrade() {
                                    u.set_local_ticket(SharedString::from(encoded.clone()));
                                    u.set_qr_image(render_qr_image(&encoded, 240));
                                }
                            });
                        }
                    }
                });
            }
        });
    }

    {
        let st = Rc::clone(&state);
        let ui_w = window.as_weak();
        window.on_refresh_sync_info(move || {
            let Some(ui) = ui_w.upgrade() else { return };
            let mut s = st.borrow_mut();
            // Reload active note if modified externally (e.g. attachment added or P2P sync pulled update).
            if let Some(cur) = &s.active_note {
                let cur_id = cur.id;
                let cur_hash = cur.content_hash.clone();
                let updated = s
                    .storage
                    .lock()
                    .ok()
                    .and_then(|store| store.load_note(cur_id).ok());
                if let Some(disk_note) = updated {
                    if disk_note.content_hash != cur_hash && !disk_note.deleted {
                        s.active_note = Some(disk_note);
                        s.load_active_note_into_ui(&ui);
                    }
                }
            }
            s.refresh_peers_ui(&ui);
            s.refresh_notes_list(&ui);
        });
    }

    {
        let ui_w = window.as_weak();
        window.on_ticket_copied(move || {
            if let Some(ui) = ui_w.upgrade() {
                ui.set_sync_status(SharedString::from("Skopiowano token parowania do schowka."));
            }
        });
    }

    {
        let st = Rc::clone(&state);
        let ui_w = window.as_weak();
        window.on_pair_ticket(move |raw_ticket| {
            let Some(ui) = ui_w.upgrade() else { return };
            let ticket = match PairingTicket::decode(raw_ticket.as_str()) {
                Ok(t) => t,
                Err(e) => {
                    ui.set_sync_status(SharedString::from(format!("Niepoprawny token: {e}")));
                    return;
                }
            };
            let peer = ticket.to_peer_record();
            let s = st.borrow();
            if let Ok(mut store) = s.storage.lock() {
                let _ = store.upsert_paired_peer(peer.clone());
            }
            s.refresh_peers_ui(&ui);
            ui.set_sync_status(SharedString::from(format!(
                "Sparowano z {} — rozpoczynam synchronizację P2P...",
                peer.device_name
            )));

            if let Some(node) = s.sync_node.clone() {
                let storage_arc = Arc::clone(&s.storage);
                let ui_inner = ui_w.clone();
                s.rt.spawn(async move {
                    let res = node.sync_with_peer(&peer).await;
                    let _ = slint::invoke_from_event_loop(move || {
                        if let Some(u) = ui_inner.upgrade() {
                            match res {
                                Ok(sum) => {
                                    if let Ok(mut store) = storage_arc.lock() {
                                        if let Some(p) = store
                                            .config_mut()
                                            .paired_peers
                                            .iter_mut()
                                            .find(|p| p.node_id == sum.peer_node_id)
                                        {
                                            p.last_synced_at = Some(Utc::now());
                                        }
                                        let _ = store.save_config();
                                    }
                                    u.set_sync_status(SharedString::from(format!(
                                        "Sync z {} zakończony (pobrano {}, wysłano {}).",
                                        sum.peer_name, sum.pulled, sum.pushed
                                    )));
                                    u.invoke_refresh_sync_info();
                                }
                                Err(e) => {
                                    u.set_sync_status(SharedString::from(format!(
                                        "Sparowano, ale sync nie powiódł się: {e}"
                                    )));
                                }
                            }
                        }
                    });
                });
            }
        });
    }

    {
        let st = Rc::clone(&state);
        let ui_w = window.as_weak();
        window.on_sync_peer(move |node_id| {
            let Some(ui) = ui_w.upgrade() else { return };
            let s = st.borrow();
            let peer = s.storage.lock().ok().and_then(|store| {
                store
                    .config()
                    .paired_peers
                    .iter()
                    .find(|p| p.node_id == node_id.as_str())
                    .cloned()
            });
            let Some(peer) = peer else { return };
            let Some(node) = s.sync_node.clone() else {
                ui.set_sync_status(SharedString::from("Węzeł P2P jeszcze się uruchamia..."));
                return;
            };
            ui.set_sync_status(SharedString::from(format!(
                "Synchronizacja z {}...",
                peer.device_name
            )));
            let storage_arc = Arc::clone(&s.storage);
            let ui_inner = ui_w.clone();
            s.rt.spawn(async move {
                let res = node.sync_with_peer(&peer).await;
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(u) = ui_inner.upgrade() {
                        match res {
                            Ok(sum) => {
                                if let Ok(mut store) = storage_arc.lock() {
                                    if let Some(p) = store
                                        .config_mut()
                                        .paired_peers
                                        .iter_mut()
                                        .find(|p| p.node_id == sum.peer_node_id)
                                    {
                                        p.last_synced_at = Some(Utc::now());
                                    }
                                    let _ = store.save_config();
                                }
                                u.set_sync_status(SharedString::from(format!(
                                    "Zsynchronizowano z {}: pobrano {}, wysłano {}.",
                                    sum.peer_name, sum.pulled, sum.pushed
                                )));
                                u.invoke_refresh_sync_info();
                            }
                            Err(e) => {
                                u.set_sync_status(SharedString::from(format!("Błąd sync: {e}")));
                            }
                        }
                    }
                });
            });
        });
    }

    {
        let st = Rc::clone(&state);
        let ui_w = window.as_weak();
        window.on_remove_peer(move |node_id| {
            let Some(ui) = ui_w.upgrade() else { return };
            let s = st.borrow();
            if let Ok(mut store) = s.storage.lock() {
                let _ = store.remove_paired_peer(node_id.as_str());
            }
            s.refresh_peers_ui(&ui);
        });
    }

    window.run()
}

fn open_note_by_id(
    st: &Rc<RefCell<AppState>>,
    ui: &MainWindow,
    id: Uuid,
    record_history: bool,
) {
    let mut s = st.borrow_mut();
    if s.active_note.as_ref().map(|n| n.id) == Some(id) {
        s.sync_nav_ui(ui);
        return;
    }
    s.flush_active_note(ui);
    let loaded = {
        let Ok(store) = s.storage.lock() else { return };
        store.load_note(id)
    };
    match loaded {
        Ok(note) => {
            let opened_id = note.id;
            s.pending_unlock_note_id = None;
            s.active_note = Some(note);
            if record_history {
                s.push_history(opened_id, ui);
            } else {
                s.sync_nav_ui(ui);
            }
            s.load_active_note_into_ui(ui);
        }
        Err(CoreError::NoteLocked(_)) => {
            s.pending_unlock_note_id = Some(id);
            ui.set_unlock_error(SharedString::new());
            ui.set_show_note_unlock_modal(true);
        }
        Err(e) => {
            ui.set_editor_status(SharedString::from(format!("Błąd: {e}")));
        }
    }
}

fn create_from_template(
    st: &Rc<RefCell<AppState>>,
    ui: &MainWindow,
    ui_w: &slint::Weak<MainWindow>,
    template: NoteTemplate,
) {
    st.borrow_mut().flush_active_note(ui);
    let today = Local::now().format("%Y-%m-%d").to_string();

    if template == NoteTemplate::Daily {
        let existing_id = st
            .borrow()
            .storage
            .lock()
            .ok()
            .and_then(|store| store.find_note_by_title(&today).ok().flatten());
        if let Some(id) = existing_id {
            open_note_by_id(st, ui, id, true);
            return;
        }
    }

    let (title, tags, body) = template.build(&today);
    let mut s = st.borrow_mut();
    let note = {
        let Ok(mut store) = s.storage.lock() else {
            return;
        };
        if store.is_locked() {
            return;
        }
        let mut n = Note::new_markdown(title, &store.config().device_id);
        n.tags = tags;
        n.body = body;
        let _ = store.save_note(&mut n);
        n
    };
    let id = note.id;
    let cursor_pos = note.body.len() as i32;
    s.active_note = Some(note);
    s.push_history(id, ui);
    ui.set_view_mode(0);
    s.load_active_note_into_ui(ui);
    s.refresh_notes_list(ui);

    if matches!(template, NoteTemplate::Checklist | NoteTemplate::Blank) {
        let ui_f = ui_w.clone();
        let _ = slint::invoke_from_event_loop(move || {
            if let Some(u) = ui_f.upgrade() {
                u.invoke_focus_editor_selection(cursor_pos, cursor_pos);
            }
        });
    }
}

fn clamp_char_boundary(s: &str, raw: i32) -> usize {
    let mut idx = (raw.max(0) as usize).min(s.len());
    while idx > 0 && !s.is_char_boundary(idx) {
        idx -= 1;
    }
    idx
}

fn apply_markdown_format(text: &str, kind: &str, anchor: i32, cursor: i32) -> (String, i32, i32) {
    let a = clamp_char_boundary(text, anchor);
    let c = clamp_char_boundary(text, cursor);
    let (start, end) = if a <= c { (a, c) } else { (c, a) };

    let wrap_inline = |prefix: &str, suffix: &str, placeholder: &str| -> (String, i32, i32) {
        let mut out = String::with_capacity(text.len() + prefix.len() + suffix.len() + placeholder.len());
        out.push_str(&text[..start]);
        out.push_str(prefix);
        let inner = if start < end {
            &text[start..end]
        } else {
            placeholder
        };
        let sel_start = out.len();
        out.push_str(inner);
        let sel_end = out.len();
        out.push_str(suffix);
        out.push_str(&text[end..]);
        (out, sel_start as i32, sel_end as i32)
    };

    let prefix_lines = |prefix: &str, placeholder: &str| -> (String, i32, i32) {
        let line_start = text[..start].rfind('\n').map(|i| i + 1).unwrap_or(0);
        if start < end {
            let line_end = text[end..]
                .find('\n')
                .map(|i| end + i)
                .unwrap_or(text.len());
            let block = &text[line_start..line_end];
            let formatted: String = block
                .split('\n')
                .map(|line| format!("{prefix}{line}"))
                .collect::<Vec<_>>()
                .join("\n");
            let mut out = String::with_capacity(text.len() + formatted.len());
            out.push_str(&text[..line_start]);
            out.push_str(&formatted);
            let new_end = out.len();
            out.push_str(&text[line_end..]);
            (out, line_start as i32, new_end as i32)
        } else {
            let line_end = text[start..]
                .find('\n')
                .map(|i| start + i)
                .unwrap_or(text.len());
            let current_line = &text[line_start..line_end];
            let mut out = String::with_capacity(text.len() + prefix.len() + placeholder.len() + 2);
            if current_line.trim().is_empty() {
                out.push_str(&text[..start]);
                out.push_str(prefix);
                let sel_start = out.len();
                out.push_str(placeholder);
                let sel_end = out.len();
                out.push_str(&text[start..]);
                (out, sel_start as i32, sel_end as i32)
            } else {
                out.push_str(&text[..line_start]);
                out.push_str(prefix);
                out.push_str(&text[line_start..]);
                let new_pos = (start + prefix.len()) as i32;
                (out, new_pos, new_pos)
            }
        }
    };

    match kind {
        "bold" => wrap_inline("**", "**", "tekst"),
        "italic" => wrap_inline("*", "*", "tekst"),
        "strike" => wrap_inline("~~", "~~", "tekst"),
        "highlight" => wrap_inline("==", "==", "tekst"),
        "code" => wrap_inline("`", "`", "kod"),
        "wikilink" => wrap_inline("[[", "]]", "Nazwa notatki"),
        "codeblock" => {
            let lead = if start > 0 && !text[..start].ends_with('\n') {
                "\n```\n"
            } else {
                "```\n"
            };
            let trail = if end < text.len() && !text[end..].starts_with('\n') {
                "\n```\n"
            } else {
                "\n```"
            };
            wrap_inline(lead, trail, "kod")
        }
        "link" => {
            if start < end {
                let mut out = String::with_capacity(text.len() + 16);
                out.push_str(&text[..start]);
                out.push('[');
                out.push_str(&text[start..end]);
                out.push_str("](");
                let url_start = out.len();
                out.push_str("https://");
                let url_end = out.len();
                out.push(')');
                out.push_str(&text[end..]);
                (out, url_start as i32, url_end as i32)
            } else {
                wrap_inline("[", "](https://)", "tekst")
            }
        }
        "hr" => {
            let ins = if start > 0 && !text[..start].ends_with('\n') {
                "\n---\n"
            } else {
                "---\n"
            };
            let mut out = String::with_capacity(text.len() + ins.len());
            out.push_str(&text[..start]);
            out.push_str(ins);
            let pos = out.len() as i32;
            out.push_str(&text[end..]);
            (out, pos, pos)
        }
        "table" => {
            let lead = if start > 0 && !text[..start].ends_with('\n') {
                "\n"
            } else {
                ""
            };
            let tpl = "| Kolumna 1 | Kolumna 2 |\n| --- | --- |\n| Wartość 1 | Wartość 2 |\n";
            let mut out = String::with_capacity(text.len() + tpl.len() + 2);
            out.push_str(&text[..start]);
            out.push_str(lead);
            let sel_start = out.len() + 2;
            let sel_end = sel_start + "Kolumna 1".len();
            out.push_str(tpl);
            out.push_str(&text[end..]);
            (out, sel_start as i32, sel_end as i32)
        }
        "checkbox" => {
            if start < end {
                prefix_lines("- [ ] ", "Zadanie")
            } else {
                let line_start = text[..start].rfind('\n').map(|i| i + 1).unwrap_or(0);
                let before_cursor_on_line = &text[line_start..start];
                let ins = if before_cursor_on_line.trim().is_empty() {
                    "- [ ] "
                } else {
                    "\n- [ ] "
                };
                let mut out = String::with_capacity(text.len() + ins.len());
                out.push_str(&text[..start]);
                out.push_str(ins);
                let pos = out.len() as i32;
                out.push_str(&text[end..]);
                (out, pos, pos)
            }
        }
        "h1" => prefix_lines("# ", "Nagłówek 1"),
        "h2" => prefix_lines("## ", "Nagłówek 2"),
        "h3" => prefix_lines("### ", "Nagłówek 3"),
        "bullet" => prefix_lines("- ", "Element listy"),
        "numbered" => prefix_lines("1. ", "Punkt"),
        "quote" => prefix_lines("> ", "Cytat"),
        _ => (text.to_string(), start as i32, end as i32),
    }
}
