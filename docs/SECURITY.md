# RustyShelf — Security Parity Specification

RustyShelf MUST follow the exact same security path as Audiobookshelf (`v2.38.0`) and Audiobookshelf Plus (`v2.38.0+epub3.18`). Every item below requires at least one automated test in `crates/rustyshelf-auth` or `crates/rustyshelf-server`.

---

## 1. Authentication & Session Security
1. **Password Hashing & Migration Compatibility:**
   - Verify existing Sequelize/Node `bcryptjs` hashes (`$2a$`, `$2b$`, `$2y$`) directly using Rust's `bcrypt` crate — zero forced password resets on migration.
   - Hash new passwords with bcrypt cost >= 10 (or configurable cost).
   - Constant-time comparison for tokens/secrets (`subtle::ConstantTimeEq`).
2. **JWT Access Tokens & Rotating Refresh Tokens:**
   - Access tokens signed with HS256 using the persisted server JWT secret (`settings` / `TokenManager` secret).
   - Reject refresh tokens presented as API access tokens (`jwtAuthCheck` equivalent).
   - Reject access tokens for inactive (`isActive = false`) or locked (`isLocked = true`) users.
   - Refresh token rotation on `/auth/refresh`: invalidate old token, store `lastRefreshToken` window if needed, and revoke the session family on reuse.
   - Password change invalidation:
     - Self password change: keep current session, delete all other sessions for that user.
     - Admin password reset: delete ALL sessions for the target user.
3. **API Keys:**
   - Support `Authorization: Bearer <apiKey>` for active, non-expired `apiKeys` rows bound to active users.
4. **OIDC (`OidcAuthStrategy` Parity):**
   - Strict same-origin `is_valid_web_callback_url` validation:
     - Allow same-origin relative paths within `ROUTER_BASE_PATH` and same-origin absolute `http(s)://` URLs (honoring `x-forwarded-proto`).
     - Reject protocol-relative (`//evil.com`), backslash-prefixed (`/\evil.com`), encoded protocol-relative (`/%2f%2f`), absolute external URLs, empty/malformed URLs, and paths outside `ROUTER_BASE_PATH`.
   - OIDC auth session cache MUST enforce a **10-minute TTL with automatic purge** so abandoned mobile/web logins cannot leak memory or be replayed.

---

## 2. Rate Limiting
- **Auth Rate Limiter (`/login`, `/auth/*`):**
  - Shares a single bucket per client across rotating spoofable IP headers unless behind trusted proxy; returns HTTP `429` after max failures.
  - Does **not** consume a failure slot for successful logins.
  - Configurable / disableable via `RATE_LIMIT_AUTH_MAX=0`.
- **Password Change Rate Limiter:**
  - Keyed by authenticated `userId` (ignores client IP headers).
  - Does **not** consume a slot on successful password update.

---

## 3. Authorization & RBAC Matrix
Every handler MUST check permissions before touching data:
- **User roles:** `root` > `admin` > `user` > `guest`.
- **Per-user permission flags:** `download`, `update`, `delete`, `upload`, `accessAllLibraries`, `accessAllTags`, `accessExplicitContent`, `selectedTagsNotAccessible`, `epub3ReadAlong`.
- **Item-level access enforcement:**
  - All single-item, batch (`batch/get`, `batch/update`, `batch/delete`), download (`downloadMultiple`), and stream endpoints MUST verify `user.can_access_library_item(item)` (library access + explicit content + tag allow/deny list) and return `403` on violation.
  - Bulk download (`downloadMultiple`) MUST reject the entire request with `403` if ANY requested item is forbidden.
  - `DELETE /api/items/:id/epub3/link` and `POST /api/items/:id/epub3/link` are **admin-only** (even if `canDelete == false`, since unlinking never deletes disk files).
  - `POST /api/libraries/:id/audible-ratings/sync` is **admin-only**.
  - `PATCH /api/me/item/:id/rating` verifies `user.can_access_library_item(item)` and validates integer `1..=5` or `null`.

---

## 4. Filesystem, Upload & Path Traversal Safety
1. **Path Containment & Symlink Escape Prevention:**
   - Canonicalize both root folder and target file path (`std::fs::canonicalize`) and verify `is_same_or_sub_path` (handling Windows drive/UNC prefixes and POSIX paths cleanly).
   - Reject symlinks escaping configured library folders or `epub3Folders`.
   - Reject overlapping `epub3Folders` and standard `libraryFolders`.
2. **Upload Collision & Nested Path Protection:**
   - Reject uploads whose resolved path escapes the library folder.
   - Refuse overwriting existing files unless `overwrite=true` AND user has `canDelete` permission.
   - Refuse uploads nested inside an existing library item directory (including case-insensitive collisions on case-insensitive filesystems and `..` prefix names).
   - Clean up temporary upload files (`tmp-*`) on permission rejection or handler error; never mount upload parser on routes that don't accept uploads.
3. **EPUB3 ZIP Entry & Path Safety:**
   - Reject `../` path traversal and external URL schemes (`http://`, `file://`, `javascript:`) when resolving OPF/SMIL relative paths inside EPUB archives.

---

## 5. Content Sanitization, CORS & HTTP Headers
- **HTML Sanitization:** Sanitize author & book descriptions via `ammonia` on update/match and when serializing stored descriptions (`toOldJSON`).
- **Audible Review Text:** Decode HTML entities and strip all HTML tags so reviews render strictly as plain text.
- **Branding Icon Uploads (`/api/branding/icon`, `/public/branding/icon`):**
  - Admin-only upload, max size `2 MB`, magic-byte validation (PNG/JPEG/WebP/GIF/SVG-sanitized or raster-only matching reference), temp file cleanup on rejection.
  - Serve `/public/branding/icon` with `X-Content-Type-Options: nosniff` and `Content-Security-Policy: default-src 'none'; sandbox`.
- **CORS:**
  - Preserve exact upstream CORS rules: disabled by default unless `ALLOW_CORS=1`, dev mode, configured `allowedOrigins`, or read-only media endpoints (`/api/items/:id/ebook`, `/api/items/:id/epub3`, etc.) for mobile Capacitor/Ionic WebView origins.
- **Body Limits:** Enforce `10 MB` JSON body limit on `/api/*` routes.
