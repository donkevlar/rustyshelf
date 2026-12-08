# AGENTS.md — RustyShelf (Agentic Engineering Manual)

## 1. Project Identity & Hard Boundaries
- **Project:** **RustyShelf** — a high-performance, memory-safe Rust re-implementation of **Audiobookshelf Plus** (`audiobookshelf` v2.38.0 + Plus extensions).
- **Repository:** `c:\Users\kevin\rustyshelf` (brand-new standalone repository; branch `main`).
- **Reference repositories (READ-ONLY — NEVER MODIFY):**
  - `c:\Users\kevin\audiobookshelf` (`donkevlar/audiobookshelf-plus`) — reference server + web client.
  - `c:\Users\kevin\audiobookshelf-app` (`donkevlar/audiobookshelf-plus-app`) — reference Android/Capacitor mobile client.
- **Hard Rule:** NEVER write to, commit to, or alter files in `c:\Users\kevin\audiobookshelf` or `c:\Users\kevin\audiobookshelf-app`. Use them strictly as read-only behavioral and wire-format specifications.

## 2. Core Goals & Non-Negotiable Invariants
1. **Feels the Same (100% Client Compatibility):**
   - Preserve exact REST API paths, JSON field names (`camelCase`), status codes, and Socket.IO event names/payloads so the existing Web UI, upstream `audiobookshelf-app`, and `audiobookshelf-plus-app` (including Android Auto) work seamlessly.
   - `toOldJSONExpanded()` payloads MUST remain a strict superset of `toOldJSONMinified()` payloads.
   - `type: 'collections'` shelves remain opt-in via `include=collections`.
   - Custom shelves with `labelStringKey: null` MUST always return a non-empty `label`.
   - Standalone EPUB3 items MUST return non-null `folderId` and `media.duration = 0` (embedded EPUB3 duration lives on `epub3File.duration`).
2. **Performs the Same or Better:**
   - Async Tokio + Axum HTTP server with zero-copy/buffered HTTP 206 Range direct-play streaming, zero-DB hot path for active playback sessions, and concurrent library scanning/probing.
   - Target equal or better median latencies than the Audiobookshelf Plus 8,000-book SQLite benchmarks (see `docs/PROJECT_PLAN.md`).
3. **Database Must Be Migratable (Zero-Loss from `absdatabase.sqlite`):**
   - RustyShelf MUST be able to open an existing Audiobookshelf / Audiobookshelf Plus `absdatabase.sqlite` directly OR run an idempotent, verified migration tool (`rustyshelf migrate`) without losing users, passwords, progress, sessions, libraries, shelves, branding, EPUB3 links, or ratings.
   - Preserve `extraData` JSON conventions (`epub3File`, `isEpub3Standalone`, `epub3SyncConfig`, `audibleRating`, `serverRating`, `bookRatings`, `homeShelvesByLibrary`, `brandingColorScheme`, etc.).
   - Always handle SQLite `NULL` three-valued logic safely in JSON predicates (`COALESCE(json_valid(col), 0) = 1`).
4. **Follow the Same Security Path:**
   - Preserve every security boundary from upstream Audiobookshelf & Plus: bcrypt/argon2 password verification (with seamless bcrypt compatibility for migrated hashes!), JWT access + rotating refresh tokens, API keys, OIDC with strict same-origin callback validation & 10-minute session TTL, per-IP/per-user rate limiting, symlink-escape protection on library/upload/EPUB3 paths, sanitized HTML/descriptions, `nosniff` + sandbox CSP on uploaded icons, and RBAC (`root` / `admin` / `user` / `guest`, explicit-content & tag restrictions, per-library permissions, `epub3ReadAlong` permission).
   - See `docs/SECURITY.md` for the full security checklist.
5. **Preserve Systems & Approach:**
   - Single self-contained Docker image (`linux/amd64`, `linux/arm64`) with FFmpeg/ffprobe and Tone (optional) + embedded/served web UI.
   - Keep configuration environment variables (`PORT`, `HOST`, `CONFIG_PATH`, `METADATA_PATH`, `SQLITE_*`, `ALLOW_CORS`, `RATE_LIMIT_AUTH_MAX`, etc.) compatible with existing Docker/Unraid deployments.

## 3. Target Cargo Workspace Architecture
```text
rustyshelf/
├── Cargo.toml                      # Workspace root
├── AGENTS.md                       # This file
├── README.md
├── docs/
│   ├── PROJECT_PLAN.md             # Master plan, goals, stack decisions, benchmarks
│   ├── ARCHITECTURE.md             # Crate map, data flow, frontend & Socket.IO strategy
│   ├── DB_MIGRATION.md             # 25-table SQLite schema & zero-loss migration spec
│   ├── SECURITY.md                 # Auth, RBAC, path safety, rate limits, OIDC, headers
│   ├── PHASE_1_FOUNDATION.md       # Phase 1: Core, SQLite compat, Auth/Security, Read APIs
│   ├── PHASE_2_MEDIA_AND_REALTIME.md # Phase 2: Streaming, HLS, Scanner, Watcher, Socket.IO, Podcasts
│   └── PHASE_3_PLUS_FEATURES_AND_CUTOVER.md # Phase 3: EPUB3, Ratings, Home Customizer, Branding, Discord, UI & Benchmarks
├── crates/
│   ├── rustyshelf-core/            # Domain models, wire DTOs, config, errors, RBAC types
│   ├── rustyshelf-db/              # SQLx SQLite pool, PRAGMAs, indexes, repositories, migration CLI
│   ├── rustyshelf-auth/            # Local (bcrypt), JWT + refresh rotation, API keys, OIDC, rate limits
│   ├── rustyshelf-media/           # Direct-play Range streaming, FFmpeg HLS transcoder, ffprobe, covers
│   ├── rustyshelf-scanner/         # Library scanner, file watcher (notify), metadata providers, Audio/Book/Podcast scanners
│   ├── rustyshelf-epub3/           # ZIP/OPF/SMIL 3.0 parser, strict validator, lite EPUB builder, audio extractor
│   ├── rustyshelf-notify/          # Discord rich embeds, generic JSON webhooks, Apprise, email, cron jobs
│   ├── rustyshelf-realtime/        # Socket.IO v4 server (`socketioxide`) + permission-scoped event emitter
│   └── rustyshelf-server/          # Axum binary, routers (API, Public, HLS), middleware, static web UI
└── web/                            # Web client (served by Axum; phased compatibility -> modern UI)
```

## 4. Agentic Execution Protocol
When an agent picks up work on RustyShelf:
1. **Read First:** Always read `docs/PROJECT_PLAN.md`, the active `docs/PHASE_*.md`, `docs/DB_MIGRATION.md`, and `docs/SECURITY.md` before writing code.
2. **Work in Vertical Slices:** Pick the next unchecked task in the active Phase document. Implement crate logic + HTTP handler + unit/integration tests together.
3. **Verify Wire Parity Against Reference:** When implementing an endpoint or JSON DTO, inspect the corresponding controller/model in `c:\Users\kevin\audiobookshelf` (read-only!) to verify exact field names, types, edge cases, and status codes.
4. **Mandatory Quality Gates Before Marking a Task Done:**
   ```powershell
   cargo fmt --all -- --check
   cargo clippy --workspace --all-targets -- -D warnings
   cargo test --workspace
   ```
   - Zero clippy warnings, zero skipped security assertions, and passing contract tests against a real migrated `absdatabase.sqlite` fixture.
5. **Update Progress:** Check off completed tasks in the corresponding `docs/PHASE_*.md` file and record any architectural decisions or benchmark results in `docs/`.
6. **Git Hygiene:** Use atomic commits per vertical slice (e.g., `feat(auth): implement JWT access + rotating refresh tokens`). Never touch the `audiobookshelf` repo.
