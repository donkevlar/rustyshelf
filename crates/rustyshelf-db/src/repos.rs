use crate::Database;
use chrono::{DateTime, Utc};
use rand::RngCore;
use rustyshelf_core::models::{
    compute_has_epub3, BrandingResponse, LibraryDto, LibraryFolderDto, ServerRating, User,
    UserPermissions, UserType,
};
use rustyshelf_core::{AppError, AppResult};
use serde_json::{json, Value};
use sqlx::Row;
use uuid::Uuid;

fn parse_json_col(raw: Option<String>, fallback: Value) -> Value {
    raw.and_then(|s| serde_json::from_str::<Value>(&s).ok())
        .unwrap_or(fallback)
}

fn parse_timestamp_ms(raw: Option<String>) -> i64 {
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

fn row_to_user(row: &sqlx::sqlite::SqliteRow) -> User {
    let perms_val = parse_json_col(row.try_get("permissions").ok(), json!({}));
    let permissions: UserPermissions = serde_json::from_value(perms_val).unwrap_or_default();
    let bookmarks_val = parse_json_col(row.try_get("bookmarks").ok(), json!([]));
    let bookmarks = bookmarks_val.as_array().cloned().unwrap_or_default();
    let extra_data = parse_json_col(row.try_get("extraData").ok(), json!({}));
    let user_type_str: String = row.try_get("type").unwrap_or_else(|_| "user".to_string());

    User {
        id: row.try_get("id").unwrap_or_default(),
        username: row.try_get("username").unwrap_or_default(),
        email: row.try_get("email").ok().flatten(),
        pash: row.try_get("pash").ok().flatten(),
        user_type: UserType::parse_lossy(&user_type_str),
        token: row.try_get("token").ok().flatten(),
        is_active: row.try_get::<i64, _>("isActive").unwrap_or(1) != 0,
        is_locked: row.try_get::<i64, _>("isLocked").unwrap_or(0) != 0,
        last_seen: row
            .try_get::<Option<String>, _>("lastSeen")
            .ok()
            .flatten()
            .map(|s| parse_timestamp_ms(Some(s))),
        created_at: parse_timestamp_ms(
            row.try_get::<Option<String>, _>("createdAt").ok().flatten(),
        ),
        permissions,
        bookmarks,
        extra_data,
    }
}

impl Database {
    // ========================
    // Settings & Secrets
    // ========================

    pub async fn get_setting_json(&self, key: &str) -> AppResult<Option<Value>> {
        let raw: Option<String> = sqlx::query_scalar("SELECT value FROM settings WHERE key = ?")
            .bind(key)
            .fetch_optional(self.read_pool())
            .await
            .map_err(|e| AppError::Database(e.to_string()))?;
        Ok(raw.and_then(|s| serde_json::from_str(&s).ok()))
    }

    pub async fn set_setting_json(&self, key: &str, value: &Value) -> AppResult<()> {
        let serialized =
            serde_json::to_string(value).map_err(|e| AppError::Internal(e.to_string()))?;
        let now = Utc::now().to_rfc3339();
        sqlx::query(
            r#"INSERT INTO settings (key, value, createdAt, updatedAt)
               VALUES (?, ?, ?, ?)
               ON CONFLICT(key) DO UPDATE SET value = excluded.value, updatedAt = excluded.updatedAt"#,
        )
        .bind(key)
        .bind(serialized)
        .bind(&now)
        .bind(&now)
        .execute(self.write_pool())
        .await
        .map_err(|e| AppError::Database(e.to_string()))?;
        Ok(())
    }

    /// Retrieve persisted JWT signing secret or generate & store a cryptographically random 64-byte hex key.
    pub async fn get_or_init_jwt_secret(&self) -> AppResult<String> {
        if let Some(val) = self.get_setting_json("server-settings").await? {
            if let Some(secret) = val
                .get("tokenSecret")
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
            {
                return Ok(secret.to_string());
            }
        }

        let mut bytes = [0u8; 32];
        rand::thread_rng().fill_bytes(&mut bytes);
        let secret = hex::encode(bytes);

        let mut current = self
            .get_setting_json("server-settings")
            .await?
            .unwrap_or_else(|| json!({}));
        if let Some(obj) = current.as_object_mut() {
            obj.insert("tokenSecret".to_string(), Value::String(secret.clone()));
        }
        self.set_setting_json("server-settings", &current).await?;
        Ok(secret)
    }

    pub async fn get_branding(&self) -> AppResult<BrandingResponse> {
        let mut b = BrandingResponse::default();
        if let Some(val) = self.get_setting_json("server-settings").await? {
            if let Some(t) = val.get("brandingTitle").and_then(|v| v.as_str()) {
                if !t.trim().is_empty() {
                    b.title = t.to_string();
                }
            }
            if let Some(s) = val.get("brandingSubtitle").and_then(|v| v.as_str()) {
                b.subtitle = s.to_string();
            }
            b.logo_url = val
                .get("brandingLogoUrl")
                .and_then(|v| v.as_str())
                .map(String::from);
            if let Some(c) = val.get("brandingColorScheme").and_then(|v| v.as_str()) {
                b.color_scheme = c.to_string();
            }
            b.custom_colors = val.get("brandingCustomColors").cloned();
        }
        Ok(b)
    }

    // ========================
    // Users & Personal Ratings
    // ========================

    pub async fn count_users(&self) -> AppResult<i64> {
        sqlx::query_scalar("SELECT COUNT(*) FROM users")
            .fetch_one(self.read_pool())
            .await
            .map_err(|e| AppError::Database(e.to_string()))
    }

    pub async fn list_users(&self) -> AppResult<Vec<User>> {
        let rows = sqlx::query("SELECT * FROM users ORDER BY createdAt ASC")
            .fetch_all(self.read_pool())
            .await
            .map_err(|e| AppError::Database(e.to_string()))?;
        Ok(rows.iter().map(row_to_user).collect())
    }

    pub async fn find_user_by_id(&self, id: &str) -> AppResult<Option<User>> {
        let row = sqlx::query("SELECT * FROM users WHERE id = ?")
            .bind(id)
            .fetch_optional(self.read_pool())
            .await
            .map_err(|e| AppError::Database(e.to_string()))?;
        Ok(row.as_ref().map(row_to_user))
    }

    pub async fn find_user_by_username(&self, username: &str) -> AppResult<Option<User>> {
        let row = sqlx::query("SELECT * FROM users WHERE LOWER(username) = LOWER(?)")
            .bind(username)
            .fetch_optional(self.read_pool())
            .await
            .map_err(|e| AppError::Database(e.to_string()))?;
        Ok(row.as_ref().map(row_to_user))
    }

    pub async fn create_user(
        &self,
        username: &str,
        email: Option<&str>,
        pash: &str,
        user_type: &str,
    ) -> AppResult<User> {
        let id = Uuid::new_v4().to_string();
        let now = Utc::now().to_rfc3339();
        let perms = if user_type == "root" || user_type == "admin" {
            UserPermissions {
                download: true,
                update: true,
                delete: true,
                upload: true,
                access_all_libraries: true,
                access_all_tags: true,
                access_explicit_content: true,
                selected_tags_not_accessible: false,
                epub3_read_along: true,
                libraries_accessible: vec![],
                item_tags_selected: vec![],
            }
        } else {
            UserPermissions::default()
        };
        let perms_str = serde_json::to_string(&perms).unwrap_or_else(|_| "{}".to_string());

        sqlx::query(
            r#"INSERT INTO users (id, username, email, pash, type, isActive, isLocked, permissions, bookmarks, extraData, createdAt, updatedAt)
               VALUES (?, ?, ?, ?, ?, 1, 0, ?, '[]', '{}', ?, ?)"#,
        )
        .bind(&id)
        .bind(username)
        .bind(email)
        .bind(pash)
        .bind(user_type)
        .bind(&perms_str)
        .bind(&now)
        .bind(&now)
        .execute(self.write_pool())
        .await
        .map_err(|e| AppError::Database(e.to_string()))?;

        self.find_user_by_id(&id)
            .await?
            .ok_or_else(|| AppError::Internal("Created user not found".to_string()))
    }

    pub async fn update_user_password(&self, user_id: &str, new_pash: &str) -> AppResult<()> {
        let now = Utc::now().to_rfc3339();
        sqlx::query("UPDATE users SET pash = ?, updatedAt = ? WHERE id = ?")
            .bind(new_pash)
            .bind(&now)
            .bind(user_id)
            .execute(self.write_pool())
            .await
            .map_err(|e| AppError::Database(e.to_string()))?;
        Ok(())
    }

    /// Set or clear a user's personal 1..=5 rating in `users.extraData.bookRatings`
    /// and recompute `libraryItems.extraData.serverRating` across all users.
    pub async fn set_user_book_rating(
        &self,
        user_id: &str,
        library_item_id: &str,
        rating: Option<u8>,
    ) -> AppResult<(User, Option<ServerRating>)> {
        let mut user = self
            .find_user_by_id(user_id)
            .await?
            .ok_or_else(|| AppError::NotFound("User not found".to_string()))?;

        let mut extra = if user.extra_data.is_object() {
            user.extra_data.clone()
        } else {
            json!({})
        };
        let ratings = extra
            .as_object_mut()
            .unwrap()
            .entry("bookRatings")
            .or_insert_with(|| json!({}));
        if !ratings.is_object() {
            *ratings = json!({});
        }
        let ratings_map = ratings.as_object_mut().unwrap();
        match rating {
            Some(r) if (1..=5).contains(&r) => {
                ratings_map.insert(library_item_id.to_string(), json!(r));
            }
            _ => {
                ratings_map.remove(library_item_id);
            }
        }

        let now = Utc::now().to_rfc3339();
        let extra_str = serde_json::to_string(&extra).unwrap_or_else(|_| "{}".to_string());
        sqlx::query("UPDATE users SET extraData = ?, updatedAt = ? WHERE id = ?")
            .bind(&extra_str)
            .bind(&now)
            .bind(user_id)
            .execute(self.write_pool())
            .await
            .map_err(|e| AppError::Database(e.to_string()))?;
        user.extra_data = extra;

        let server_rating = self.recalculate_server_rating(library_item_id).await?;
        Ok((user, server_rating))
    }

    pub async fn recalculate_server_rating(
        &self,
        library_item_id: &str,
    ) -> AppResult<Option<ServerRating>> {
        let rows = sqlx::query("SELECT extraData FROM users")
            .fetch_all(self.read_pool())
            .await
            .map_err(|e| AppError::Database(e.to_string()))?;

        let mut sum: u64 = 0;
        let mut count: u64 = 0;
        for row in rows {
            let extra = parse_json_col(row.try_get("extraData").ok(), json!({}));
            if let Some(val) = extra
                .get("bookRatings")
                .and_then(|v| v.get(library_item_id))
                .and_then(|v| v.as_u64())
            {
                if (1..=5).contains(&val) {
                    sum += val;
                    count += 1;
                }
            }
        }

        let item_extra_raw: Option<String> =
            sqlx::query_scalar("SELECT extraData FROM libraryItems WHERE id = ?")
                .bind(library_item_id)
                .fetch_optional(self.read_pool())
                .await
                .map_err(|e| AppError::Database(e.to_string()))?
                .flatten();

        let mut item_extra = parse_json_col(item_extra_raw, json!({}));
        if !item_extra.is_object() {
            item_extra = json!({});
        }
        let server_rating = if count > 0 {
            let avg = ((sum as f64 / count as f64) * 100.0).round() / 100.0;
            let sr = ServerRating {
                average_rating: avg,
                num_ratings: count,
            };
            item_extra.as_object_mut().unwrap().insert(
                "serverRating".to_string(),
                serde_json::to_value(&sr).unwrap(),
            );
            Some(sr)
        } else {
            item_extra.as_object_mut().unwrap().remove("serverRating");
            None
        };

        let now = Utc::now().to_rfc3339();
        let extra_str = serde_json::to_string(&item_extra).unwrap_or_else(|_| "{}".to_string());
        sqlx::query("UPDATE libraryItems SET extraData = ?, updatedAt = ? WHERE id = ?")
            .bind(&extra_str)
            .bind(&now)
            .bind(library_item_id)
            .execute(self.write_pool())
            .await
            .map_err(|e| AppError::Database(e.to_string()))?;

        Ok(server_rating)
    }

    // ========================
    // Sessions & API Keys
    // ========================

    pub async fn create_auth_session(
        &self,
        user_id: &str,
        refresh_token: &str,
        ip_address: Option<&str>,
        user_agent: Option<&str>,
        expires_at: DateTime<Utc>,
    ) -> AppResult<String> {
        let id = Uuid::new_v4().to_string();
        let now = Utc::now().to_rfc3339();
        sqlx::query(
            r#"INSERT INTO sessions (id, userId, refreshToken, ipAddress, userAgent, expiresAt, createdAt, updatedAt)
               VALUES (?, ?, ?, ?, ?, ?, ?, ?)"#,
        )
        .bind(&id)
        .bind(user_id)
        .bind(refresh_token)
        .bind(ip_address)
        .bind(user_agent)
        .bind(expires_at.to_rfc3339())
        .bind(&now)
        .bind(&now)
        .execute(self.write_pool())
        .await
        .map_err(|e| AppError::Database(e.to_string()))?;
        Ok(id)
    }

    pub async fn find_session_by_refresh_token(
        &self,
        refresh_token: &str,
    ) -> AppResult<Option<(String, String, String)>> {
        let row = sqlx::query(
            "SELECT id, userId, expiresAt FROM sessions WHERE refreshToken = ? LIMIT 1",
        )
        .bind(refresh_token)
        .fetch_optional(self.read_pool())
        .await
        .map_err(|e| AppError::Database(e.to_string()))?;

        Ok(row.map(|r| {
            (
                r.try_get("id").unwrap_or_default(),
                r.try_get("userId").unwrap_or_default(),
                r.try_get("expiresAt").unwrap_or_default(),
            )
        }))
    }

    pub async fn rotate_session_refresh_token(
        &self,
        session_id: &str,
        old_token: &str,
        new_token: &str,
        new_expires_at: DateTime<Utc>,
    ) -> AppResult<()> {
        let now = Utc::now().to_rfc3339();
        sqlx::query(
            "UPDATE sessions SET lastRefreshToken = ?, refreshToken = ?, expiresAt = ?, updatedAt = ? WHERE id = ?",
        )
        .bind(old_token)
        .bind(new_token)
        .bind(new_expires_at.to_rfc3339())
        .bind(&now)
        .bind(session_id)
        .execute(self.write_pool())
        .await
        .map_err(|e| AppError::Database(e.to_string()))?;
        Ok(())
    }

    pub async fn delete_session_for_user(&self, session_id: &str, user_id: &str) -> AppResult<u64> {
        let res = sqlx::query("DELETE FROM sessions WHERE id = ? AND userId = ?")
            .bind(session_id)
            .bind(user_id)
            .execute(self.write_pool())
            .await
            .map_err(|e| AppError::Database(e.to_string()))?;
        Ok(res.rows_affected())
    }

    pub async fn delete_other_sessions_for_user(
        &self,
        user_id: &str,
        keep_session_id: Option<&str>,
    ) -> AppResult<u64> {
        let res = if let Some(keep_id) = keep_session_id {
            sqlx::query("DELETE FROM sessions WHERE userId = ? AND id != ?")
                .bind(user_id)
                .bind(keep_id)
                .execute(self.write_pool())
                .await
        } else {
            sqlx::query("DELETE FROM sessions WHERE userId = ?")
                .bind(user_id)
                .execute(self.write_pool())
                .await
        }
        .map_err(|e| AppError::Database(e.to_string()))?;
        Ok(res.rows_affected())
    }

    pub async fn find_user_by_api_key(&self, api_key: &str) -> AppResult<Option<User>> {
        let row = sqlx::query(
            r#"SELECT u.* FROM apiKeys k
               INNER JOIN users u ON u.id = k.userId
               WHERE k.apiKey = ? AND k.isActive = 1 AND u.isActive = 1 AND u.isLocked = 0
                 AND (k.expiresAt IS NULL OR k.expiresAt > ?)
               LIMIT 1"#,
        )
        .bind(api_key)
        .bind(Utc::now().to_rfc3339())
        .fetch_optional(self.read_pool())
        .await
        .map_err(|e| AppError::Database(e.to_string()))?;
        Ok(row.as_ref().map(row_to_user))
    }

    // ========================
    // Libraries & Items
    // ========================

    pub async fn list_libraries(&self) -> AppResult<Vec<LibraryDto>> {
        let lib_rows = sqlx::query("SELECT * FROM libraries ORDER BY displayOrder ASC")
            .fetch_all(self.read_pool())
            .await
            .map_err(|e| AppError::Database(e.to_string()))?;

        let folder_rows = sqlx::query("SELECT * FROM libraryFolders")
            .fetch_all(self.read_pool())
            .await
            .map_err(|e| AppError::Database(e.to_string()))?;

        let mut folders_by_lib: std::collections::HashMap<String, Vec<LibraryFolderDto>> =
            std::collections::HashMap::new();
        for fr in folder_rows {
            let lib_id: String = fr.try_get("libraryId").unwrap_or_default();
            folders_by_lib
                .entry(lib_id.clone())
                .or_default()
                .push(LibraryFolderDto {
                    id: fr.try_get("id").unwrap_or_default(),
                    full_path: fr.try_get("path").unwrap_or_default(),
                    library_id: lib_id,
                    added_at: parse_timestamp_ms(
                        fr.try_get::<Option<String>, _>("createdAt").ok().flatten(),
                    ),
                });
        }

        let mut libs = Vec::with_capacity(lib_rows.len());
        for lr in lib_rows {
            let id: String = lr.try_get("id").unwrap_or_default();
            libs.push(LibraryDto {
                folders: folders_by_lib.remove(&id).unwrap_or_default(),
                id,
                name: lr.try_get("name").unwrap_or_default(),
                display_order: lr.try_get("displayOrder").unwrap_or(1),
                icon: lr
                    .try_get("icon")
                    .unwrap_or_else(|_| "audiobookshelf".to_string()),
                media_type: lr
                    .try_get("mediaType")
                    .unwrap_or_else(|_| "book".to_string()),
                provider: lr
                    .try_get("provider")
                    .unwrap_or_else(|_| "google".to_string()),
                settings: parse_json_col(lr.try_get("settings").ok(), json!({})),
                created_at: parse_timestamp_ms(
                    lr.try_get::<Option<String>, _>("createdAt").ok().flatten(),
                ),
                last_update: parse_timestamp_ms(
                    lr.try_get::<Option<String>, _>("updatedAt").ok().flatten(),
                ),
            });
        }
        Ok(libs)
    }

    pub async fn find_library_by_id(&self, id: &str) -> AppResult<Option<LibraryDto>> {
        let libs = self.list_libraries().await?;
        Ok(libs.into_iter().find(|l| l.id == id))
    }

    pub async fn create_library(
        &self,
        name: &str,
        media_type: &str,
        provider: &str,
    ) -> AppResult<LibraryDto> {
        let id = Uuid::new_v4().to_string();
        let now = Utc::now().to_rfc3339();
        let settings = json!({
            "coverAspectRatio": 1,
            "disableWatcher": false,
            "epub3Folders": [],
            "epub3AutoMatchExistingBooks": true,
            "homeShelves": null,
            "allowUserHomeShelves": true
        });
        sqlx::query(
            r#"INSERT INTO libraries (id, name, displayOrder, icon, mediaType, provider, settings, extraData, createdAt, updatedAt)
               VALUES (?, ?, 1, 'audiobookshelf', ?, ?, ?, '{}', ?, ?)"#,
        )
        .bind(&id)
        .bind(name)
        .bind(media_type)
        .bind(provider)
        .bind(serde_json::to_string(&settings).unwrap())
        .bind(&now)
        .bind(&now)
        .execute(self.write_pool())
        .await
        .map_err(|e| AppError::Database(e.to_string()))?;

        self.find_library_by_id(&id)
            .await?
            .ok_or_else(|| AppError::Internal("Created library not found".to_string()))
    }

    /// Paginated library book items returning Audiobookshelf-compatible minified JSON.
    pub async fn get_library_book_items_paginated(
        &self,
        library_id: &str,
        limit: i64,
        offset: i64,
    ) -> AppResult<(Vec<Value>, i64)> {
        let total: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM libraryItems WHERE libraryId = ? AND mediaType = 'book'",
        )
        .bind(library_id)
        .fetch_one(self.read_pool())
        .await
        .map_err(|e| AppError::Database(e.to_string()))?;

        let rows = sqlx::query(
            r#"SELECT li.id, li.ino, li.libraryId, li.libraryFolderId, li.path, li.relPath,
                      li.isFile, li.size, li.isMissing, li.isInvalid, li.mediaType,
                      li.extraData, li.createdAt, li.updatedAt,
                      li.authorNamesFirstLast, li.authorNamesLastFirst,
                      b.id AS bookId, b.title, b.titleIgnorePrefix, b.subtitle,
                      b.publishedYear, b.publisher, b.description, b.isbn, b.asin,
                      b.language, b.explicit, b.abridged, b.coverPath, b.duration,
                      b.narrators, b.tags, b.genres, b.ebookFile,
                      CASE WHEN COALESCE(json_valid(b.audioFiles), 0) = 1 THEN json_array_length(b.audioFiles) ELSE 0 END AS numTracks,
                      CASE WHEN COALESCE(json_valid(b.chapters), 0) = 1 THEN json_array_length(b.chapters) ELSE 0 END AS numChapters,
                      CASE WHEN COALESCE(json_valid(li.libraryFiles), 0) = 1 THEN json_array_length(li.libraryFiles) ELSE 0 END AS numFiles
               FROM libraryItems li
               INNER JOIN books b ON b.id = li.mediaId
               WHERE li.libraryId = ? AND li.mediaType = 'book'
               ORDER BY COALESCE(b.titleIgnorePrefix, b.title) COLLATE NOCASE ASC
               LIMIT ? OFFSET ?"#,
        )
        .bind(library_id)
        .bind(limit)
        .bind(offset)
        .fetch_all(self.read_pool())
        .await
        .map_err(|e| AppError::Database(e.to_string()))?;

        let mut items = Vec::with_capacity(rows.len());
        for r in rows {
            let extra = parse_json_col(r.try_get("extraData").ok(), json!({}));
            let ebook_file_raw: Option<String> = r.try_get("ebookFile").ok().flatten();
            let ebook_file = ebook_file_raw
                .and_then(|s| serde_json::from_str::<Value>(&s).ok())
                .filter(|v| !v.is_null());
            let has_epub3 = compute_has_epub3(&extra, ebook_file.as_ref());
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

            let narrators = parse_json_col(r.try_get("narrators").ok(), json!([]));
            let narrator_name = narrators
                .as_array()
                .map(|arr| {
                    arr.iter()
                        .filter_map(|v| v.as_str())
                        .collect::<Vec<_>>()
                        .join(", ")
                })
                .unwrap_or_default();

            let is_standalone = extra
                .get("isEpub3Standalone")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            let duration: f64 = if is_standalone {
                0.0
            } else {
                r.try_get("duration").unwrap_or(0.0)
            };

            items.push(json!({
                "id": r.try_get::<String, _>("id").unwrap_or_default(),
                "ino": r.try_get::<Option<String>, _>("ino").ok().flatten().unwrap_or_default(),
                "libraryId": r.try_get::<String, _>("libraryId").unwrap_or_default(),
                "folderId": folder_id,
                "path": r.try_get::<Option<String>, _>("path").ok().flatten().unwrap_or_default(),
                "relPath": r.try_get::<Option<String>, _>("relPath").ok().flatten().unwrap_or_default(),
                "isFile": r.try_get::<i64, _>("isFile").unwrap_or(0) != 0,
                "addedAt": parse_timestamp_ms(r.try_get::<Option<String>, _>("createdAt").ok().flatten()),
                "updatedAt": parse_timestamp_ms(r.try_get::<Option<String>, _>("updatedAt").ok().flatten()),
                "isMissing": r.try_get::<i64, _>("isMissing").unwrap_or(0) != 0,
                "isInvalid": r.try_get::<i64, _>("isInvalid").unwrap_or(0) != 0,
                "mediaType": "book",
                "numFiles": r.try_get::<i64, _>("numFiles").unwrap_or(0),
                "size": r.try_get::<i64, _>("size").unwrap_or(0),
                "hasEpub3": has_epub3,
                "audibleRating": extra.get("audibleRating").cloned().unwrap_or(Value::Null),
                "serverRating": extra.get("serverRating").cloned().unwrap_or(Value::Null),
                "media": {
                    "id": r.try_get::<String, _>("bookId").unwrap_or_default(),
                    "metadata": {
                        "title": r.try_get::<Option<String>, _>("title").ok().flatten(),
                        "titleIgnorePrefix": r.try_get::<Option<String>, _>("titleIgnorePrefix").ok().flatten(),
                        "subtitle": r.try_get::<Option<String>, _>("subtitle").ok().flatten(),
                        "authorName": r.try_get::<Option<String>, _>("authorNamesFirstLast").ok().flatten().unwrap_or_default(),
                        "authorNameLF": r.try_get::<Option<String>, _>("authorNamesLastFirst").ok().flatten().unwrap_or_default(),
                        "narratorName": narrator_name,
                        "genres": parse_json_col(r.try_get("genres").ok(), json!([])),
                        "publishedYear": r.try_get::<Option<String>, _>("publishedYear").ok().flatten(),
                        "publisher": r.try_get::<Option<String>, _>("publisher").ok().flatten(),
                        "description": r.try_get::<Option<String>, _>("description").ok().flatten(),
                        "isbn": r.try_get::<Option<String>, _>("isbn").ok().flatten(),
                        "asin": r.try_get::<Option<String>, _>("asin").ok().flatten(),
                        "language": r.try_get::<Option<String>, _>("language").ok().flatten(),
                        "explicit": r.try_get::<i64, _>("explicit").unwrap_or(0) != 0,
                        "abridged": r.try_get::<i64, _>("abridged").unwrap_or(0) != 0
                    },
                    "coverPath": r.try_get::<Option<String>, _>("coverPath").ok().flatten(),
                    "tags": parse_json_col(r.try_get("tags").ok(), json!([])),
                    "numTracks": r.try_get::<i64, _>("numTracks").unwrap_or(0),
                    "numAudioFiles": r.try_get::<i64, _>("numTracks").unwrap_or(0),
                    "numChapters": r.try_get::<i64, _>("numChapters").unwrap_or(0),
                    "duration": duration,
                    "size": r.try_get::<i64, _>("size").unwrap_or(0),
                    "ebookFormat": ebook_file.as_ref().and_then(|e| e.get("ebookFormat")).and_then(|v| v.as_str())
                }
            }));
        }

        Ok((items, total))
    }

    pub async fn get_library_item_access_info(
        &self,
        item_id: &str,
    ) -> AppResult<Option<(String, bool, Vec<String>)>> {
        let row = sqlx::query(
            r#"SELECT li.libraryId, COALESCE(b.explicit, p.explicit, 0) AS explicit,
                      COALESCE(b.tags, p.tags, '[]') AS tags
               FROM libraryItems li
               LEFT JOIN books b ON li.mediaType = 'book' AND b.id = li.mediaId
               LEFT JOIN podcasts p ON li.mediaType = 'podcast' AND p.id = li.mediaId
               WHERE li.id = ?"#,
        )
        .bind(item_id)
        .fetch_optional(self.read_pool())
        .await
        .map_err(|e| AppError::Database(e.to_string()))?;

        Ok(row.map(|r| {
            let lib_id: String = r.try_get("libraryId").unwrap_or_default();
            let explicit = r.try_get::<i64, _>("explicit").unwrap_or(0) != 0;
            let tags_val = parse_json_col(r.try_get("tags").ok(), json!([]));
            let tags = tags_val
                .as_array()
                .map(|arr| {
                    arr.iter()
                        .filter_map(|v| v.as_str().map(String::from))
                        .collect()
                })
                .unwrap_or_default();
            (lib_id, explicit, tags)
        }))
    }

    pub async fn get_library_authors_paginated(
        &self,
        library_id: &str,
        limit: i64,
        offset: i64,
    ) -> AppResult<(Vec<Value>, i64)> {
        let total: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM authors WHERE libraryId = ?")
            .bind(library_id)
            .fetch_one(self.read_pool())
            .await
            .map_err(|e| AppError::Database(e.to_string()))?;

        let rows = sqlx::query(
            r#"SELECT a.id, a.asin, a.name, a.lastFirst, a.description, a.imagePath, a.libraryId,
                      a.createdAt, a.updatedAt,
                      (SELECT COUNT(*) FROM bookAuthors ba WHERE ba.authorId = a.id) AS numBooks
               FROM (
                   SELECT id, asin, name, lastFirst, description, imagePath, libraryId, createdAt, updatedAt
                   FROM authors
                   WHERE libraryId = ?
                   ORDER BY name COLLATE NOCASE ASC
                   LIMIT ? OFFSET ?
               ) a"#,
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
                    "asin": r.try_get::<Option<String>, _>("asin").ok().flatten(),
                    "name": r.try_get::<String, _>("name").unwrap_or_default(),
                    "lastFirst": r.try_get::<Option<String>, _>("lastFirst").ok().flatten(),
                    "description": r.try_get::<Option<String>, _>("description").ok().flatten(),
                    "imagePath": r.try_get::<Option<String>, _>("imagePath").ok().flatten(),
                    "libraryId": r.try_get::<String, _>("libraryId").unwrap_or_default(),
                    "addedAt": parse_timestamp_ms(r.try_get::<Option<String>, _>("createdAt").ok().flatten()),
                    "updatedAt": parse_timestamp_ms(r.try_get::<Option<String>, _>("updatedAt").ok().flatten()),
                    "numBooks": r.try_get::<i64, _>("numBooks").unwrap_or(0)
                })
            })
            .collect();

        Ok((results, total))
    }

    pub async fn get_library_narrators(&self, library_id: &str) -> AppResult<Vec<Value>> {
        let rows = sqlx::query(
            r#"SELECT TRIM(j.value) AS name, COUNT(DISTINCT b.id) AS numBooks
               FROM libraryItems li
               INNER JOIN books b ON b.id = li.mediaId
               JOIN json_each(b.narrators) j
               WHERE li.libraryId = ? AND li.mediaType = 'book'
                 AND COALESCE(json_valid(b.narrators), 0) = 1
                 AND TRIM(j.value) != ''
               GROUP BY TRIM(j.value) COLLATE NOCASE
               ORDER BY name COLLATE NOCASE ASC"#,
        )
        .bind(library_id)
        .fetch_all(self.read_pool())
        .await
        .map_err(|e| AppError::Database(e.to_string()))?;

        Ok(rows
            .into_iter()
            .map(|r| {
                let name: String = r.try_get("name").unwrap_or_default();
                json!({
                    "id": name,
                    "name": name,
                    "numBooks": r.try_get::<i64, _>("numBooks").unwrap_or(0)
                })
            })
            .collect())
    }
}
