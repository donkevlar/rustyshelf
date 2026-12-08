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
- [ ] Implement in-memory `PlaybackSessionManager` (`DashMap<Uuid, ActivePlaybackSession>`):
  - `POST /api/items/:id/play` and `POST /api/items/:id/play/:episodeId` (Direct Play vs HLS decision, device tracking, chapter/track manifest).
  - `POST /api/session/:id/sync` and `POST /api/session/:id/close` (lightweight 15s progress sync, atomic `mediaProgresses` + `playbackSessions` persistence).
  - `POST /api/session/local` and `POST /api/session/local-all` (offline mobile app sync parity).
- [ ] Implement zero-DB Direct-Play Range streaming (`GET /api/items/:id/file/:ino`, `GET /api/session/:id/track/:index`):
  - Full RFC 7233 HTTP 206 `Range` / `Content-Range` / `Accept-Ranges: bytes` support.
  - `Cache-Control: private, max-age=3600`, `X-Accel-Buffering: no`, 65s HTTP keep-alive.
  - Zero SQLite queries on the active streaming hot path.
- [ ] Implement `GET /api/items/:id/download` and `POST /api/libraries/:id/download` (streaming ZIP via `async_zip`, strict 403 if ANY item is forbidden).
- [ ] Implement `CoverManager`: embedded cover extraction, disk caching, WebP/JPEG resizing (`image` crate), and `GET /api/items/:id/cover` + `GET /api/authors/:id/image`.

### 2.2 FFmpeg HLS Transcoding & Audio Tools (`rustyshelf-media`)
- [ ] Implement HLS `Stream` manager & `HlsRouter` (`/hls/:streamId/output.m3u8`, `/hls/:streamId/:segment`):
  - Spawn `ffmpeg` via `tokio::process::Command` with graceful termination on session close/idle timeout.
  - Atomic segment writes (`.tmp` -> `.ts`) so clients never read half-written segments.
  - Fast seek recovery (detect out-of-window segment request -> restart FFmpeg cleanly at target offset).
- [ ] Implement `AudioMetadataManager` (embed metadata/chapters/cover) and `AbMergeManager` (multi-file to M4B merge with task progress updates).

### 2.3 Real-Time Socket.IO v4 (`rustyshelf-realtime`)
- [ ] Mount `socketioxide` on Axum at `/socket.io` (Engine.IO v4 / Socket.IO v4).
- [ ] Implement `auth` event handshake (JWT verification -> bind socket to `userId` & role).
- [ ] Implement permission-scoped emitters matching `SocketAuthority.js`:
  - `client_emitter(user_id, event, payload)` (`user_updated`, `user_item_progress_updated`)
  - `admin_emitter(event, payload)` (`task_started`, `task_progress`, `task_finished`, `log`)
  - `library_item_emitter(event, item)` & `library_items_emitter(event, items)` (filter recipients by `can_access_library_item`)
  - Global `emitter(event, payload)` (`library_updated`, `server_settings_updated`, `author_added`, `series_removed`, etc.)
- [ ] Write automated Socket.IO v4 integration test verifying web & mobile client handshake + permission-filtered broadcasts.

### 2.4 Scanners, File Watcher & Secure Uploads (`rustyshelf-scanner`)
- [ ] Implement native audio probing via `lofty` (MP3/M4B/M4A/FLAC/OGG/OPUS tags, chapters, duration, cover art) with `ffprobe` fallback for exotic containers.
- [ ] Implement `BookScanner` & `PodcastScanner`:
  - Folder structure parsing, OPF/NFO/JSON metadata parsing (`parseOpfMetadata`, `parseNfoMetadata`, `parseNameString`), inode tracking, incremental rescans, missing-item detection, and orphan author/series cleanup.
  - `POST /api/libraries/:id/scan`, `POST /api/items/:id/scan`, `POST /api/libraries/:id/matchall`.
- [ ] Implement `LibraryWatcher` using `notify` + `notify-debouncer-full` (respects ignored patterns, debounces file copies, triggers incremental scans).
- [ ] Implement `POST /api/upload` with full upstream security parity (see `docs/SECURITY.md`):
  - Path containment, symlink rejection, nested library-item collision detection (including case-insensitive & `..` prefix names), `overwrite=true` requires `canDelete`, temp file cleanup on error/403.
- [ ] Implement Metadata & Cover Providers (`Audible`, `Audnexus`, `GoogleBooks`, `OpenLibrary`, `iTunes`, `MusicBrainz`, `FantLab`, `AudiobookCovers`, `CustomProviderAdapter`) + `/api/search/books`, `/api/search/podcasts`, `/api/search/covers`, `/api/items/:id/match`.

### 2.5 Podcasts, RSS Feeds, Shares, Backups & Cron (`rustyshelf-scanner`, `rustyshelf-notify`, `rustyshelf-server`)
- [ ] Implement `PodcastManager` (RSS feed parsing via `rss`/`quick-xml`, episode search, concurrent episode download queue, auto-download cron schedule).
- [ ] Implement `RssFeedManager` & `PublicRouter` open RSS feeds (`/feed/:slug`, `/feed/:slug/item/:episodeId/:filename`).
- [ ] Implement `ShareManager` & public share endpoints (`/public/share/:slug`, password-protected shares with bcrypt, expiration, optional download).
- [ ] Implement `BackupManager` (SQLite online backup + metadata zip, restore, retention pruning) and `CronManager` (`tokio-cron-scheduler`).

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
