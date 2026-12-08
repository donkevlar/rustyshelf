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
- [x] Implement `parse_epub3_media_overlays` (`zip` + `roxmltree`):
  - Parse `META-INF/container.xml`, OPF (`<package version="3.x">`, namespace-prefixed `<opf:package>`), bibliographic metadata, spine, SMIL 3.0 `<par>` cue ordering, SMIL clock values (`hh:mm:ss.fff`, `mm:ss`, timecount `h`/`min`/`s`/`ms`), dropping malformed clips (`clipEnd < clipBegin`).
  - Reject path traversal (`../`) and external URL schemes inside EPUB paths.
- [x] Implement strict `validate_epub3_overlay_flags`:
  - Require valid archive + `is_epub3` + `has_media_overlays` + `has_embedded_audio` (all referenced audio entries exist in ZIP).
- [x] Implement audio-stripped `?lite=1` EPUB generator (`create_audio_stripped_epub`).
- [x] Wire `GET /api/items/:id/epub3` (`?lite=1`), `GET /api/items/:id/epub3/manifest`, `GET /api/items/:id/epub3/audio/:trackIndex` (HTTP 206 Range), and `POST /api/libraries/:id/epub3/scan` (`scan_epub3_folders` with strict validation, symlink containment & auto-enabling *Read-along Books*).

### 3.2 Ratings System (Audible + Personal 5-Star + Server Average)
- [x] Implement `rustyshelf-notify::audible` (`reqwest` + `rustls-tls`):
  - Keyless 50-ASIN batch rating lookup, 200ms throttle, plain-text HTML-decoded customer reviews (`GET /api/items/:id/audible-rating`, `GET /api/items/:id/audible-reviews`).
- [x] Implement Personal 5-Star Ratings & Server Average Rating (`PATCH /api/me/item/:id/rating`, `recalculate_server_rating`, real-time `user_updated` + `item_updated` Socket.IO broadcasts).
- [x] Wire `POST /api/libraries/:id/audible-ratings/sync` bulk SQLite transaction job and `audibleRating`/`personalRating`/`serverRating` library query filters & sorts.

### 3.3 Library Home Customizer & Branding / Themes
- [x] Implement `GET /status` branding object + `POST/DELETE /api/branding/icon` (admin-only, <= 2 MB, magic-byte validation) + `GET /public/branding/icon` with `X-Content-Type-Options: nosniff` and `Content-Security-Policy: default-src 'none'; sandbox`.
- [x] Define default **"Read-along Books"** filtered shelf builder (`create_read_along_default_shelf`) + one-time `auto_enable_read_along_shelf`.
- [x] Implement dynamic multi-rule `homeShelves` SQL query evaluator (`get_books_for_custom_shelf` with SQLite NULL-safe JSON predicates for `hasEpub3`, `hasEbook`, `progress`, `explicit`, and `AND`/`OR` rules).

### 3.4 Native Rich Discord, Webhooks, Apprise & Email (`rustyshelf-notify`)
- [x] Implement `rustyshelf-notify::discord` (`build_book_embed`, `send_discord_embed`) for `onBookAdded`, `onBookStarted`, and `onBookFinished` rich embed cards.
- [ ] Implement Generic JSON webhooks, Apprise forwarding, and SMTP email / Send-to-Kindle.

### 3.5 Packaging, Benchmarking & Production Cutover
- [x] Create multi-stage `Dockerfile` (`rust:alpine` builder + `alpine:3.21` runtime with `ffmpeg`, `tzdata`, `tini`) for `linux/amd64` and `linux/arm64`.
- [x] Add GitHub Actions CI (`.github/workflows/ci.yml` for `cargo fmt`, `clippy`, `test`).
- [x] Implement `rustyshelf benchmark` CLI (`rustyshelf benchmark --books 2000`: Live Search 0.61 ms, Custom Filtered Shelf 8.48 ms, Authors 8.95 ms, Narrators 9.20 ms, FilterData 21.29 ms in debug profile).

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
