# Phase 3 — Audiobookshelf Plus Features, Full Parity & Production Cutover

**Objective:** Implement every Audiobookshelf Plus differentiator in Rust (EPUB3 Read-Along with strict validation, Audible + Personal + Server Ratings, Library Home Customizer with auto-enabled *Read-along Books*, Custom Branding & Per-User Themes, Native Rich Discord & Webhook Notifications), verify all 8,000-book SQLite benchmarks, package multi-arch Docker images, and execute a zero-loss cutover playbook.

**Read-Only Reference Paths (`c:\Users\kevin\audiobookshelf`):**
- `server/scanner/Epub3Scanner.js`, `server/utils/parsers/parseEpub3MediaOverlays.js`
- `server/providers/AudibleRatingProvider.js`, `server/controllers/MeController.js` (`updateBookRating`), `server/controllers/LibraryController.js` (`syncAudibleRatings`)
- `server/utils/homeShelves.js`, `server/models/ServerSettings.js`, `server/controllers/MiscController.js` (`uploadBrandingIcon`, `getBrandingIcon`)
- `server/managers/NotificationManager.js`, `server/objects/settings/NotificationSettings.js`

---

## Task Checklist (Execute in Order)

### 3.1 EPUB3 Read-Along Engine (`rustyshelf-epub3`)
- [ ] Implement `parse_epub3_media_overlays` (`zip` + `roxmltree` / `quick-xml`):
  - Parse `META-INF/container.xml`, OPF (`<package version="3.x">`, namespace-prefixed `<opf:package>`), bibliographic metadata, spine, SMIL 3.0 `<seq>`/`<par>` interleaved order, SMIL clock values (`hh:mm:ss.fff`, `mm:ss`, timecount `h`/`min`/`s`/`ms`), dropping malformed clips (`clipEnd < clipBegin`).
  - Reject path traversal (`../`) and external URL schemes inside EPUB paths.
- [ ] Implement strict `validate_epub3_overlay_data`:
  - Require valid archive + `is_epub3` + `has_media_overlays` + `has_embedded_audio` (all referenced audio entries exist in ZIP).
- [ ] Implement audio-stripped `?lite=1` EPUB generator & LRU disk cache (`CacheManager` equivalent).
- [ ] Implement concurrent-deduplicated embedded audio track extraction + HTTP 206 Range streaming (`GET /api/items/:id/epub3/audio/:trackIndex` with `?token=` auth).
- [ ] Implement `Epub3Scanner`:
  - Separate `epub3Folders` (validate non-overlap with standard `libraryFolders`).
  - Enforce `audiobooksOnly` invariant (still link matched EPUB3s to audiobooks; never import unmatched standalone EPUB3s; remove standalone DB items without touching disk files).
  - Auto-unlink invalid legacy EPUB3 links on rescan; reject invalid files in `POST /api/items/:id/epub3/link`.
  - Routes: `GET /api/items/:id/epub3` (`?lite=1`), `GET /api/items/:id/ebook` (`?lite=1`), `GET /api/items/:id/epub3/manifest`, `POST /api/items/:id/epub3/link`, `PATCH /api/items/:id/epub3/sync`, `DELETE /api/items/:id/epub3/link`, `GET /api/libraries/:id/epub3/files`, `POST /api/libraries/:id/epub3/scan`.
  - Enforce `epub3ReadAlong` user permission.

### 3.2 Ratings System (Audible + Personal 5-Star + Server Average)
- [ ] Implement `AudibleRatingProvider` (`reqwest`):
  - Keyless `https://api.audible{tld}/1.0/catalog/products/{asin}?response_groups=rating` & 50-ASIN batch `?asins=...` with 200ms request throttle & single HTTP 429 retry.
  - 7-day SQLite cache in `libraryItem.extraData.audibleRating`.
  - Plain-text HTML-decoded customer reviews (`GET /api/items/:id/audible-reviews`).
  - Admin batch sync (`POST /api/libraries/:id/audible-ratings/sync`) with single-transaction bulk SQLite save.
  - Background refresh on book match & `ServerSettings.showAudibleRatings` global toggle.
- [ ] Implement Personal 5-Star Ratings & Server Average Rating:
  - `PATCH /api/me/item/:id/rating` (`1..=5` or `null`), stored in `user.extraData.bookRatings`.
  - `recalculate_server_rating(library_item_id)` computing `{ averageRating, numRatings }` across all users into `libraryItem.extraData.serverRating` (deleting when `numRatings == 0`).
  - Real-time `user_updated` + `item_updated` Socket.IO broadcasts.
- [ ] Implement `audibleRating`, `personalRating`, and `serverRating` library filters (NULL-safe SQLite JSON predicates + PK `IN`/`NOT IN`) and `audibleRating` / `serverRating` sorting.

### 3.3 Library Home Customizer & Branding / Themes
- [ ] Implement `homeShelves` validation & query engine (`builtin`, `collection`, opt-in `collections`, dynamic multi-rule `filter` with `contains`/`not_contains`/`equals`/`not_equals` + `AND`/`OR`, NULL-safe `hasEpub3` & `hasEbook`).
- [ ] Implement per-user Home overrides (`PATCH /api/me/libraries/:id/home-shelves`, gated by `allowUserHomeShelves`).
- [ ] Implement default **"Read-along Books"** filtered row (`id: 'read-along-books'`, disabled by default, auto-enabled once on first valid EPUB3 addition via `Epub3Scanner` / `BookScanner`, respecting manual disables).
- [ ] Implement Branding & Themes module:
  - `GET /status` returns `branding` (`title`, `subtitle`, `logoUrl`, `colorScheme`, `customColors`).
  - `POST/DELETE /api/branding/icon` (admin-only, <= 2 MB, magic-byte check, temp cleanup) and `GET /public/branding/icon` (`X-Content-Type-Options: nosniff`, `Content-Security-Policy: default-src 'none'; sandbox`).
  - Per-user color theme override endpoint & `server_settings_updated` / `user_updated` Socket.IO broadcasts.

### 3.4 Native Rich Discord, Webhooks, Apprise & Email (`rustyshelf-notify`)
- [ ] Implement `NotificationManager`:
  - Native Discord Rich Embed builder (cover thumbnail/art, clickable item URLs, custom accent colors, metadata fields, live test/preview).
  - Real-time audiobook events (`onBookAdded`, `onBookFinished`, `onBookStarted` with per-library filter & deduplication), podcast events, and backup events.
  - Generic JSON webhooks + optional Apprise forwarding.
- [ ] Implement `EmailManager` (SMTP via `lettre`, Send-to-Kindle / eReader device management).

### 3.5 Packaging, Benchmarking & Production Cutover
- [ ] Create multi-stage `Dockerfile` (`rust:1.8x-alpine` builder + `alpine` runtime with `ffmpeg`, `tzdata`, `tini`, `web/dist`) for `linux/amd64` and `linux/arm64`.
- [ ] Add GitHub Actions CI/CD (`.github/workflows/ci.yml` for fmt/clippy/test/security tests, `.github/workflows/docker.yml` for GHCR multi-arch images).
- [ ] Implement `rustyshelf benchmark` CLI running the exact 19-operation 8,000-book SQLite benchmark and compare results against Audiobookshelf Plus targets in `docs/PROJECT_PLAN.md`.
- [ ] Run full end-to-end cutover rehearsal:
  1. Copy production `absdatabase.sqlite` + `/metadata` to staging.
  2. Run `rustyshelf migrate inspect` and `rustyshelf migrate run`.
  3. Verify Web UI, upstream Android app, and `audiobookshelf-plus-app` (including Read-Along, Ratings, Home Customizer, Branding, Android Auto).
  4. Verify rollback by booting Audiobookshelf Plus against the same DB after RustyShelf writes.

---

## Phase 3 Exit Gate (Production Readiness)
```powershell
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```
- [ ] 100% feature parity with `audiobookshelf-plus` (`v2.38.0+epub3.18`).
- [ ] All 19 benchmark operations meet or beat Audiobookshelf Plus median latency; idle RAM < 40 MB.
- [ ] Multi-arch Docker image passes smoke tests on `linux/amd64` and `linux/arm64`.
- [ ] Zero-loss migration & rollback verified against a real `absdatabase.sqlite`.
