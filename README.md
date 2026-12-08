<br />
<div align="center">
  <img alt="RustyShelf Banner" src="./images/banner.svg" width="640">

  <p align="center">
    <br />
    <a href="https://github.com/donkevlar/rustyshelf/pkgs/container/rustyshelf">Docker Image (GHCR)</a>
    ·
    <a href="./unraid/rustyshelf.xml">Unraid Template</a>
    ·
    <a href="https://github.com/donkevlar/audiobookshelf-plus-app">Android Plus App</a>
    ·
    <a href="https://github.com/donkevlar/rustyshelf/issues">Report Issue</a>
  </p>
</div>

# RustyShelf

> [!WARNING]
> **Work in Progress — Early Beta:** RustyShelf is under active development. **Expect lots of bugs**, missing edge cases, and breaking changes. Always back up your `absdatabase.sqlite` (or test against a copy) before running RustyShelf against an existing library.

**RustyShelf** is a ground-up Rust re-implementation of **[Audiobookshelf Plus](https://github.com/donkevlar/audiobookshelf-plus)** — a self-hosted audiobook, podcast, and EPUB3 Read-Along server — engineered to **feel the same**, **perform faster with a fraction of the memory**, **preserve every security boundary**, and **migrate seamlessly from existing `absdatabase.sqlite` databases with zero data loss**.

---

## Features

### Drop-In Audiobookshelf Parity
- **Full Web UI & Mobile Compatibility:** Bundles the Audiobookshelf Plus Web UI out of the box and preserves wire-compatible REST API and Socket.IO v4 (`/socket.io`) contracts for both the **upstream Audiobookshelf mobile apps** and the **[Audiobookshelf Plus Android App](https://github.com/donkevlar/audiobookshelf-plus-app)**.
- **Zero-DB Audio Streaming & HLS:** Lock-free RFC 7233 HTTP 206 Range streaming directly from disk plus FFmpeg HLS transcoding with atomic segment writes (`hls_flags temp_file`).
- **Scanners, File Watcher & Uploads:** Native `lofty` audio probing, embedded cover extraction, debounced `notify` filesystem watching, and multipart uploads (`POST /api/upload`) with canonical symlink-escape and collision guards.
- **Metadata & Cover Search Providers:** Audible (all regions), Audnexus, Google Books, OpenLibrary, iTunes, and Custom Metadata Providers with one-click item matching.
- **Audio Tools:** Background M4B track merging (`ffmpeg` + chapterized `;FFMETADATA1` + attached cover art) and stream-copy metadata tag embedding with task cancellation.
- **Public Shares & Open RSS Feeds:** Password-protected, expiring public share links (`/public/share/:slug`) and public RSS 2.0 + iTunes XML feeds (`/feed/:slug`).
- **Podcasts:** RSS 2.0 / iTunes feed parsing, episode downloads with `lofty` probing, and episode management.
- **Security Parity:** `bcryptjs`-compatible password hashes (`$2a$`/`$2b$`), HS256 JWT + rotating refresh tokens, API keys, OIDC Authorization Code + PKCE (`S256`) with strict same-origin callback validation, rate limiting, HTML sanitization (`ammonia`), and fine-grained RBAC.

### Audiobookshelf Plus Extensions
- **EPUB3 Read-Along (SMIL 3.0 Media Overlays):** Dedicated per-library EPUB3 folders, strict EPUB3 + SMIL 3.0 + embedded audio validation, `?lite=1` audio-stripped EPUB caching, HTTP 206 embedded audio streaming, manual link/offset sync, and automatic *"Read-along Books"* home shelf activation.
- **Audible, Personal & Server Ratings:** Keyless 50-ASIN Audible batch rating sync + plain-text customer reviews, per-user 1–5 star ratings, automatic Server Average ratings, and rating filters/sorts.
- **Library Home Customizer:** Dynamic multi-rule filtered home shelves (`AND` / `OR` with SQLite `NULL`-safe JSON predicates), collections, and per-user home customization.
- **Custom Branding & Themes:** Custom server title, subtitle, uploaded logo icon (`/public/branding/icon` with `nosniff` + sandbox CSP), and theme presets.
- **Multi-Channel Notifications, SMTP & Cron:** Native Discord Rich Embed cards, generic JSON webhooks, Apprise API dispatch, SMTP **Send-to-Kindle / eReader** ebook delivery, and a built-in Unix cron scheduler for automated backups and library scans.

---

## Performance

- **Cold startup:** ~9 ms (SQLite init + HTTP/Socket.IO listener ready)
- **Dual SQLite pool:** Concurrent WAL read pool + serialized writer pool with tuned PRAGMAs (`WAL`, 64 MB page cache, 256 MB mmap, 10s busy timeout) and 26 non-breaking `idx_absplus_*` indexes.

### 8,000-Book Benchmark Comparison

Comparison against the 8,000-book SQLite benchmarks from [Audiobookshelf Plus](https://github.com/donkevlar/audiobookshelf-plus) (`rustyshelf benchmark --books 8000`, release build):

| Action | Upstream ABS (Node) | Audiobookshelf Plus (Node) | RustyShelf (Rust) | vs. Upstream | vs. Plus |
|---|---:|---:|---:|---:|---:|
| **Live Library Search** | 458.3 ms | 79.8 ms | **0.39 ms** | **1,175x faster** | **204x faster** |
| **Filter Menu Data (Cold Load)** | 566.5 ms | 81.0 ms | **27.54 ms** | **20.6x faster** | **2.9x faster** |
| **Custom Filtered Home Shelf** | 157.2 ms | 39.7 ms | **14.27 ms** | **11.0x faster** | **2.8x faster** |
| **Narrators Page** | 202.8 ms | 23.0 ms | **21.53 ms** | **9.4x faster** | **1.1x faster** |
| **Authors Page (with Book Counts)** | 347.8 ms | 3.0 ms | **2.55 ms** | **136x faster** | **1.2x faster** |

> [!NOTE]
> RustyShelf numbers were measured via `rustyshelf benchmark --books 8000` (synthetic 8,000-book library seeded in 378.5 ms); Upstream ABS and Audiobookshelf Plus numbers are from the [Audiobookshelf Plus 8,000-book benchmark table](https://github.com/donkevlar/audiobookshelf-plus#-database-performance-benchmarks).

---

## Quick Start

### Docker Compose
Multi-architecture (`linux/amd64`, `linux/arm64`) images with the bundled Web UI are published to GitHub Container Registry:

```yaml
services:
  rustyshelf:
    image: ghcr.io/donkevlar/rustyshelf:latest
    container_name: rustyshelf
    ports:
      - "13378:80"
    volumes:
      - /path/to/audiobooks:/audiobooks
      - /path/to/epub3:/epub3          # Optional: separate EPUB3 Read-Along folder
      - /path/to/podcasts:/podcasts    # Optional: podcasts library
      - /path/to/config:/config
      - /path/to/metadata:/metadata
    environment:
      - TZ=America/New_York
    restart: unless-stopped
```

### Unraid
Use the included template at **[unraid/rustyshelf.xml](./unraid/rustyshelf.xml)** (configured for `ghcr.io/donkevlar/rustyshelf:latest`, port `13378:80`, `/config`, `/metadata`, `/audiobooks`, optional `/epub3` & `/podcasts`, and advanced SQLite tuning variables).

### Migrating from Audiobookshelf / Audiobookshelf Plus
RustyShelf opens existing `absdatabase.sqlite` files directly (all 25 tables, `extraData` JSON fields, and bcrypt user passwords). Always back up your database or test on a copy first:

```bash
# 1. Read-only integrity & schema inspection
rustyshelf migrate inspect --db /config/absdatabase.sqlite

# 2. Dry-run migration check
rustyshelf migrate run --db /config/absdatabase.sqlite --dry-run

# 3. Backup, apply non-breaking performance indexes, and verify
rustyshelf migrate run --db /config/absdatabase.sqlite
```

---

## Environment Variables

| Variable | Default | Description |
|---|---|---|
| `HOST` | `0.0.0.0` | Bind address |
| `PORT` | `80` | HTTP / Socket.IO listen port |
| `CONFIG_PATH` | `/config` | Directory containing `absdatabase.sqlite` |
| `METADATA_PATH` | `/metadata` | Covers, cache, HLS streams, backups, branding icon |
| `WEB_DIST_PATH` | `/app/web/dist` | Static Web UI directory |
| `SQLITE_JOURNAL_MODE` | `WAL` | SQLite journal mode (set `DELETE` for NFSv3 shares) |
| `SQLITE_CACHE_SIZE` | `-65536` | SQLite page cache size (`-65536` = 64 MB) |
| `SQLITE_MMAP_SIZE` | `268435456` | SQLite mmap size in bytes (256 MB) |
| `SQLITE_BUSY_TIMEOUT` | `10000` | SQLite busy timeout in milliseconds |
| `ALLOW_CORS` | `false` | Enable permissive CORS headers |
| `RATE_LIMIT_AUTH_MAX` | `20` | Max failed login attempts per 10-min window (`0` disables) |
| `ROUTER_BASE_PATH` | *(empty)* | Optional reverse-proxy subpath prefix |
| `RUST_LOG` | `rustyshelf=info,tower_http=info` | Tracing log filter |

---

## Workspace & Documentation

RustyShelf is organized as a 9-crate Rust workspace (`rustyshelf-core`, `rustyshelf-db`, `rustyshelf-auth`, `rustyshelf-media`, `rustyshelf-realtime`, `rustyshelf-scanner`, `rustyshelf-epub3`, `rustyshelf-notify`, `rustyshelf-server`):

- **[AGENTS.md](./AGENTS.md)** — Workspace layout, invariants, and quality gates
- **[docs/PROJECT_PLAN.md](./docs/PROJECT_PLAN.md)** — Feature parity matrix and architecture decisions
- **[docs/ARCHITECTURE.md](./docs/ARCHITECTURE.md)** — Request lifecycle, streaming pipeline, and Socket.IO design
- **[docs/DB_MIGRATION.md](./docs/DB_MIGRATION.md)** — 25-table SQLite schema compatibility and rollback guide
- **[docs/SECURITY.md](./docs/SECURITY.md)** — Security parity specification

### Building & Testing Locally

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

---

## License

GPL-3.0-only — compatible with upstream Audiobookshelf.
