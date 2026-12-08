# RustyShelf — SQLite Schema Compatibility & Migration Specification

## 1. Zero-Loss Migration Philosophy
RustyShelf MUST be a **drop-in upgrade** for existing Audiobookshelf (`v2.38.0`) and Audiobookshelf Plus (`v2.38.0+epub3.*`) installations:
- **Same SQLite file:** Reads `/config/absdatabase.sqlite` directly.
- **No destructive schema rewrites:** All 25 upstream Sequelize tables, primary keys (UUIDs), foreign keys, timestamps, and JSON columns remain intact so users can even roll back to Audiobookshelf Plus if needed.
- **Zero-migration `extraData` conventions:** All Plus features live in existing JSON columns (`extraData` on `libraryItems`, `users`, and `settings` on `libraries` / `settings` table), identical to Audiobookshelf Plus.

---

## 2. Complete 25-Table Inventory (from `absdatabase.sqlite`)

| # | Table Name | Key Columns & JSON Blobs | Notes |
|---|---|---|---|
| 1 | `users` | `id`, `username`, `email`, `pash` (bcrypt), `type`, `token`, `isActive`, `isLocked`, `permissions` (JSON), `bookmarks` (JSON), `extraData` (JSON) | `extraData` holds `bookRatings`, `homeShelvesByLibrary`, `brandingColorScheme`, `brandingCustomColors`, `epub3ReadAlong` |
| 2 | `sessions` | `id`, `userId`, `refreshToken`, `lastRefreshToken`, `ipAddress`, `userAgent`, `expiresAt` | Rotating refresh token sessions |
| 3 | `apiKeys` | `id`, `name`, `description`, `apiKey`, `userId`, `isActive`, `expiresAt` | Bearer API keys |
| 4 | `libraries` | `id`, `name`, `displayOrder`, `icon`, `mediaType`, `provider`, `settings` (JSON), `extraData` (JSON) | `settings` holds `epub3Folders`, `epub3AutoMatchExistingBooks`, `audiobooksOnly`, `homeShelves`, `allowUserHomeShelves`, `readAlongShelfAutoEnabled` |
| 5 | `libraryFolders` | `id`, `path`, `libraryId` | Standard media root folders |
| 6 | `books` | `id`, `title`, `titleIgnorePrefix`, `subtitle`, `publishedYear`, `publisher`, `description`, `isbn`, `asin`, `language`, `explicit`, `abridged`, `coverPath`, `duration`, `narrators` (JSON), `audioFiles` (JSON), `ebookFile` (JSON), `chapters` (JSON), `tags` (JSON), `genres` (JSON) | `ebookFile` may contain `isEpub3`, `hasMediaOverlays`, `hasEmbeddedAudio`, `epub3Duration` |
| 7 | `podcasts` | `id`, `title`, `titleIgnorePrefix`, `author`, `releaseDate`, `feedURL`, `imageURL`, `description`, `itunesPageURL`, `itunesId`, `itunesArtistId`, `language`, `explicit`, `autoDownloadEpisodes`, `autoDownloadSchedule`, `tags` (JSON), `genres` (JSON), `coverPath` | Podcast metadata |
| 8 | `podcastEpisodes` | `id`, `index`, `season`, `episode`, `episodeType`, `title`, `subtitle`, `description`, `pubDate`, `enclosure` (JSON), `audioFile` (JSON), `chapters` (JSON), `publishedAt`, `podcastId` | Podcast episodes |
| 9 | `libraryItems` | `id`, `ino`, `isFile`, `isMissing`, `isInvalid`, `mtime`, `ctime`, `birthtime`, `size`, `path`, `relPath`, `mediaId`, `mediaType`, `libraryId`, `libraryFolderId`, `libraryFiles` (JSON), `extraData` (JSON), `title`, `titleIgnorePrefix`, `authorNamesFirstLast`, `authorNamesLastFirst` | `extraData` holds `epub3File`, `isEpub3Standalone`, `epub3FolderId`, `epub3SyncConfig`, `audibleRating`, `serverRating` |
| 10 | `mediaProgresses` | `id`, `userId`, `mediaItemId`, `mediaItemType`, `duration`, `currentTime`, `isFinished`, `hideFromContinueListening`, `ebookLocation`, `ebookProgress`, `finishedAt`, `extraData` (JSON) | Per-user listening & reading progress |
| 11 | `series` | `id`, `name`, `nameIgnorePrefix`, `description`, `libraryId` | Book series |
| 12 | `bookSeries` | `id`, `sequence`, `bookId`, `seriesId` | Join table with sequence string |
| 13 | `authors` | `id`, `name`, `lastFirst`, `asin`, `description`, `imagePath`, `libraryId` | Book authors |
| 14 | `bookAuthors` | `id`, `bookId`, `authorId` | Join table |
| 15 | `collections` | `id`, `name`, `description`, `libraryId` | Admin collections |
| 16 | `collectionBooks` | `id`, `order`, `collectionId`, `bookId` | Ordered collection items |
| 17 | `playlists` | `id`, `name`, `description`, `libraryId`, `userId` | User playlists |
| 18 | `playlistMediaItems` | `id`, `order`, `mediaItemId`, `mediaItemType`, `playlistId` | Ordered playlist items |
| 19 | `devices` | `id`, `deviceId`, `userId`, `ipAddress`, `deviceName`, `clientName`, `clientVersion`, `sdkVersion` | Client device records |
| 20 | `playbackSessions` | `id`, `mediaItemId`, `mediaItemType`, `libraryId`, `libraryItemId`, `userId`, `deviceId`, `displayTitle`, `displayAuthor`, `mediaMetadata` (JSON), `chapters` (JSON), `playMethod`, `mediaPlayer`, `duration`, `startTime`, `currentTime`, `timeListening`, `date`, `dayOfWeek` | Listening history & stats |
| 21 | `feeds` | `id`, `slug`, `entityType`, `entityId`, `entityUpdatedAt`, `serverAddress`, `feedURL`, `imageURL`, `siteURL`, `title`, `description`, `author`, `podcastType`, `language`, `ownerName`, `ownerEmail`, `explicit`, `preventIndexing`, `meta` (JSON), `userId` | Open RSS feeds |
| 22 | `feedEpisodes` | `id`, `title`, `author`, `description`, `siteURL`, `enclosureURL`, `enclosureType`, `enclosureSize`, `pubDate`, `season`, `episode`, `episodeType`, `duration`, `filePath`, `explicit`, `feedId` | Open RSS feed episodes |
| 23 | `settings` | `key`, `value` (JSON) | Stores `server-settings` (including `branding*`, `showAudibleRatings`, `allowUserHomeShelves`), `notification-settings`, `email-settings` |
| 24 | `customMetadataProviders` | `id`, `name`, `mediaType`, `url`, `authHeaderValue`, `slug` | Custom metadata providers |
| 25 | `mediaItemShares` | `id`, `slug`, `mediaItemId`, `mediaItemType`, `pash`, `expiresAt`, `isDownloadable`, `userId` | Public share links |

*(Plus `migrationsMeta` table used by upstream `MigrationManager` — RustyShelf MUST preserve it untouched.)*

---

## 3. SQLite PRAGMAs & 24 Non-Breaking Indexes
On every connection open, `rustyshelf-db` applies the exact same env-overridable PRAGMAs as Audiobookshelf Plus:
- `PRAGMA journal_mode = WAL` (`SQLITE_JOURNAL_MODE`, with automatic fallback to `DELETE` if WAL fails on NFSv3)
- `PRAGMA synchronous = NORMAL` when in WAL (`SQLITE_SYNCHRONOUS`)
- `PRAGMA busy_timeout = 10000` (`SQLITE_BUSY_TIMEOUT`)
- `PRAGMA cache_size = -64000` (`SQLITE_CACHE_SIZE`, 64 MB)
- `PRAGMA temp_store = MEMORY` (`SQLITE_TEMP_STORE`)
- `PRAGMA mmap_size = 268435456` (`SQLITE_MMAP_SIZE`, 256 MB)
- `PRAGMA foreign_keys = ON`
- `PRAGMA optimize` on clean shutdown

And ensures all 24 `CREATE INDEX IF NOT EXISTS idx_absplus_*` indexes exist (read exact index definitions from `c:\Users\kevin\audiobookshelf\server\Database.js` → `ensurePerformanceIndexes()`).

---

## 4. SQLite `NULL` Three-Valued Logic Rule (Critical Invariant)
In SQLite, `NOT (json_valid(col) AND ...)` evaluates to **`NULL`** (dropping the row!) whenever `col` is `NULL`.
Every JSON predicate in `rustyshelf-db` MUST wrap with `COALESCE(..., 0)` or explicit `IS NULL`:
```sql
-- Safe "has valid EPUB3" predicate:
(COALESCE(json_valid(libraryItem.extraData), 0) = 1
  AND COALESCE(json_extract(libraryItem.extraData, '$.epub3File.isEpub3'), 0) = 1
  AND COALESCE(json_extract(libraryItem.extraData, '$.epub3File.hasMediaOverlays'), 0) = 1
  AND COALESCE(json_extract(libraryItem.extraData, '$.epub3File.hasEmbeddedAudio'), 0) = 1)
```

---

## 5. `rustyshelf migrate` CLI Workflow
To guarantee safe, repeatable migrations from Audiobookshelf / Audiobookshelf Plus:
1. **`rustyshelf migrate inspect --db /config/absdatabase.sqlite`**:
   - Opens read-only, validates SQLite integrity (`PRAGMA integrity_check`), reports table row counts across all 25 tables, detects upstream DB version from `migrationsMeta`, and audits `extraData` JSON validity.
2. **`rustyshelf migrate run --db /config/absdatabase.sqlite [--dry-run]`**:
   - Creates a timestamped backup (`absdatabase.sqlite.pre-rustyshelf-<timestamp>.bak`) using SQLite's online backup API.
   - Verifies all 25 expected tables & triggers (`update_library_items_title`, `update_library_items_author_names_*`, etc.) exist.
   - Creates any missing `idx_absplus_*` indexes and runs `ANALYZE`.
   - Runs a read-back verification pass decoding every `User`, `Library`, `Setting`, and sampled `LibraryItem` into Rust domain structs to confirm 0 deserialization errors.
3. **Rollback Guarantee:**
   - Because RustyShelf does not drop/rename upstream columns or tables, shutting down RustyShelf and restarting Audiobookshelf Plus on the same `absdatabase.sqlite` works immediately, and the `.bak` file provides a point-in-time snapshot.
