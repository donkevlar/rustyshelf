# RustyShelf — Master Project Plan

## 1. Vision & Success Criteria
**RustyShelf** recreates **Audiobookshelf Plus** (upstream `v2.38.0` + all Plus extensions) in Rust while meeting five non-negotiable goals:

| Goal | Measurable Acceptance Criterion |
|---|---|
| **Feels the Same** | Identical REST API surface (`/api/*`, `/public/*`, `/hls/*`, `/login`, `/logout`, `/status`, `/init`), identical Socket.IO v4 events, and identical web/mobile UX. Upstream Android/iOS apps and `audiobookshelf-plus-app` connect with zero client changes. |
| **Performs the Same or Better** | Meets or beats Audiobookshelf Plus median latency on the 8,000-book SQLite benchmark (`165 MB` DB) across all 19 benchmark operations, with lower idle RAM (< 40 MB vs ~180 MB Node.js) and faster cold startup (< 150 ms). |
| **Preserves Systems & Approach** | Retains the single-container Docker deployment (`/config`, `/metadata`, `/audiobooks`, `/epub3`, `/podcasts`), FFmpeg/ffprobe media pipeline, SQLite-first zero-external-dependency design, and environment variable conventions. |
| **Follows the Same Security Path** | Passes a 1:1 security test suite matching upstream & Plus controls: bcrypt password compat, JWT + rotating refresh tokens, API keys, OIDC strict same-origin callback validation, per-IP & per-user rate limiters, path/symlink containment, upload collision guards, HTML sanitization, and full RBAC. |
| **Database Is Migratable** | Opens an existing `absdatabase.sqlite` directly (or via `rustyshelf migrate --verify`) with 100% retention of all 25 tables, `extraData` JSON payloads, bcrypt password hashes, media progress, playback sessions, custom home shelves, branding, EPUB3 links, and personal/server/Audible ratings. |

---

## 2. Technology Stack Decisions

| Subsystem | Rust Choice | Rationale |
|---|---|---|
| **Async Runtime** | `tokio` (`full`) | Industry-standard async I/O, timers, process spawning, and graceful shutdown. |
| **HTTP Server & Routing** | `axum` + `tower` + `tower-http` | Ergonomic extractors, streaming bodies, zero-cost middleware, Range support, CORS, compression, and static file serving. |
| **Real-Time (Socket.IO v4)** | `socketioxide` | Native Rust Socket.IO v4 server compatible with existing `socket.io-client` in web and Android/iOS mobile apps. |
| **Database (SQLite)** | `sqlx` (`sqlite`, `runtime-tokio`) + `libsqlite3-sys` (`bundled`) | Async compile-time/runtime checked SQL, WAL mode, JSON1 built-in, zero external runtime `.so` issues. Separate read pool + serialized writer pool to eliminate `SQLITE_BUSY`. |
| **Serialization** | `serde`, `serde_json` | Exact `#[serde(rename_all = "camelCase")]` DTO parity with Audiobookshelf JSON contracts. |
| **Authentication** | `bcrypt`, `jsonwebtoken`, `openidconnect`, `argon2` (future opt-in), `rand`, `sha2` | Verifies existing Node `bcryptjs` `$2a$`/`$2b$` hashes seamlessly; full OIDC PKCE/state/nonce; HS256 JWT + opaque refresh token rotation. |
| **Media & Streaming** | `tokio::process` (`ffmpeg` / `ffprobe`), `symphonia` / `lofty` (fast native audio tag probing!), `image` (cover thumbnails/WebP) | Native Rust audio tag reading (`lofty`) avoids spawning `ffprobe` for every file during scans (5–10x faster scans), while retaining `ffmpeg` for HLS transcoding & M4B merging. |
| **EPUB3 / XML / ZIP** | `zip`, `quick-xml`, `roxmltree` | Fast, memory-safe OPF/SMIL 3.0 parsing, strict EPUB3+audio validation, audio-stripped `?lite=1` EPUB generation, and track extraction. |
| **File Watcher** | `notify` + `notify-debouncer-full` | Cross-platform filesystem watcher (inotify / FSEvents / ReadDirectoryChangesW) with debouncing. |
| **HTTP Client** | `reqwest` (`rustls-tls`) | Keyless Audible catalog/review lookups, Audnexus/GoogleBooks/iTunes/OpenLibrary/MusicBrainz/FantLab metadata providers, Discord webhooks, podcast RSS feeds, and Apprise. |
| **HTML Sanitization** | `ammonia` | Fast, strict Rust HTML sanitizer for book/author descriptions and user-supplied rich text. |
| **Scheduling / Cron** | `tokio-cron-scheduler` | Scheduled backups, podcast episode checks, library scans, and cache pruning. |
| **Observability** | `tracing` + `tracing-subscriber` | Structured JSON/text logs with log-level filtering and `/api/logs` streaming parity. |
| **Web Frontend** | **Reuse existing static web bundle initially** (`web/`), served by Axum with full API/Socket.IO parity; optional clean Vite/Vue 3 port post-Phase 3. | Guarantees 100% identical look & feel from Day 1 while focusing Rust engineering effort on the server, database, streaming, security, and Plus features. |

---

## 3. Three-Phase Delivery Roadmap

### Phase 1 — Foundation, SQLite Compatibility, Security & Read APIs (`docs/PHASE_1_FOUNDATION.md`)
- Initialize Cargo workspace (`rustyshelf-core`, `rustyshelf-db`, `rustyshelf-auth`, `rustyshelf-server`).
- Implement SQLite compatibility layer for all 25 tables, tuned PRAGMAs, 24 `idx_absplus_*` indexes, and `rustyshelf migrate` CLI (backup, inspect, verify, dry-run, rollback).
- Implement complete security & auth stack: local bcrypt login, JWT access + rotating refresh tokens, API keys, OIDC strategy, rate limiters, RBAC middleware, CORS, and security headers.
- Implement core Read/CRUD APIs: `/status`, `/init`, `/login`, `/logout`, `/auth/*`, `/api/me/*`, `/api/users/*`, `/api/libraries/*` (items, authors, narrators, series, collections, playlists, filterdata, search, personalized shelves, stats), `/api/items/:id` (minified & expanded JSON contract tests).
- **Exit Gate:** An existing `absdatabase.sqlite` boots in RustyShelf, authenticates existing users, serves the web UI & mobile app browsing/search/shelves with 100% JSON parity, and passes all security tests.

### Phase 2 — Media Streaming, Scanners, File Watcher, Real-Time & Podcasts (`docs/PHASE_2_MEDIA_AND_REALTIME.md`)
- Implement `rustyshelf-media`: zero-DB HTTP 206 Range direct-play streaming, `PlaybackSessionManager`, lightweight 15s progress sync, FFmpeg HLS transcoder with atomic segment writes & fast seek recovery, cover extraction/caching, and batch downloads/ZIP streaming.
- Implement `rustyshelf-realtime`: Socket.IO v4 server (`socketioxide`) with JWT auth handshake and permission-scoped `libraryItemEmitter` / `clientEmitter` / `adminEmitter`.
- Implement `rustyshelf-scanner`: `BookScanner` (native `lofty` tag probing + `ffprobe` fallback), `PodcastScanner`, `LibraryWatcher` (`notify`), upload handler with strict path-collision & symlink-escape protection, metadata providers (Audible, Audnexus, GoogleBooks, OpenLibrary, iTunes, MusicBrainz, FantLab, Custom Providers), and `BackupManager` + `CronManager`.
- Implement Podcast management (`PodcastManager`, RSS feed parser, episode downloader, open RSS feeds) and `ShareManager`.
- **Exit Gate:** Full end-to-end audiobook & podcast playback (Direct Play + HLS) on Web and Android apps, live library scanning & watching, uploads, metadata matching, backups, and real-time Socket.IO sync.

### Phase 3 — Audiobookshelf Plus Features, Full Parity & Production Cutover (`docs/PHASE_3_PLUS_FEATURES_AND_CUTOVER.md`)
- Implement `rustyshelf-epub3`: OPF/SMIL 3.0 parser, strict EPUB3+SMIL+audio validator, `Epub3Scanner` (separate `epub3Folders`, `audiobooksOnly` invariant, auto-matching, legacy invalid cleanup), `?lite=1` audio-stripped EPUB cache, and HTTP 206 embedded audio streaming.
- Implement Ratings system: Audible keyless catalog/review provider (50-ASIN batching, 7-day cache, `syncAudibleRatings` single-transaction bulk save), Personal 5-star ratings (`PATCH /api/me/item/:id/rating`), Server average ratings (`recalculateServerRating`), and library filter/sort support.
- Implement Library Home Customizer (builtin, collection, collections, dynamic multi-rule filter shelves, per-user overrides, default auto-enabled *Read-along Books* row) and Branding & Themes module (custom icon with `nosniff` + sandbox CSP, 12 presets + custom hex palette, per-user overrides).
- Implement `rustyshelf-notify`: Native Discord Rich Embed cards (`onBookAdded`, `onBookFinished`, `onBookStarted`, podcast/backup events), Generic JSON webhooks, Apprise, and Email/eReader send.
- Multi-arch Docker build (`linux/amd64`, `linux/arm64`), 8,000-book benchmark verification against Audiobookshelf Plus targets, and side-by-side cutover/rollback playbook.
- **Exit Gate:** 100% feature parity with `audiobookshelf-plus` (`v2.38.0+epub3.18`), all benchmarks equal or faster, Docker image verified on real library, and migration round-trip verified.

---

## 4. Performance Targets (8,000-Book / 165 MB SQLite Benchmark)

| Operation | Audiobookshelf Plus (Node) | RustyShelf Target |
|---|---:|---:|
| Authors Page (Sort by # of Books) | 3.0 ms | **<= 2.0 ms** |
| Library Grid (Collapse Series) | 75.6 ms | **<= 40.0 ms** |
| Narrators Page | 23.0 ms | **<= 12.0 ms** |
| Filter Menu Data (Cold Load) | 81.0 ms | **<= 40.0 ms** |
| Live Library Search | 79.8 ms | **<= 35.0 ms** |
| Concurrent Load (15 Writes + 3 Reads) | 113.2 ms | **<= 50.0 ms** |
| Full Home Page (All 7 Shelves) | 83.7 ms | **<= 45.0 ms** |
| Direct-Play Range Hot Path (100 concurrent) | Zero-DB Node stream | **Zero-DB Tokio/Axum stream (< 1 ms TTFB)** |
| Idle Memory Footprint | ~150–220 MB | **< 40 MB** |
| Cold Startup Time (8,000-book DB) | ~1.5–3.0 s | **< 250 ms** |

---

## 5. Key Risks & Mitigations

| Risk | Impact | Mitigation |
|---|---|---|
| **Socket.IO v4 wire incompatibility with mobile apps** | Mobile apps fail to receive live updates | Use `socketioxide` (Socket.IO v4 / Engine.IO v4 compliant) and write automated Socket.IO client integration tests using the real `socket.io-client` v4 handshake & event assertions. |
| **Subtle JSON DTO drift (`null` vs omitted, timestamps as ms vs ISO)** | Upstream mobile app crashes on deserialization | Capture golden JSON snapshots from `audiobookshelf-plus` for every major endpoint and run automated contract diff tests in CI. |
| **SQLite `extraData` / Sequelize JSON formatting differences** | Migrated rows fail to parse or lose fields | Test `rustyshelf-db` directly against a real anonymized `absdatabase.sqlite` snapshot (including `NULL`, empty string, and valid JSON columns) in every PR. |
| **SQLite write contention under heavy scanning + progress sync** | `SQLITE_BUSY` errors | Use dedicated WAL read pool (N connections) + single serialized write pool (1 connection) + `busy_timeout = 10000` + batched write transactions. |
| **Windows / Linux / Docker path differences** | Symlink escape checks or relPath mismatches | Normalize all stored paths to POSIX forward slashes (`/`), canonicalize via `std::fs::canonicalize` before containment checks, and run unit tests on both Windows and Linux CI. |
