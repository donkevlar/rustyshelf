# RustyShelf

**RustyShelf** is a ground-up Rust re-implementation of **Audiobookshelf Plus** — a self-hosted audiobook, podcast, and EPUB3 Read-Along server — engineered to **feel the same**, **perform the same or better**, **follow the exact same security path**, and **migrate seamlessly from existing `absdatabase.sqlite` databases**.

> [!NOTE]
> **Status:** Planning & Architecture complete. Ready for 3-phase agentic implementation.

## Core Goals
- **Drop-In Experience & Client Compatibility:** Wire-compatible REST API, Socket.IO real-time events, and web UI behavior — compatible with upstream Audiobookshelf mobile apps and the Audiobookshelf Plus Android app.
- **Native Rust Performance:** Built on `tokio`, `axum`, `sqlx` (SQLite), and `socketioxide` for low memory footprint, instant startup, zero-DB Range streaming hot paths, and fast large-library queries.
- **Zero-Loss SQLite Migration:** Opens and migrates existing Audiobookshelf / Audiobookshelf Plus `absdatabase.sqlite` databases (all 25 tables + `extraData` JSON conventions + bcrypt password hashes) with zero data loss.
- **Security Parity:** Preserves every upstream and Plus security boundary — bcrypt password verification, JWT + rotating refresh tokens, API keys, OIDC with strict same-origin callback validation, rate limiting, symlink-escape protection, HTML sanitization, and fine-grained RBAC.
- **Full Audiobookshelf Plus Feature Set:** Strict-validated EPUB3 Read-Along (SMIL 3.0 + `?lite=1` streaming), Audible + Personal 5-Star + Server Average Ratings, Library Home Customizer (with default auto-enabled *Read-along Books* row), Custom Branding & Per-User Themes, and Native Rich Discord / Webhook Notifications.

## Documentation & Agentic Plan
All planning documents are structured for autonomous, phased execution:

1. **[AGENTS.md](./AGENTS.md)** — Agentic operating manual, hard boundaries, crate map, and verification gates.
2. **[docs/PROJECT_PLAN.md](./docs/PROJECT_PLAN.md)** — Master project plan, technology stack decisions, parity matrix, and performance targets.
3. **[docs/ARCHITECTURE.md](./docs/ARCHITECTURE.md)** — Cargo workspace design, request lifecycle, streaming pipeline, Socket.IO & web UI strategy.
4. **[docs/DB_MIGRATION.md](./docs/DB_MIGRATION.md)** — 25-table SQLite schema mapping, PRAGMAs, 24 additive indexes, and migration/rollback verification.
5. **[docs/SECURITY.md](./docs/SECURITY.md)** — Complete security parity specification (auth, RBAC, rate limits, path traversal, OIDC, CSP/CORS).
6. **3-Phase Execution Blueprints:**
   - **[Phase 1 — Foundation, SQLite Compatibility & Security](./docs/PHASE_1_FOUNDATION.md)**
   - **[Phase 2 — Media Streaming, Scanners, Real-Time & Podcasts](./docs/PHASE_2_MEDIA_AND_REALTIME.md)**
   - **[Phase 3 — Audiobookshelf Plus Features, Web UI Parity & Production Cutover](./docs/PHASE_3_PLUS_FEATURES_AND_CUTOVER.md)**
