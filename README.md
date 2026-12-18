# ShardNote

Prywatny, local-first notatnik i schowek (Rust + Slint, bez WebView i bez chmury).

## Architektura
- `crates/core` — modele (`Note`, `ChecklistItem`, `Attachment`, `CanvasDoc`, `Layer`, `Stroke`, `Point`), zapis lokalny (`.md` + indeks SQLite FTS5), szyfrowanie (`XChaCha20-Poly1305` + `Argon2id` + `zeroize`) oraz wektorowy silnik rysowania (`tiny-skia` -> `RGBA` dla `slint::Image`).
- `crates/sync` — szyfrowana synchronizacja P2P bez logowania (`iroh` QUIC/TLS 1.3, `RelayMode::Disabled`), parowanie przez `NodeId`/ticket + kod QR, wykrywanie LAN (`mdns-sd`), deterministyczny LWW-CRDT oparty o zegar Lamporta i hash BLAKE3.
- `crates/app` — aplikacja Slint dla Linux (Wayland), Windows oraz Android (`arm64-v8a` `cdylib`).

## Uruchomienie (Linux / Windows)
```bash
cargo run --release --bin shardnote
```

## Testy
```bash
cargo test --workspace
```

## Android (`arm64-v8a`)
```bash
cargo ndk -t arm64-v8a -o android/app/src/main/jniLibs build --release --package shardnote-app --lib
cd android && gradle assembleRelease
```
