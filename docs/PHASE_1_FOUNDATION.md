# Phase 1 — Foundation, SQLite Compatibility, Security & Core Read APIs

**Objective:** Stand up the Rust workspace, open and verify an existing `absdatabase.sqlite` with zero data loss, enforce full authentication/authorization/security parity, and serve all core read & CRUD APIs so the existing Web UI and mobile apps can log in, browse libraries, view books/authors/series, and load Home shelves.

**Read-Only Reference Paths (`c:\Users\kevin\audiobookshelf`):**
- `server/Database.js`, `server/models/*.js`, `server/utils/queries/*.js`
- `server/auth/LocalAuthStrategy.js`, `server/auth/OidcAuthStrategy.js`, `server/auth/TokenManager.js`
- `server/controllers/{LibraryController,LibraryItemController,AuthorController,SeriesController,CollectionController,PlaylistController,UserController,MeController,MiscController}.js`
- `server/Server.js`, `server/routers/ApiRouter.js`

---

## Task Checklist (Execute in Order)

### 1.1 Workspace Scaffold & Core Types (`rustyshelf-core`, `rustyshelf-server`)
- [x] Create root `Cargo.toml` workspace with members: `crates/rustyshelf-core`, `crates/rustyshelf-db`, `crates/rustyshelf-auth`, `crates/rustyshelf-server`.
- [x] Implement `Config` in `rustyshelf-core` supporting `PORT`, `HOST`, `CONFIG_PATH`, `METADATA_PATH`, `ROUTER_BASE_PATH`, `ALLOW_CORS`, `RATE_LIMIT_AUTH_MAX`, and `SQLITE_*` overrides.
- [x] Define `AppError` -> Axum `IntoResponse` mapping (400/401/403/404/409/429/500) without leaking internal SQL/stack traces.
- [x] Define wire-compatible `serde` DTOs (`camelCase`) matching:
  - `LibraryItemMinified` & `LibraryItemExpanded` (strict superset invariant!)
  - `BookMinified` / `BookExpanded`, `PodcastMinified` / `PodcastExpanded`
  - `UserForBrowser`, `Library`, `Author`, `Series`, `Collection`, `Playlist`, `ServerSettings`
- [x] Implement RBAC helpers on `User` (`is_root`, `is_admin_or_up`, `can_access_library`, `can_access_library_item` with explicit & tag allow/deny rules).

### 1.2 SQLite Compatibility, PRAGMAs, Indexes & Migration CLI (`rustyshelf-db`)
- [x] Build dual SQLite pool (`read_pool` N connections + `write_pool` 1 connection) using `sqlx::sqlite::SqlitePoolOptions`.
- [x] Apply tuned PRAGMAs on connect (`WAL` with safe `DELETE` fallback, `synchronous=NORMAL`, `busy_timeout=10000`, `cache_size=-64000`, `temp_store=MEMORY`, `mmap_size=268435456`, `foreign_keys=ON`) and `PRAGMA optimize` on shutdown.
- [x] Implement `ensure_performance_indexes()` creating all 24 `idx_absplus_*` non-breaking indexes.
- [x] Implement fresh-DB bootstrap DDL (creating all 25 tables + upstream SQLite triggers when `absdatabase.sqlite` does not exist yet).
- [x] Implement `rustyshelf migrate inspect` and `rustyshelf migrate run [--dry-run]` CLI commands:
  - Online backup before touching DB (`absdatabase.sqlite.pre-rustyshelf-<ts>.bak`).
  - Integrity check (`PRAGMA integrity_check`), table/trigger verification, index creation, `ANALYZE`, and full deserialization smoke test across all 25 tables.
- [x] Write integration test opening a real/fixture Audiobookshelf `absdatabase.sqlite` and verifying zero-loss read/write round-trip.

### 1.3 Security, Auth, Rate Limiting & OIDC (`rustyshelf-auth`)
- [x] Implement `bcrypt` password verification compatible with Node `bcryptjs` hashes (`$2a$`/`$2b$`) + hashing for new/updated passwords.
- [x] Implement `TokenManager`:
  - HS256 JWT access token generation & validation (reject refresh tokens on API auth; reject inactive/locked users).
  - Rotating refresh token sessions in `sessions` table (`/auth/refresh`, `/login`, `/logout`).
  - Session invalidation on self password change (keep current) and admin password reset (delete all).
- [x] Implement API Key authentication (`apiKeys` table, `isActive`, `expiresAt`).
- [x] Implement `OidcAuthStrategy` core helpers:
  - `is_valid_web_callback_url` with full test coverage (relative path, same-origin https, `x-forwarded-proto`, rejecting `//`, `/\`, `%2f%2f`, external origins, outside base path).
  - 10-minute TTL autopurge OIDC session store.
- [x] Implement rate limiters (auth failure bucket with rotating header protection & `RATE_LIMIT_AUTH_MAX=0` toggle; per-user password-change bucket; never consuming slots on success).
- [x] Implement Axum extractors (`AuthUser`, `AdminUser`, `RootUser`) and CORS / 10 MB JSON body limit middleware.

### 1.4 Core Read & CRUD APIs (`rustyshelf-db` + `rustyshelf-server`)
- [ ] Public/Bootstrap endpoints: `GET /status`, `GET /ping`, `GET /healthcheck`, `POST /init`, `POST /login`, `POST /logout`, `POST /auth/refresh`, `GET /auth/openid*`.
- [ ] User & Me endpoints: `GET /api/me`, `GET /api/me/sessions`, `DELETE /api/me/sessions/:id`, `GET /api/me/progress`, `PATCH /api/me/progress/:id`, `GET/POST/PATCH/DELETE /api/me/item/:id/bookmark*`, `GET /api/me/listening-stats`, `GET /api/users`, `POST/PATCH/DELETE /api/users/:id`.
- [ ] Library & Browse endpoints (using optimized SQL from `audiobookshelf-plus`):
  - `GET/POST/PATCH/DELETE /api/libraries`, `GET /api/libraries/:id/items` (2-step ID-first pagination, collapsed series, JSON `EXISTS` filters, sort options).
  - `GET /api/libraries/:id/personalized` (Continue Listening, Continue Reading, Continue Series CTE, Recently Added, Recent Series, Discover single-scan, Listen Again, Read Again, Newest Authors).
  - `GET /api/libraries/:id/authors` (SQL pagination & `numBooks`), `GET /api/libraries/:id/narrators` (SQL `json_each`), `GET /api/libraries/:id/series`, `GET /api/libraries/:id/filterdata`, `GET /api/libraries/:id/search` (parallel `tokio::try_join!`), `GET /api/libraries/:id/stats`.
  - `GET /api/libraries/:id/collections`, `GET /api/libraries/:id/playlists`, plus full CRUD on `/api/collections/*` and `/api/playlists/*`.
- [ ] Item & Author CRUD:
  - `GET/PATCH/DELETE /api/items/:id`, `POST /api/items/batch/{get,update,delete}` (strict per-item RBAC!).
  - `GET/PATCH /api/authors/:id` (with `ammonia` HTML sanitization on descriptions).
- [ ] Serve static Web UI from `web/dist` with SPA `200.html` fallback and `ROUTER_BASE_PATH` support.

---

## Phase 1 Exit Gate (Must All Pass Before Starting Phase 2)
```powershell
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```
- [ ] `rustyshelf migrate inspect` and `rustyshelf migrate run --dry-run` succeed on a real `absdatabase.sqlite`.
- [ ] Existing Audiobookshelf users log in with their existing bcrypt password without reset.
- [ ] Security test suite passes 100% (JWT/refresh rejection, OIDC callback validation, rate limiters, batch RBAC 403s, HTML sanitization).
- [ ] Golden JSON contract tests confirm `LibraryItemMinified`, `LibraryItemExpanded`, `/status`, and `/api/libraries/:id/personalized` match `audiobookshelf-plus`.
