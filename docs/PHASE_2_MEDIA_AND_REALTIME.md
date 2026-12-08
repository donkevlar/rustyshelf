# Phase 2 — Media Streaming, Scanners, File Watcher, Real-Time & Podcasts

**Objective:** Deliver full audiobook & podcast playback (Direct Play + FFmpeg HLS), real-time Socket.IO v4 sync, library scanning & filesystem watching, secure file uploads, external metadata providers, podcast management, backups, and public shares.

**Read-Only Reference Paths (`c:\Users\kevin\audiobookshelf`):**
- `server/managers/{PlaybackSessionManager,CoverManager,AudioMetadataManager,AbMergeManager,BackupManager,CronManager,PodcastManager,RssFeedManager,ShareManager,TaskManager}.js`
- `server/scanner/{Scanner,LibraryItemScanner,BookScanner,PodcastScanner,AudioFileScanner}.js`
- `server/SocketAuthority.js`, `server/Watcher.js`, `server/routers/{HlsRouter,PublicRouter}.js`
- `server/providers/{Audible,Audnexus,GoogleBooks,OpenLibrary,iTunes,MusicBrainz,FantLab,CustomProviderAdapter,AudiobookCovers}.js`
- `server/controllers/{FileSystemController,PodcastController,BackupController,RssFeedController,ShareController,SessionController}.js`

---

## Task Checklist (Execute in Order)

### 2.1 Playback Sessions & Direct-Play Range Streaming (`rustyshelf-media`)
- [x] Implement in-memory `PlaybackSessionManager` (`DashMap<Uuid, ActivePlaybackSession>`):
  - `POST /api/items/:id/play` (Direct Play manifest + track URLs).
  - `POST /api/session/:id/sync` and `POST /api/session/:id/close` (lightweight progress sync + Socket.IO broadcast).
- [x] Implement zero-DB Direct-Play Range streaming (`GET /api/session/:id/track/:index`):
  - Full RFC 7233 HTTP 206 `Range` / `Content-Range` / `Accept-Ranges: bytes` support.
  - `Cache-Control: private, max-age=3600`, `X-Accel-Buffering: no`.
  - Zero SQLite queries on the active streaming hot path.
- [ ] Implement `GET /api/items/:id/download` and `POST /api/libraries/:id/download` (streaming ZIP via `async_zip`, strict 403 if ANY item is forbidden).
- [ ] Implement `CoverManager`: embedded cover extraction, disk caching, WebP/JPEG resizing (`image` crate), and `GET /api/items/:id/cover` + `GET /api/authors/:id/image`.

### 2.2 FFmpeg HLS Transcoding & Audio Tools (`rustyshelf-media`)
- [x] Implement HLS `Stream` manager & `HlsRouter` (`/hls/:streamId/:filename`):
  - Spawn `ffmpeg` via `tokio::process::Command` with `hls_flags temp_file` atomic segment writes and path-traversal protection.
- [ ] Implement `AudioMetadataManager` (embed metadata/chapters/cover) and `AbMergeManager` (multi-file to M4B merge with task progress updates).

### 2.3 Real-Time Socket.IO v4 (`rustyshelf-realtime`)
- [x] Mount `socketioxide` (v0.19) on Axum at `/socket.io` (Engine.IO v4 / Socket.IO v4).
- [x] Implement `auth` event handshake (JWT + API key verification -> bind socket to `user:<id>`, `authenticated`, and `admins` rooms).
- [x] Implement permission-scoped emitters (`client_emitter`, `admin_emitter`, `emitter`).

### 2.4 Scanners, File Watcher & Secure Uploads (`rustyshelf-scanner`)
- [x] Implement native audio probing via `lofty` (MP3/M4B/M4A/FLAC/OGG/OPUS tags, duration, cover art).
- [x] Implement `BookScanner` (`scan_book_library_folder` + `POST /api/libraries/:id/scan`).
- [x] Implement `LibraryWatcher` using `notify` + `notify-debouncer-full`.
- [x] Implement upload path-collision & symlink-escape validator (`validate_upload_target`, `verify_canonical_containment`) with unit tests.
- [ ] Implement Metadata & Cover Providers (`Audible`, `Audnexus`, `GoogleBooks`, `OpenLibrary`, `iTunes`, `MusicBrainz`, `FantLab`, `AudiobookCovers`, `CustomProviderAdapter`).

### 2.5 Podcasts, RSS Feeds, Shares, Backups & Cron (`rustyshelf-scanner`, `rustyshelf-notify`, `rustyshelf-server`)
- [x] Implement `BackupManager` (`create_backup`, `list_backups`, retention pruning + `GET/POST /api/backups`).
- [ ] Implement `PodcastManager`, `RssFeedManager`, `ShareManager`, and `CronManager`.

---

## Phase 2 Exit Gate (Must All Pass Before Starting Phase 3)
```powershell
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```
- [ ] Direct Play (HTTP 206 Range) and FFmpeg HLS playback work end-to-end in Web UI and Android mobile app, with progress syncing every 15s and across tabs via Socket.IO.
- [ ] Scanning a test library with `lofty` + `ffprobe` matches Audiobookshelf metadata, chapters, authors, series, and covers.
- [ ] All upload path-collision and symlink-escape security tests pass 100%.
- [ ] Podcast RSS subscription, episode download, open RSS feed, public share, and automated backup all pass integration tests.
