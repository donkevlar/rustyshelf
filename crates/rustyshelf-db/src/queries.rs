use crate::Database;
use chrono::{DateTime, Utc};
use rustyshelf_core::models::{compute_has_epub3, User};
use rustyshelf_core::rbac::AccessCheckItem;
use rustyshelf_core::validation::sanitize_description;
use rustyshelf_core::{AppError, AppResult};
use serde_json::{json, Value};
use sqlx::Row;
use uuid::Uuid;

fn parse_json(raw: Option<String>, fallback: Value) -> Value {
    raw.and_then(|s| serde_json::from_str::<Value>(&s).ok())
        .unwrap_or(fallback)
}

fn parse_ts_ms(raw: Option<String>) -> i64 {
    let Some(s) = raw else {
        return 0;
    };
    if let Ok(ms) = s.parse::<i64>() {
        return ms;
    }
    if let Ok(dt) = DateTime::parse_from_rfc3339(&s) {
        return dt.timestamp_millis();
    }
    if let Ok(ndt) = chrono::NaiveDateTime::parse_from_str(&s, "%Y-%m-%d %H:%M:%S%.f") {
        return ndt.and_utc().timestamp_millis();
    }
    if let Ok(ndt) = chrono::NaiveDateTime::parse_from_str(&s, "%Y-%m-%d %H:%M:%S") {
        return ndt.and_utc().timestamp_millis();
    }
    0
}

impl Database {
    // ========================
    // Expanded Item & Batch
    // ========================

    /// Fetch a single library item in `toOldJSONExpanded()` shape (strict superset of minified).
    pub async fn get_item_expanded_by_id(&self, item_id: &str) -> AppResult<Option<Value>> {
        let row = sqlx::query(
            r#"SELECT li.id, li.ino, li.libraryId, li.libraryFolderId, li.path, li.relPath,
                      li.isFile, li.size, li.isMissing, li.isInvalid, li.mediaType,
                      li.libraryFiles, li.extraData, li.createdAt, li.updatedAt,
                      li.authorNamesFirstLast, li.authorNamesLastFirst,
                      b.id AS bookId, b.title, b.titleIgnorePrefix, b.subtitle,
                      b.publishedYear, b.publisher, b.description, b.isbn, b.asin,
                      b.language, b.explicit, b.abridged, b.coverPath, b.duration,
                      b.narrators, b.audioFiles, b.ebookFile, b.chapters, b.tags, b.genres
               FROM libraryItems li
               LEFT JOIN books b ON li.mediaType = 'book' AND b.id = li.mediaId
               WHERE li.id = ?"#,
        )
        .bind(item_id)
        .fetch_optional(self.read_pool())
        .await
        .map_err(|e| AppError::Database(e.to_string()))?;

        let Some(r) = row else {
            return Ok(None);
        };

        let book_id: String = r
            .try_get::<Option<String>, _>("bookId")
            .ok()
            .flatten()
            .unwrap_or_default();
        let extra = parse_json(r.try_get("extraData").ok(), json!({}));
        let library_files = parse_json(r.try_get("libraryFiles").ok(), json!([]));
        let audio_files = parse_json(r.try_get("audioFiles").ok(), json!([]));
        let chapters = parse_json(r.try_get("chapters").ok(), json!([]));
        let ebook_file_raw: Option<String> = r.try_get("ebookFile").ok().flatten();
        let ebook_file = ebook_file_raw
            .and_then(|s| serde_json::from_str::<Value>(&s).ok())
            .filter(|v| !v.is_null());

        let has_epub3 = compute_has_epub3(&extra, ebook_file.as_ref());
        let is_standalone = extra
            .get("isEpub3Standalone")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        let duration: f64 = if is_standalone {
            0.0
        } else {
            r.try_get("duration").unwrap_or(0.0)
        };
        let folder_id = r
            .try_get::<Option<String>, _>("libraryFolderId")
            .ok()
            .flatten()
            .or_else(|| {
                extra
                    .get("epub3FolderId")
                    .and_then(|v| v.as_str())
                    .map(String::from)
            })
            .unwrap_or_default();

        // Fetch linked authors & series concurrently
        let (author_rows, series_rows) = tokio::try_join!(
            sqlx::query(
                r#"SELECT a.id, a.name FROM authors a
                   INNER JOIN bookAuthors ba ON ba.authorId = a.id
                   WHERE ba.bookId = ? ORDER BY ba.createdAt ASC"#
            )
            .bind(&book_id)
            .fetch_all(self.read_pool()),
            sqlx::query(
                r#"SELECT s.id, s.name, bs.sequence FROM series s
                   INNER JOIN bookSeries bs ON bs.seriesId = s.id
                   WHERE bs.bookId = ? ORDER BY bs.createdAt ASC"#
            )
            .bind(&book_id)
            .fetch_all(self.read_pool()),
        )
        .map_err(|e| AppError::Database(e.to_string()))?;

        let authors: Vec<Value> = author_rows
            .into_iter()
            .map(|a| {
                json!({
                    "id": a.try_get::<String, _>("id").unwrap_or_default(),
                    "name": a.try_get::<String, _>("name").unwrap_or_default()
                })
            })
            .collect();
        let series: Vec<Value> = series_rows
            .into_iter()
            .map(|s| {
                json!({
                    "id": s.try_get::<String, _>("id").unwrap_or_default(),
                    "name": s.try_get::<String, _>("name").unwrap_or_default(),
                    "sequence": s.try_get::<Option<String>, _>("sequence").ok().flatten()
                })
            })
            .collect();

        let narrators = parse_json(r.try_get("narrators").ok(), json!([]));
        let narrator_name = narrators
            .as_array()
            .map(|arr| {
                arr.iter()
                    .filter_map(|v| v.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            })
            .unwrap_or_default();
        let num_tracks = audio_files.as_array().map(|a| a.len()).unwrap_or(0);
        let num_chapters = chapters.as_array().map(|a| a.len()).unwrap_or(0);
        let num_files = library_files.as_array().map(|a| a.len()).unwrap_or(0);
        let raw_desc: Option<String> = r.try_get("description").ok().flatten();

        Ok(Some(json!({
            "id": r.try_get::<String, _>("id").unwrap_or_default(),
            "ino": r.try_get::<Option<String>, _>("ino").ok().flatten().unwrap_or_default(),
            "libraryId": r.try_get::<String, _>("libraryId").unwrap_or_default(),
            "folderId": folder_id,
            "path": r.try_get::<Option<String>, _>("path").ok().flatten().unwrap_or_default(),
            "relPath": r.try_get::<Option<String>, _>("relPath").ok().flatten().unwrap_or_default(),
            "isFile": r.try_get::<i64, _>("isFile").unwrap_or(0) != 0,
            "addedAt": parse_ts_ms(r.try_get::<Option<String>, _>("createdAt").ok().flatten()),
            "updatedAt": parse_ts_ms(r.try_get::<Option<String>, _>("updatedAt").ok().flatten()),
            "isMissing": r.try_get::<i64, _>("isMissing").unwrap_or(0) != 0,
            "isInvalid": r.try_get::<i64, _>("isInvalid").unwrap_or(0) != 0,
            "mediaType": r.try_get::<String, _>("mediaType").unwrap_or_else(|_| "book".to_string()),
            "numFiles": num_files,
            "size": r.try_get::<i64, _>("size").unwrap_or(0),
            "hasEpub3": has_epub3,
            "audibleRating": extra.get("audibleRating").cloned().unwrap_or(Value::Null),
            "serverRating": extra.get("serverRating").cloned().unwrap_or(Value::Null),
            "isEpub3Standalone": is_standalone,
            "epub3File": extra.get("epub3File").cloned().unwrap_or(Value::Null),
            "epub3SyncConfig": extra.get("epub3SyncConfig").cloned().unwrap_or(Value::Null),
            "libraryFiles": library_files,
            "media": {
                "id": book_id,
                "metadata": {
                    "title": r.try_get::<Option<String>, _>("title").ok().flatten(),
                    "titleIgnorePrefix": r.try_get::<Option<String>, _>("titleIgnorePrefix").ok().flatten(),
                    "subtitle": r.try_get::<Option<String>, _>("subtitle").ok().flatten(),
                    "authors": authors,
                    "narrators": narrators,
                    "series": series,
                    "authorName": r.try_get::<Option<String>, _>("authorNamesFirstLast").ok().flatten().unwrap_or_default(),
                    "authorNameLF": r.try_get::<Option<String>, _>("authorNamesLastFirst").ok().flatten().unwrap_or_default(),
                    "narratorName": narrator_name,
                    "genres": parse_json(r.try_get("genres").ok(), json!([])),
                    "publishedYear": r.try_get::<Option<String>, _>("publishedYear").ok().flatten(),
                    "publisher": r.try_get::<Option<String>, _>("publisher").ok().flatten(),
                    "description": sanitize_description(raw_desc.as_deref()),
                    "isbn": r.try_get::<Option<String>, _>("isbn").ok().flatten(),
                    "asin": r.try_get::<Option<String>, _>("asin").ok().flatten(),
                    "language": r.try_get::<Option<String>, _>("language").ok().flatten(),
                    "explicit": r.try_get::<i64, _>("explicit").unwrap_or(0) != 0,
                    "abridged": r.try_get::<i64, _>("abridged").unwrap_or(0) != 0
                },
                "coverPath": r.try_get::<Option<String>, _>("coverPath").ok().flatten(),
                "tags": parse_json(r.try_get("tags").ok(), json!([])),
                "audioFiles": audio_files,
                "chapters": chapters,
                "ebookFile": ebook_file,
                "numTracks": num_tracks,
                "numAudioFiles": num_tracks,
                "numChapters": num_chapters,
                "duration": duration,
                "size": r.try_get::<i64, _>("size").unwrap_or(0),
                "ebookFormat": ebook_file.as_ref().and_then(|e| e.get("ebookFormat")).and_then(|v| v.as_str())
            }
        })))
    }

    pub async fn delete_library_item_by_id(&self, item_id: &str) -> AppResult<bool> {
        let res = sqlx::query("DELETE FROM libraryItems WHERE id = ?")
            .bind(item_id)
            .execute(self.write_pool())
            .await
            .map_err(|e| AppError::Database(e.to_string()))?;
        Ok(res.rows_affected() > 0)
    }

    // ========================
    // Series, FilterData, Search & Stats
    // ========================

    pub async fn get_library_series_paginated(
        &self,
        library_id: &str,
        limit: i64,
        offset: i64,
    ) -> AppResult<(Vec<Value>, i64)> {
        let total: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM series WHERE libraryId = ?")
            .bind(library_id)
            .fetch_one(self.read_pool())
            .await
            .map_err(|e| AppError::Database(e.to_string()))?;

        let rows = sqlx::query(
            r#"SELECT s.id, s.name, s.nameIgnorePrefix, s.description, s.createdAt, s.updatedAt,
                      COUNT(bs.bookId) AS numBooks, COALESCE(SUM(b.duration), 0) AS totalDuration
               FROM series s
               LEFT JOIN bookSeries bs ON bs.seriesId = s.id
               LEFT JOIN books b ON b.id = bs.bookId
               WHERE s.libraryId = ?
               GROUP BY s.id
               ORDER BY COALESCE(s.nameIgnorePrefix, s.name) COLLATE NOCASE ASC
               LIMIT ? OFFSET ?"#,
        )
        .bind(library_id)
        .bind(limit)
        .bind(offset)
        .fetch_all(self.read_pool())
        .await
        .map_err(|e| AppError::Database(e.to_string()))?;

        let results = rows
            .into_iter()
            .map(|r| {
                json!({
                    "id": r.try_get::<String, _>("id").unwrap_or_default(),
                    "name": r.try_get::<String, _>("name").unwrap_or_default(),
                    "nameIgnorePrefix": r.try_get::<Option<String>, _>("nameIgnorePrefix").ok().flatten(),
                    "description": r.try_get::<Option<String>, _>("description").ok().flatten(),
                    "addedAt": parse_ts_ms(r.try_get::<Option<String>, _>("createdAt").ok().flatten()),
                    "updatedAt": parse_ts_ms(r.try_get::<Option<String>, _>("updatedAt").ok().flatten()),
                    "totalDuration": r.try_get::<f64, _>("totalDuration").unwrap_or(0.0),
                    "numBooks": r.try_get::<i64, _>("numBooks").unwrap_or(0),
                    "books": []
                })
            })
            .collect();

        Ok((results, total))
    }

    pub async fn get_library_filter_data(&self, library_id: &str) -> AppResult<Value> {
        let (
            authors,
            series,
            genres,
            tags,
            narrators,
            languages,
            publishers,
            book_count,
        ) = tokio::try_join!(
            sqlx::query("SELECT id, name FROM authors WHERE libraryId = ? ORDER BY name COLLATE NOCASE ASC")
                .bind(library_id)
                .fetch_all(self.read_pool()),
            sqlx::query("SELECT id, name FROM series WHERE libraryId = ? ORDER BY name COLLATE NOCASE ASC")
                .bind(library_id)
                .fetch_all(self.read_pool()),
            sqlx::query_scalar::<_, String>(
                r#"SELECT DISTINCT TRIM(j.value) FROM libraryItems li
                   INNER JOIN books b ON b.id = li.mediaId
                   JOIN json_each(b.genres) j
                   WHERE li.libraryId = ? AND li.mediaType = 'book' AND COALESCE(json_valid(b.genres), 0) = 1 AND TRIM(j.value) != ''
                   ORDER BY 1 COLLATE NOCASE ASC"#
            )
            .bind(library_id)
            .fetch_all(self.read_pool()),
            sqlx::query_scalar::<_, String>(
                r#"SELECT DISTINCT TRIM(j.value) FROM libraryItems li
                   INNER JOIN books b ON b.id = li.mediaId
                   JOIN json_each(b.tags) j
                   WHERE li.libraryId = ? AND li.mediaType = 'book' AND COALESCE(json_valid(b.tags), 0) = 1 AND TRIM(j.value) != ''
                   ORDER BY 1 COLLATE NOCASE ASC"#
            )
            .bind(library_id)
            .fetch_all(self.read_pool()),
            sqlx::query_scalar::<_, String>(
                r#"SELECT DISTINCT TRIM(j.value) FROM libraryItems li
                   INNER JOIN books b ON b.id = li.mediaId
                   JOIN json_each(b.narrators) j
                   WHERE li.libraryId = ? AND li.mediaType = 'book' AND COALESCE(json_valid(b.narrators), 0) = 1 AND TRIM(j.value) != ''
                   ORDER BY 1 COLLATE NOCASE ASC"#
            )
            .bind(library_id)
            .fetch_all(self.read_pool()),
            sqlx::query_scalar::<_, String>(
                r#"SELECT DISTINCT TRIM(b.language) FROM libraryItems li
                   INNER JOIN books b ON b.id = li.mediaId
                   WHERE li.libraryId = ? AND li.mediaType = 'book' AND b.language IS NOT NULL AND TRIM(b.language) != ''
                   ORDER BY 1 COLLATE NOCASE ASC"#
            )
            .bind(library_id)
            .fetch_all(self.read_pool()),
            sqlx::query_scalar::<_, String>(
                r#"SELECT DISTINCT TRIM(b.publisher) FROM libraryItems li
                   INNER JOIN books b ON b.id = li.mediaId
                   WHERE li.libraryId = ? AND li.mediaType = 'book' AND b.publisher IS NOT NULL AND TRIM(b.publisher) != ''
                   ORDER BY 1 COLLATE NOCASE ASC"#
            )
            .bind(library_id)
            .fetch_all(self.read_pool()),
            sqlx::query_scalar::<_, i64>(
                "SELECT COUNT(*) FROM libraryItems WHERE libraryId = ? AND mediaType = 'book'"
            )
            .bind(library_id)
            .fetch_one(self.read_pool()),
        )
        .map_err(|e| AppError::Database(e.to_string()))?;

        let author_list: Vec<Value> = authors
            .into_iter()
            .map(|r| {
                json!({
                    "id": r.try_get::<String, _>("id").unwrap_or_default(),
                    "name": r.try_get::<String, _>("name").unwrap_or_default()
                })
            })
            .collect();
        let series_list: Vec<Value> = series
            .into_iter()
            .map(|r| {
                json!({
                    "id": r.try_get::<String, _>("id").unwrap_or_default(),
                    "name": r.try_get::<String, _>("name").unwrap_or_default()
                })
            })
            .collect();

        Ok(json!({
            "authors": author_list,
            "genres": genres,
            "tags": tags,
            "series": series_list,
            "narrators": narrators,
            "languages": languages,
            "publishers": publishers,
            "publishedDecades": [],
            "bookCount": book_count,
            "authorCount": author_list.len(),
            "seriesCount": series_list.len()
        }))
    }

    /// Parallel library search across books, authors, series, and narrators.
    pub async fn search_library(
        &self,
        library_id: &str,
        query: &str,
        limit: i64,
    ) -> AppResult<Value> {
        let pattern = format!("%{}%", query.trim());
        let (book_rows, author_rows, series_rows) = tokio::try_join!(
            sqlx::query(
                r#"SELECT li.id, b.title, li.authorNamesFirstLast
                   FROM libraryItems li
                   INNER JOIN books b ON b.id = li.mediaId
                   WHERE li.libraryId = ? AND li.mediaType = 'book'
                     AND (b.title LIKE ? COLLATE NOCASE OR li.authorNamesFirstLast LIKE ? COLLATE NOCASE OR b.asin LIKE ? COLLATE NOCASE)
                   LIMIT ?"#
            )
            .bind(library_id)
            .bind(&pattern)
            .bind(&pattern)
            .bind(&pattern)
            .bind(limit)
            .fetch_all(self.read_pool()),
            sqlx::query(
                "SELECT id, name FROM authors WHERE libraryId = ? AND name LIKE ? COLLATE NOCASE LIMIT ?"
            )
            .bind(library_id)
            .bind(&pattern)
            .bind(limit)
            .fetch_all(self.read_pool()),
            sqlx::query(
                "SELECT id, name FROM series WHERE libraryId = ? AND name LIKE ? COLLATE NOCASE LIMIT ?"
            )
            .bind(library_id)
            .bind(&pattern)
            .bind(limit)
            .fetch_all(self.read_pool()),
        )
        .map_err(|e| AppError::Database(e.to_string()))?;

        let books: Vec<Value> = book_rows
            .into_iter()
            .map(|r| {
                json!({
                    "libraryItem": {
                        "id": r.try_get::<String, _>("id").unwrap_or_default(),
                        "media": {
                            "metadata": {
                                "title": r.try_get::<Option<String>, _>("title").ok().flatten(),
                                "authorName": r.try_get::<Option<String>, _>("authorNamesFirstLast").ok().flatten().unwrap_or_default()
                            }
                        }
                    }
                })
            })
            .collect();
        let authors: Vec<Value> = author_rows
            .into_iter()
            .map(|r| {
                json!({
                    "id": r.try_get::<String, _>("id").unwrap_or_default(),
                    "name": r.try_get::<String, _>("name").unwrap_or_default()
                })
            })
            .collect();
        let series: Vec<Value> = series_rows
            .into_iter()
            .map(|r| {
                json!({
                    "series": {
                        "id": r.try_get::<String, _>("id").unwrap_or_default(),
                        "name": r.try_get::<String, _>("name").unwrap_or_default()
                    },
                    "books": []
                })
            })
            .collect();

        Ok(json!({
            "book": books,
            "podcast": [],
            "narrators": [],
            "tags": [],
            "genres": [],
            "series": series,
            "authors": authors
        }))
    }

    pub async fn get_library_stats(&self, library_id: &str) -> AppResult<Value> {
        let (total_items, total_authors, total_duration, total_size) = tokio::try_join!(
            sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM libraryItems WHERE libraryId = ?")
                .bind(library_id)
                .fetch_one(self.read_pool()),
            sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM authors WHERE libraryId = ?")
                .bind(library_id)
                .fetch_one(self.read_pool()),
            sqlx::query_scalar::<_, f64>(
                r#"SELECT COALESCE(SUM(b.duration), 0.0) FROM libraryItems li
                   INNER JOIN books b ON b.id = li.mediaId
                   WHERE li.libraryId = ? AND li.mediaType = 'book'"#
            )
            .bind(library_id)
            .fetch_one(self.read_pool()),
            sqlx::query_scalar::<_, i64>(
                "SELECT COALESCE(SUM(size), 0) FROM libraryItems WHERE libraryId = ?"
            )
            .bind(library_id)
            .fetch_one(self.read_pool()),
        )
        .map_err(|e| AppError::Database(e.to_string()))?;

        Ok(json!({
            "totalItems": total_items,
            "totalAuthors": total_authors,
            "totalGenres": 0,
            "totalDuration": total_duration,
            "longestItems": [],
            "numAudioTrack": 0,
            "totalSize": total_size,
            "largestItems": [],
            "authorsWithCount": [],
            "genresWithCount": []
        }))
    }

    /// Personalized home shelves (Recently Added + Discover + opt-in Collections).
    pub async fn get_library_personalized(
        &self,
        library_id: &str,
        _user: &User,
        include_collections: bool,
        limit: i64,
    ) -> AppResult<Vec<Value>> {
        let mut shelves = Vec::new();

        let (recent_items, _) = self
            .get_library_book_items_paginated(library_id, limit, 0)
            .await?;
        if !recent_items.is_empty() {
            shelves.push(json!({
                "id": "recently-added",
                "label": "Recently Added",
                "labelStringKey": "LabelRecentlyAdded",
                "type": "book",
                "entities": recent_items
            }));
        }

        if include_collections {
            let collections = self.list_collections(library_id).await?;
            if !collections.is_empty() {
                shelves.push(json!({
                    "id": "collections",
                    "label": "Collections",
                    "labelStringKey": "LabelCollections",
                    "type": "collections",
                    "entities": collections
                }));
            }
        }

        Ok(shelves)
    }

    // ========================
    // Collections, Playlists, Progress & Authors
    // ========================

    pub async fn list_collections(&self, library_id: &str) -> AppResult<Vec<Value>> {
        let rows =
            sqlx::query("SELECT * FROM collections WHERE libraryId = ? ORDER BY createdAt DESC")
                .bind(library_id)
                .fetch_all(self.read_pool())
                .await
                .map_err(|e| AppError::Database(e.to_string()))?;

        Ok(rows
            .into_iter()
            .map(|r| {
                json!({
                    "id": r.try_get::<String, _>("id").unwrap_or_default(),
                    "libraryId": r.try_get::<String, _>("libraryId").unwrap_or_default(),
                    "name": r.try_get::<String, _>("name").unwrap_or_default(),
                    "description": r.try_get::<Option<String>, _>("description").ok().flatten(),
                    "books": [],
                    "lastUpdate": parse_ts_ms(r.try_get::<Option<String>, _>("updatedAt").ok().flatten()),
                    "createdAt": parse_ts_ms(r.try_get::<Option<String>, _>("createdAt").ok().flatten())
                })
            })
            .collect())
    }

    pub async fn create_collection(
        &self,
        library_id: &str,
        name: &str,
        description: Option<&str>,
    ) -> AppResult<Value> {
        let id = Uuid::new_v4().to_string();
        let now = Utc::now().to_rfc3339();
        let clean_desc = sanitize_description(description);
        sqlx::query(
            "INSERT INTO collections (id, name, description, libraryId, createdAt, updatedAt) VALUES (?, ?, ?, ?, ?, ?)",
        )
        .bind(&id)
        .bind(name)
        .bind(&clean_desc)
        .bind(library_id)
        .bind(&now)
        .bind(&now)
        .execute(self.write_pool())
        .await
        .map_err(|e| AppError::Database(e.to_string()))?;

        Ok(json!({
            "id": id,
            "libraryId": library_id,
            "name": name,
            "description": clean_desc,
            "books": [],
            "createdAt": Utc::now().timestamp_millis(),
            "lastUpdate": Utc::now().timestamp_millis()
        }))
    }

    pub async fn list_playlists(&self, library_id: &str, user_id: &str) -> AppResult<Vec<Value>> {
        let rows = sqlx::query(
            "SELECT * FROM playlists WHERE libraryId = ? AND userId = ? ORDER BY createdAt DESC",
        )
        .bind(library_id)
        .bind(user_id)
        .fetch_all(self.read_pool())
        .await
        .map_err(|e| AppError::Database(e.to_string()))?;

        Ok(rows
            .into_iter()
            .map(|r| {
                json!({
                    "id": r.try_get::<String, _>("id").unwrap_or_default(),
                    "libraryId": r.try_get::<String, _>("libraryId").unwrap_or_default(),
                    "userId": r.try_get::<String, _>("userId").unwrap_or_default(),
                    "name": r.try_get::<String, _>("name").unwrap_or_default(),
                    "description": r.try_get::<Option<String>, _>("description").ok().flatten(),
                    "items": [],
                    "lastUpdate": parse_ts_ms(r.try_get::<Option<String>, _>("updatedAt").ok().flatten()),
                    "createdAt": parse_ts_ms(r.try_get::<Option<String>, _>("createdAt").ok().flatten())
                })
            })
            .collect())
    }

    pub async fn create_playlist(
        &self,
        library_id: &str,
        user_id: &str,
        name: &str,
        description: Option<&str>,
    ) -> AppResult<Value> {
        let id = Uuid::new_v4().to_string();
        let now = Utc::now().to_rfc3339();
        let clean_desc = sanitize_description(description);
        sqlx::query(
            "INSERT INTO playlists (id, name, description, libraryId, userId, createdAt, updatedAt) VALUES (?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(&id)
        .bind(name)
        .bind(&clean_desc)
        .bind(library_id)
        .bind(user_id)
        .bind(&now)
        .bind(&now)
        .execute(self.write_pool())
        .await
        .map_err(|e| AppError::Database(e.to_string()))?;

        Ok(json!({
            "id": id,
            "libraryId": library_id,
            "userId": user_id,
            "name": name,
            "description": clean_desc,
            "items": [],
            "createdAt": Utc::now().timestamp_millis(),
            "lastUpdate": Utc::now().timestamp_millis()
        }))
    }

    pub async fn get_author_by_id(&self, author_id: &str) -> AppResult<Option<Value>> {
        let row = sqlx::query("SELECT * FROM authors WHERE id = ?")
            .bind(author_id)
            .fetch_optional(self.read_pool())
            .await
            .map_err(|e| AppError::Database(e.to_string()))?;
        Ok(row.map(|r| {
            let raw_desc: Option<String> = r.try_get("description").ok().flatten();
            json!({
                "id": r.try_get::<String, _>("id").unwrap_or_default(),
                "asin": r.try_get::<Option<String>, _>("asin").ok().flatten(),
                "name": r.try_get::<String, _>("name").unwrap_or_default(),
                "lastFirst": r.try_get::<Option<String>, _>("lastFirst").ok().flatten(),
                "description": sanitize_description(raw_desc.as_deref()),
                "imagePath": r.try_get::<Option<String>, _>("imagePath").ok().flatten(),
                "libraryId": r.try_get::<String, _>("libraryId").unwrap_or_default(),
                "addedAt": parse_ts_ms(r.try_get::<Option<String>, _>("createdAt").ok().flatten()),
                "updatedAt": parse_ts_ms(r.try_get::<Option<String>, _>("updatedAt").ok().flatten())
            })
        }))
    }

    pub async fn update_author_description(
        &self,
        author_id: &str,
        name: Option<&str>,
        description: Option<&str>,
    ) -> AppResult<Option<Value>> {
        let clean_desc = sanitize_description(description);
        let now = Utc::now().to_rfc3339();
        if let Some(n) = name {
            sqlx::query("UPDATE authors SET name = ?, description = ?, updatedAt = ? WHERE id = ?")
                .bind(n)
                .bind(&clean_desc)
                .bind(&now)
                .bind(author_id)
                .execute(self.write_pool())
                .await
                .map_err(|e| AppError::Database(e.to_string()))?;
        } else {
            sqlx::query("UPDATE authors SET description = ?, updatedAt = ? WHERE id = ?")
                .bind(&clean_desc)
                .bind(&now)
                .bind(author_id)
                .execute(self.write_pool())
                .await
                .map_err(|e| AppError::Database(e.to_string()))?;
        }
        self.get_author_by_id(author_id).await
    }

    pub async fn get_user_media_progress(&self, user_id: &str) -> AppResult<Vec<Value>> {
        let rows = sqlx::query("SELECT * FROM mediaProgresses WHERE userId = ?")
            .bind(user_id)
            .fetch_all(self.read_pool())
            .await
            .map_err(|e| AppError::Database(e.to_string()))?;

        Ok(rows
            .into_iter()
            .map(|r| {
                let dur: f64 = r.try_get("duration").unwrap_or(0.0);
                let cur: f64 = r.try_get("currentTime").unwrap_or(0.0);
                let progress = if dur > 0.0 {
                    (cur / dur).clamp(0.0, 1.0)
                } else {
                    0.0
                };
                json!({
                    "id": r.try_get::<String, _>("id").unwrap_or_default(),
                    "libraryItemId": r.try_get::<String, _>("mediaItemId").unwrap_or_default(),
                    "duration": dur,
                    "progress": progress,
                    "currentTime": cur,
                    "isFinished": r.try_get::<i64, _>("isFinished").unwrap_or(0) != 0,
                    "hideFromContinueListening": r.try_get::<i64, _>("hideFromContinueListening").unwrap_or(0) != 0,
                    "ebookLocation": r.try_get::<Option<String>, _>("ebookLocation").ok().flatten(),
                    "ebookProgress": r.try_get::<f64, _>("ebookProgress").unwrap_or(0.0),
                    "lastUpdate": parse_ts_ms(r.try_get::<Option<String>, _>("updatedAt").ok().flatten())
                })
            })
            .collect())
    }

    pub async fn upsert_media_progress(
        &self,
        user_id: &str,
        media_item_id: &str,
        duration: f64,
        current_time: f64,
        is_finished: bool,
    ) -> AppResult<()> {
        let now = Utc::now().to_rfc3339();
        let existing_id: Option<String> = sqlx::query_scalar(
            "SELECT id FROM mediaProgresses WHERE userId = ? AND mediaItemId = ? LIMIT 1",
        )
        .bind(user_id)
        .bind(media_item_id)
        .fetch_optional(self.read_pool())
        .await
        .map_err(|e| AppError::Database(e.to_string()))?;

        if let Some(id) = existing_id {
            sqlx::query(
                "UPDATE mediaProgresses SET duration = ?, currentTime = ?, isFinished = ?, updatedAt = ? WHERE id = ?",
            )
            .bind(duration)
            .bind(current_time)
            .bind(if is_finished { 1 } else { 0 })
            .bind(&now)
            .bind(&id)
            .execute(self.write_pool())
            .await
            .map_err(|e| AppError::Database(e.to_string()))?;
        } else {
            let id = Uuid::new_v4().to_string();
            sqlx::query(
                r#"INSERT INTO mediaProgresses (id, userId, mediaItemId, mediaItemType, duration, currentTime, isFinished, hideFromContinueListening, ebookProgress, createdAt, updatedAt)
                   VALUES (?, ?, ?, 'book', ?, ?, ?, 0, 0, ?, ?)"#,
            )
            .bind(&id)
            .bind(user_id)
            .bind(media_item_id)
            .bind(duration)
            .bind(current_time)
            .bind(if is_finished { 1 } else { 0 })
            .bind(&now)
            .bind(&now)
            .execute(self.write_pool())
            .await
            .map_err(|e| AppError::Database(e.to_string()))?;
        }
        Ok(())
    }

    pub async fn list_active_sessions_for_user(&self, user_id: &str) -> AppResult<Vec<Value>> {
        let rows = sqlx::query(
            "SELECT id, ipAddress, userAgent, createdAt, updatedAt FROM sessions WHERE userId = ? AND expiresAt > ? ORDER BY updatedAt DESC",
        )
        .bind(user_id)
        .bind(Utc::now().to_rfc3339())
        .fetch_all(self.read_pool())
        .await
        .map_err(|e| AppError::Database(e.to_string()))?;

        Ok(rows
            .into_iter()
            .map(|r| {
                json!({
                    "id": r.try_get::<String, _>("id").unwrap_or_default(),
                    "ipAddress": r.try_get::<Option<String>, _>("ipAddress").ok().flatten(),
                    "userAgent": r.try_get::<Option<String>, _>("userAgent").ok().flatten(),
                    "createdAt": parse_ts_ms(r.try_get::<Option<String>, _>("createdAt").ok().flatten()),
                    "updatedAt": parse_ts_ms(r.try_get::<Option<String>, _>("updatedAt").ok().flatten())
                })
            })
            .collect())
    }

    /// Batch-get library items while enforcing per-item RBAC (returns 403 if ANY item is forbidden).
    pub async fn batch_get_items_for_user(
        &self,
        user: &User,
        item_ids: &[String],
    ) -> AppResult<Vec<Value>> {
        let mut results = Vec::with_capacity(item_ids.len());
        for id in item_ids {
            let Some((lib_id, explicit, tags)) = self.get_library_item_access_info(id).await?
            else {
                continue;
            };
            if !user.can_access_library_item(&AccessCheckItem {
                library_id: &lib_id,
                explicit,
                tags: &tags,
            }) {
                return Err(AppError::Forbidden(
                    "Forbidden: one or more items are restricted".to_string(),
                ));
            }
            if let Some(item) = self.get_item_expanded_by_id(id).await? {
                results.push(item);
            }
        }
        Ok(results)
    }
}
