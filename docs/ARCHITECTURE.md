# RustyShelf — System Architecture

## 1. Cargo Workspace & Crate Dependency Graph

```text
                       ┌──────────────────────┐
                       │   rustyshelf-server  │  Axum binary, CLI, routers, middleware, static web UI
                       └──────────┬───────────┘
         ┌────────────┬───────────┼───────────┬─────────────┬──────────────┐
         ▼            ▼           ▼           ▼             ▼              ▼
┌──────────────┐ ┌─────────┐ ┌─────────┐ ┌──────────┐ ┌───────────┐ ┌─────────────┐
│rustyshelf-   │ │rustyshe-│ │rustyshe-│ │rustyshe- │ │rustyshelf-│ │rustyshelf-  │
│auth          │ │lf-media │ │lf-epub3 │ │lf-scanner│ │notify     │ │realtime     │
└──────┬───────┘ └────┬────┘ └────┬────┘ └────┬─────┘ └─────┬─────┘ └──────┬──────┘
       │              │           │           │             │              │
       └──────────────┴───────────┴─────┬─────┴─────────────┴──────────────┘
                                        ▼
                               ┌────────────────┐
                               │ rustyshelf-db  │  SQLx SQLite pools, PRAGMAs, migrations, repos
                               └────────┬───────┘
                                        ▼
                               ┌────────────────┐
                               │rustyshelf-core │  Domain types, wire DTOs, RBAC, config, errors
                               └────────────────┘
```

### Crate Responsibilities
- **`rustyshelf-core`**: Zero-I/O crate. Contains:
  - Canonical domain models & Audiobookshelf-compatible wire DTOs (`LibraryItemMinified`, `LibraryItemExpanded`, `UserForBrowser`, `ServerSettings`, `HomeShelfConfig`, `AudibleRating`, `ServerRating`, `Epub3FileDescriptor`, etc.).
  - `AppError` enum mapping cleanly to HTTP status codes and safe client messages.
  - `Config` loader (env vars: `PORT`, `HOST`, `CONFIG_PATH`, `METADATA_PATH`, `SQLITE_*`, `ALLOW_CORS`, `RATE_LIMIT_AUTH_MAX`, `ROUTER_BASE_PATH`).
  - Pure RBAC evaluation helpers (`User::can_access_library`, `User::can_access_library_item`, explicit content & tag filtering).
  - Pure validation helpers (`normalize_and_validate_home_shelves`, `validate_epub3_overlay_data`, `is_valid_asin`, `is_valid_web_callback_url`).
- **`rustyshelf-db`**:
  - Separate SQLite pools (`read_pool`: up to 8 concurrent WAL readers; `write_pool`: 1 serialized writer connection) with configurable PRAGMAs (`WAL`, `synchronous=NORMAL`, `cache_size=-64000`, `temp_store=MEMORY`, `mmap_size=268435456`, `busy_timeout=10000`, `PRAGMA optimize` on shutdown).
  - Non-breaking `ensure_performance_indexes()` creating all 24 `idx_absplus_*` indexes.
  - Repository modules (`users`, `libraries`, `library_items`, `books`, `podcasts`, `media_progress`, `playback_sessions`, `series`, `authors`, `collections`, `playlists`, `feeds`, `shares`, `settings`, `sessions`, `api_keys`).
  - Optimized SQL query builders (2-step ID-first pagination, CTE Continue Series, single-scan Discover, SQL Authors/Narrators/FilterData, parallel Search/Stats, custom shelf dynamic filter engine).
  - Migration CLI library (`inspect`, `backup`, `migrate`, `verify`).
- **`rustyshelf-auth`**:
  - Local auth (bcrypt `$2a$`/`$2b$` verification + password hashing).
  - JWT access token signing/verification (`jsonwebtoken`, HS256) + opaque refresh token issuance, cookie/header parsing, and atomic rotation with reuse detection.
  - API key (`abs_...`) lookup & validation.
  - OIDC (`openidconnect`) with 10-minute TTL autopurge session store (`moka` or `DashMap` + sweeper) and strict same-origin callback URL validation.
  - Rate limiters (`governor` or sliding-window token bucket): auth IP/header-aware bucket + per-user password-change bucket.
- **`rustyshelf-media`**:
  - Zero-DB HTTP 206 Range direct-play streaming (`tokio::fs::File` + `ReaderStream` + `Accept-Ranges: bytes`, `Cache-Control: private, max-age=3600`, `X-Accel-Buffering: no`, 65s HTTP keep-alive).
  - In-memory active `PlaybackSessionManager` (`DashMap<SessionId, ActiveSession>`) with batched 15s progress flushes to SQLite.
  - FFmpeg HLS transcoder with atomic `.tmp -> .ts` segment writes, playlist generation, fast seek recovery, and idle stream reaping.
  - Fast native audio probing (`lofty`) with `ffprobe` fallback, M4B merge (`AbMergeManager`), cover art extraction & WebP/JPEG resizing (`image`).
- **`rustyshelf-epub3`**:
  - ZIP/OPF/SMIL 3.0 parser (`zip` + `roxmltree` / `quick-xml`).
  - Strict validation (`isEpub3 && hasMediaOverlays && hasEmbeddedAudio`).
  - Audio-stripped `?lite=1` EPUB generator & LRU disk cache (`CacheManager`).
  - Concurrent-deduplicated embedded audio track extractor + HTTP 206 Range streaming.
- **`rustyshelf-scanner`**:
  - `BookScanner`, `PodcastScanner`, `Epub3Scanner`, `LibraryWatcher` (`notify` + debouncer).
  - Metadata providers (`Audible`, `Audnexus`, `AudibleRatingProvider`, `GoogleBooks`, `OpenLibrary`, `iTunes`, `MusicBrainz`, `FantLab`, `CustomProviderAdapter`).
  - Safe path resolution, symlink-escape rejection, and upload collision checks.
- **`rustyshelf-notify`**:
  - Native Discord Rich Embed builder (`onBookAdded`, `onBookFinished`, `onBookStarted`, podcast & backup events) + deduplication.
  - Generic JSON webhooks, Apprise integration, SMTP email / Send-to-Kindle, and `tokio-cron-scheduler` jobs (backups, podcast polling, library scans).
- **`rustyshelf-realtime`**:
  - `socketioxide` Socket.IO v4 layer mounted on Axum at `/socket.io`.
  - Authenticates sockets via JWT token, tracks connected user sockets, and provides `client_emitter`, `admin_emitter`, `library_item_emitter`, `library_items_emitter`, and global `emitter` respecting per-user access permissions.
- **`rustyshelf-server`**:
  - CLI entrypoint (`rustyshelf serve`, `rustyshelf migrate`, `rustyshelf verify-db`, `rustyshelf benchmark`).
  - Axum router composition:
    - `/status`, `/healthcheck`, `/ping`, `/login`, `/logout`, `/init`, `/auth/openid*`
    - `/api/*` (219 endpoints mirroring `ApiRouter.js`)
    - `/public/*` (`PublicRouter.js` — share pages, `/public/branding/icon`, RSS feeds)
    - `/hls/*` (`HlsRouter.js` — HLS playlists & segments)
    - `/socket.io/*` (`socketioxide`)
    - Static Web UI fallback (`web/dist`, SPA `200.html` fallback)

---

## 2. Web UI Strategy ("Feels the Same")
To guarantee **100% visual and behavioral parity** with Audiobookshelf Plus while keeping the Rust rewrite focused and fast:
1. **Phase 1–3 (Immediate Parity):** Serve the built static web client (`web/dist/`) directly from `rustyshelf-server` (Axum `ServeDir` + SPA fallback, supporting `ROUTER_BASE_PATH` such as `/audiobookshelf`).
2. **Post-Phase 3 (Optional Modernization):** Because the REST + Socket.IO contract is completely decoupled, the web client can later be incrementally migrated off EOL Nuxt 2 / Vue 2 to Vue 3 + Vite (or Leptos/Yew) without touching a single server endpoint.

---

## 3. Request Lifecycle & Concurrency Model

```text
Client (Web / Android Plus / Upstream Mobile / Android Auto)
  │
  ▼
Axum HTTP/1.1 & HTTP/2 (65s keep-alive, 10 MB JSON limit, CORS, Security Headers)
  │
  ├─► Rate Limiter Middleware (auth & password endpoints)
  ├─► Auth Extractor (Bearer JWT / Cookie / ?token= / API Key → AuthenticatedUser)
  ├─► RBAC Guard (root / admin / canUpdate / canDelete / canDownload / epub3ReadAlong / library access)
  │
  ├─► Hot Path (Direct Play / EPUB3 Audio / HLS):
  │     Zero-DB in-memory session lookup → Tokio async file Range stream
  │
  └─► API Handler:
        ├─► Read query → SQLx WAL Read Pool (parallel queries via tokio::try_join!)
        └─► Write mutation → SQLx Serialized Write Pool (single transaction) → Socket.IO emit
```
