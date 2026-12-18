<div align="center">

<img src="crates/app/assets/icon.png" alt="ShardNote Logo" width="112" />

# 💎 ShardNote

### Private. Local-First. Pure Rust.

**Zero-cloud note-taking workspace & vector sketchpad for Linux (Wayland), Windows, and Android.**

Organize knowledge with Obsidian-grade Markdown links, checklists, and end-to-end encrypted P2P sync — built from scratch in Rust and Slint with zero WebView overhead.

[![Language](https://img.shields.io/badge/Rust-100%25-orange?logo=rust)](https://www.rust-lang.org/)
[![UI](https://img.shields.io/badge/Slint-Native_UI-2379f4)](https://slint.dev/)
[![Storage](https://img.shields.io/badge/SQLite-FTS5-003b57?logo=sqlite)](https://www.sqlite.org/fts5.html)
[![Sync](https://img.shields.io/badge/P2P-iroh_QUIC-7b61ff)](https://iroh.computer/)
[![License](https://img.shields.io/badge/license-MIT-green)](LICENSE)

**[Overview](#-what-is-shardnote) · [Features](#-features) · [Architecture](#-architecture) · [Shortcuts](#-keyboard-shortcuts)**

</div>

---

## 🌟 What is ShardNote?

**ShardNote** is a fast, private, local-first note-taking app, checklist manager, and vector sketchpad built in pure **Rust** and **Slint**.

Designed for complete data ownership without Electron, WebView, or cloud accounts, ShardNote stores your notes as plain `.md` files indexed locally via SQLite FTS5, and synchronizes devices directly over encrypted P2P connections.

### Why ShardNote?

- 🔒 **End-to-End Encrypted** — Local vault security powered by `XChaCha20-Poly1305`, `Argon2id` key derivation, and `zeroize` memory wiping.
- 🌐 **True Serverless P2P Sync** — Direct encrypted sync via `iroh` (QUIC / TLS 1.3, `RelayMode::Disabled`), LAN discovery (`mdns-sd`), and QR code pairing.
- ⚡ **Zero WebView Overhead** — Native GPU-accelerated Slint UI with a custom Rust Markdown parser and vector canvas (`tiny-skia`).
- 🧠 **Obsidian-Style Knowledge Graph** — `[[wiki-links]]`, automatic backlinks, document outline, pinned notes, and instant tag filtering.
- 🔄 **Conflict-Free Merging** — Deterministic LWW-CRDT driven by Lamport timestamps and BLAKE3 content hashing.
- 💻 **Cross-Platform** — Native support for Linux (Wayland), Windows (`x86_64`), and Android (`arm64-v8a`).

---

## ✨ Features

### 📝 Native Markdown Editor
- **3-Mode Layout** — Seamless switching between **Edit**, **Split (50/50)**, and **Preview** modes.
- **Extended Toolbar** — Quick formatting for bold, italic, strikethrough (`~~`), highlight (`==`), headings (`H1`–`H3`), bullet/numbered lists, tasks, code blocks, quotes, horizontal rules, tables, wiki-links, and clipboard copy.
- **Live Preview (No WebView)** — Native Slint rendering for headings, lists, clickable checkboxes, code blocks, quotes, tables, and clickable `[[wiki-links]]`.

### 🧠 Knowledge Management & Lists
- **Wiki-Links & Backlinks** — Link notes with `[[Title]]`; clicking a non-existent link creates it instantly and tracks incoming backlinks.
- **Document Outline** — Auto-generated `#`–`###` heading navigation bar.
- **Smart Checklists (`+ Lista`)** — Interactive `- [ ]` / `- [x]` checkboxes with progress counters (`X/Y`), strikethrough completion, and one-click cleanup for completed items.
- **Daily Notes** — Instant `YYYY-MM-DD` note generation tagged `daily` with a ready-to-use task template.
- **Instant Filtering & Pinning** — SQLite FTS5 full-text search, clickable `#tag` filters in the sidebar, and note pinning to top of list.
- **Safe Undo Delete** — Session undo toast restores accidentally deleted notes in one click.

### 🎨 Vector Sketchpad
- Built-in drawing canvas powered by `tiny-skia` rendered directly to RGBA `slint::Image` textures.
- Multi-layer stroke model (`CanvasDoc`, `Layer`, `Stroke`, `Point`) stored cleanly inside the local workspace.

### 🔐 Sync & Security
- **No Accounts, No Relays** — Direct peer-to-peer transport over QUIC / TLS 1.3 (`RelayMode::Disabled`).
- **QR & Ticket Pairing** — Pair desktop and mobile devices using `NodeId`/ticket strings or scannable QR codes.
- **Local Network Discovery** — Automatic peer detection on LAN via `mdns-sd`.

---

## 🏗️ Architecture

```text
ShardNote/
├── crates/core   # Data models (Note, ChecklistItem, CanvasDoc), .md + SQLite FTS5,
│                 # XChaCha20-Poly1305 + Argon2id + zeroize, tiny-skia vector engine
├── crates/sync   # P2P sync via iroh (QUIC/TLS 1.3), mdns-sd LAN discovery,
│                 # NodeId/QR pairing, Lamport LWW-CRDT + BLAKE3 hashing
└── crates/app    # Native Slint UI for Linux (Wayland), Windows, and Android (cdylib)
