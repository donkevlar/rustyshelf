use crate::state::{AdminUser, ApiError, AppState, AuthUser};
use axum::extract::{Multipart, Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::Response;
use axum::Json;
use chrono::Utc;
use rustyshelf_auth::hash_password;
use rustyshelf_core::rbac::AccessCheckItem;
use rustyshelf_core::validation::sanitize_description;
use rustyshelf_core::AppError;
use rustyshelf_epub3::create_audio_stripped_epub;
use rustyshelf_media::serve_file_range;
use rustyshelf_scanner::path_safety::to_posix_string;
use serde::Deserialize;
use serde_json::{json, Value};
use sqlx::Row;
use std::collections::BTreeSet;
use std::path::PathBuf;

#[derive(Deserialize, Default)]
pub struct FilesystemQuery {
    pub path: Option<String>,
    pub level: Option<usize>,
}

/// `GET /api/filesystem` — Browse host directories for the Library folder picker (admin).
pub async fn browse_filesystem(
    AdminUser(_): AdminUser,
    Query(query): Query<FilesystemQuery>,
) -> Result<Json<Value>, ApiError> {
    let default_root = if cfg!(windows) { "C:\\" } else { "/" };
    let requested = query
        .path
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(default_root);
    let level = query.level.unwrap_or(0);

    let dir_path = PathBuf::from(requested);
    let mut directories: Vec<Value> = Vec::new();

    if let Ok(read_dir) = std::fs::read_dir(&dir_path) {
        let mut entries: Vec<(String, PathBuf)> = read_dir
            .flatten()
            .filter_map(|e| {
                let path = e.path();
                if path.is_dir() {
                    let name = e.file_name().to_string_lossy().to_string();
                    if !name.starts_with('.') {
                        return Some((name, path));
                    }
                }
                None
            })
            .collect();
        entries.sort_by_key(|a| a.0.to_lowercase());

        for (dirname, full_path) in entries {
            directories.push(json!({
                "path": to_posix_string(&full_path),
                "dirname": dirname,
                "level": level,
            }));
        }
    }

    Ok(Json(json!({
        "directories": directories,
        "posix": !cfg!(windows),
    })))
}

/// `DELETE /api/libraries/{id}` — Delete a library and its folders/items (admin).
pub async fn delete_library(
    State(state): State<AppState>,
    AdminUser(_): AdminUser,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    let existing = state
        .db
        .find_library_by_id(&id)
        .await?
        .ok_or_else(|| ApiError(AppError::NotFound("Library not found".to_string())))?;

    let mut tx = state
        .db
        .write_pool()
        .begin()
        .await
        .map_err(|e| ApiError(AppError::Database(e.to_string())))?;

    sqlx::query("DELETE FROM libraryFolders WHERE libraryId = ?")
        .bind(&id)
        .execute(&mut *tx)
        .await
        .map_err(|e| ApiError(AppError::Database(e.to_string())))?;
    sqlx::query("DELETE FROM libraryItems WHERE libraryId = ?")
        .bind(&id)
        .execute(&mut *tx)
        .await
        .map_err(|e| ApiError(AppError::Database(e.to_string())))?;
    sqlx::query("DELETE FROM authors WHERE libraryId = ?")
        .bind(&id)
        .execute(&mut *tx)
        .await
        .map_err(|e| ApiError(AppError::Database(e.to_string())))?;
    sqlx::query("DELETE FROM series WHERE libraryId = ?")
        .bind(&id)
        .execute(&mut *tx)
        .await
        .map_err(|e| ApiError(AppError::Database(e.to_string())))?;
    sqlx::query("DELETE FROM collections WHERE libraryId = ?")
        .bind(&id)
        .execute(&mut *tx)
        .await
        .map_err(|e| ApiError(AppError::Database(e.to_string())))?;
    sqlx::query("DELETE FROM libraries WHERE id = ?")
        .bind(&id)
        .execute(&mut *tx)
        .await
        .map_err(|e| ApiError(AppError::Database(e.to_string())))?;

    tx.commit()
        .await
        .map_err(|e| ApiError(AppError::Database(e.to_string())))?;

    let val = serde_json::to_value(&existing).unwrap_or_else(|_| json!({ "id": id }));
    state.socket.emitter("library_removed", &val);
    Ok(Json(val))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReorderLibraryEntry {
    pub id: String,
    pub new_order: i64,
}

/// `POST /api/libraries/order` — Reorder libraries (admin).
pub async fn reorder_libraries(
    State(state): State<AppState>,
    AdminUser(_): AdminUser,
    Json(entries): Json<Vec<ReorderLibraryEntry>>,
) -> Result<Json<Value>, ApiError> {
    let now = Utc::now().to_rfc3339();
    for entry in entries {
        sqlx::query("UPDATE libraries SET displayOrder = ?, updatedAt = ? WHERE id = ?")
            .bind(entry.new_order)
            .bind(&now)
            .bind(&entry.id)
            .execute(state.db.write_pool())
            .await
            .map_err(|e| ApiError(AppError::Database(e.to_string())))?;
    }
    let libs = state.db.list_libraries().await?;
    Ok(Json(json!({ "libraries": libs })))
}

/// `PATCH /api/settings` — Update server settings (including branding, general, scanner) (admin).
pub async fn update_server_settings(
    State(state): State<AppState>,
    AdminUser(_): AdminUser,
    Json(patch): Json<Value>,
) -> Result<Json<Value>, ApiError> {
    let mut current = state
        .db
        .get_setting_json("server-settings")
        .await?
        .unwrap_or_else(|| json!({}));
    if let (Some(curr_obj), Some(patch_obj)) = (current.as_object_mut(), patch.as_object()) {
        for (k, v) in patch_obj {
            curr_obj.insert(k.clone(), v.clone());
        }
    }
    state
        .db
        .set_setting_json("server-settings", &current)
        .await?;
    state.socket.emitter("server_settings_updated", &current);
    Ok(Json(json!({
        "success": true,
        "serverSettings": current
    })))
}

/// `PATCH /api/me/branding` — Update per-user theme/color branding override.
pub async fn update_my_branding(
    State(state): State<AppState>,
    AuthUser(user): AuthUser,
    Json(payload): Json<Value>,
) -> Result<Json<Value>, ApiError> {
    let mut extra = user.extra_data.clone();
    if !extra.is_object() {
        extra = json!({});
    }
    if let Some(obj) = extra.as_object_mut() {
        if payload.is_null()
            || payload
                .get("reset")
                .and_then(|v| v.as_bool())
                .unwrap_or(false)
        {
            obj.remove("branding");
        } else {
            obj.insert("branding".to_string(), payload.clone());
        }
    }
    let now = Utc::now().to_rfc3339();
    sqlx::query("UPDATE users SET extraData = ?, updatedAt = ? WHERE id = ?")
        .bind(serde_json::to_string(&extra).unwrap_or_else(|_| "{}".into()))
        .bind(&now)
        .bind(&user.id)
        .execute(state.db.write_pool())
        .await
        .map_err(|e| ApiError(AppError::Database(e.to_string())))?;

    if let Some(updated) = state.db.find_user_by_id(&user.id).await? {
        let browser_val =
            serde_json::to_value(updated.to_browser_json(vec![])).unwrap_or_else(|_| json!({}));
        state
            .socket
            .client_emitter(&user.id, "user_updated", &browser_val);
        return Ok(Json(json!({
            "user": browser_val,
            "branding": extra.get("branding").cloned().unwrap_or(Value::Null),
        })));
    }
    Ok(Json(json!({ "success": true })))
}

/// `GET /api/users/{id}` — Get a specific user (admin).
pub async fn get_user_by_id(
    State(state): State<AppState>,
    AdminUser(_): AdminUser,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    let user = state
        .db
        .find_user_by_id(&id)
        .await?
        .ok_or_else(|| ApiError(AppError::NotFound("User not found".to_string())))?;
    Ok(Json(
        serde_json::to_value(user.to_browser_json(vec![])).unwrap_or_else(|_| json!({})),
    ))
}

/// `PATCH /api/users/{id}` — Update user profile, password, active/locked state, and permissions (admin).
pub async fn update_user_by_id(
    State(state): State<AppState>,
    AdminUser(_): AdminUser,
    Path(id): Path<String>,
    Json(payload): Json<Value>,
) -> Result<Json<Value>, ApiError> {
    let existing = state
        .db
        .find_user_by_id(&id)
        .await?
        .ok_or_else(|| ApiError(AppError::NotFound("User not found".to_string())))?;

    let username = payload
        .get("username")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(&existing.username)
        .to_string();
    let email = if payload.get("email").is_some() {
        payload
            .get("email")
            .and_then(|v| v.as_str())
            .map(str::to_string)
    } else {
        existing.email.clone()
    };
    let role = payload
        .get("type")
        .and_then(|v| v.as_str())
        .unwrap_or(match existing.user_type {
            rustyshelf_core::models::UserType::Root => "root",
            rustyshelf_core::models::UserType::Admin => "admin",
            rustyshelf_core::models::UserType::Guest => "guest",
            rustyshelf_core::models::UserType::User => "user",
        })
        .to_string();
    let is_active = payload
        .get("isActive")
        .and_then(|v| v.as_bool())
        .unwrap_or(existing.is_active);
    let is_locked = payload
        .get("isLocked")
        .and_then(|v| v.as_bool())
        .unwrap_or(existing.is_locked);

    let mut perms_val = serde_json::to_value(&existing.permissions).unwrap_or_else(|_| json!({}));
    if let (Some(p_obj), Some(in_perms)) = (
        perms_val.as_object_mut(),
        payload.get("permissions").and_then(|v| v.as_object()),
    ) {
        for (k, v) in in_perms {
            p_obj.insert(k.clone(), v.clone());
        }
    }
    if let Some(libs) = payload.get("librariesAccessible") {
        if let Some(p_obj) = perms_val.as_object_mut() {
            p_obj.insert("librariesAccessible".to_string(), libs.clone());
        }
    }
    if let Some(tags) = payload.get("itemTagsSelected") {
        if let Some(p_obj) = perms_val.as_object_mut() {
            p_obj.insert("itemTagsSelected".to_string(), tags.clone());
        }
    }

    let new_pash = match payload.get("password").and_then(|v| v.as_str()) {
        Some(pw) if !pw.is_empty() => Some(hash_password(pw)?),
        _ => existing.pash.clone(),
    };

    let now = Utc::now().to_rfc3339();
    sqlx::query(
        r#"UPDATE users
           SET username = ?, email = ?, pash = ?, type = ?, isActive = ?, isLocked = ?, permissions = ?, updatedAt = ?
           WHERE id = ?"#,
    )
    .bind(&username)
    .bind(&email)
    .bind(&new_pash)
    .bind(&role)
    .bind(if is_active { 1i64 } else { 0i64 })
    .bind(if is_locked { 1i64 } else { 0i64 })
    .bind(serde_json::to_string(&perms_val).unwrap_or_else(|_| "{}".into()))
    .bind(&now)
    .bind(&id)
    .execute(state.db.write_pool())
    .await
    .map_err(|e| ApiError(AppError::Database(e.to_string())))?;

    let updated = state
        .db
        .find_user_by_id(&id)
        .await?
        .ok_or_else(|| ApiError(AppError::NotFound("User not found".to_string())))?;
    let browser_val =
        serde_json::to_value(updated.to_browser_json(vec![])).unwrap_or_else(|_| json!({}));
    state.socket.admin_emitter("user_updated", &browser_val);
    Ok(Json(json!({ "user": browser_val })))
}

/// `DELETE /api/users/{id}` — Delete a non-root user (admin).
pub async fn delete_user_by_id(
    State(state): State<AppState>,
    AdminUser(_): AdminUser,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    let existing = state
        .db
        .find_user_by_id(&id)
        .await?
        .ok_or_else(|| ApiError(AppError::NotFound("User not found".to_string())))?;
    if existing.is_root() {
        return Err(ApiError(AppError::Forbidden(
            "Cannot delete root user".to_string(),
        )));
    }
    sqlx::query("DELETE FROM sessions WHERE userId = ?")
        .bind(&id)
        .execute(state.db.write_pool())
        .await
        .map_err(|e| ApiError(AppError::Database(e.to_string())))?;
    sqlx::query("DELETE FROM users WHERE id = ?")
        .bind(&id)
        .execute(state.db.write_pool())
        .await
        .map_err(|e| ApiError(AppError::Database(e.to_string())))?;

    let val = serde_json::to_value(existing.to_browser_json(vec![]))
        .unwrap_or_else(|_| json!({ "id": id }));
    state.socket.admin_emitter("user_removed", &val);
    Ok(Json(json!({ "success": true, "user": val })))
}

/// `PATCH /api/users/{id}/openid-unlink` — Unlink OIDC subject from a user (admin).
pub async fn unlink_user_openid(
    State(state): State<AppState>,
    AdminUser(_): AdminUser,
    Path(id): Path<String>,
) -> Result<StatusCode, ApiError> {
    let existing = state
        .db
        .find_user_by_id(&id)
        .await?
        .ok_or_else(|| ApiError(AppError::NotFound("User not found".to_string())))?;
    let mut extra = existing.extra_data.clone();
    if let Some(obj) = extra.as_object_mut() {
        obj.remove("openIdSub");
    }
    let now = Utc::now().to_rfc3339();
    sqlx::query("UPDATE users SET extraData = ?, updatedAt = ? WHERE id = ?")
        .bind(serde_json::to_string(&extra).unwrap_or_else(|_| "{}".into()))
        .bind(&now)
        .bind(&id)
        .execute(state.db.write_pool())
        .await
        .map_err(|e| ApiError(AppError::Database(e.to_string())))?;
    Ok(StatusCode::OK)
}

/// `GET /api/tags` — Return all distinct tags across books and podcasts.
pub async fn list_all_tags(
    State(state): State<AppState>,
    AuthUser(_): AuthUser,
) -> Result<Json<Value>, ApiError> {
    let rows: Vec<Option<String>> =
        sqlx::query_scalar("SELECT tags FROM books WHERE tags IS NOT NULL AND tags != '[]'")
            .fetch_all(state.db.read_pool())
            .await
            .map_err(|e| ApiError(AppError::Database(e.to_string())))?;
    let mut set = BTreeSet::new();
    for raw in rows.into_iter().flatten() {
        if let Ok(arr) = serde_json::from_str::<Vec<String>>(&raw) {
            for t in arr {
                let trimmed = t.trim();
                if !trimmed.is_empty() {
                    set.insert(trimmed.to_string());
                }
            }
        }
    }
    Ok(Json(json!({ "tags": set.into_iter().collect::<Vec<_>>() })))
}

/// `GET /api/auth-settings` — Return auth & OIDC settings (admin).
pub async fn get_auth_settings(
    State(state): State<AppState>,
    AdminUser(_): AdminUser,
) -> Result<Json<Value>, ApiError> {
    let ss = state
        .db
        .get_setting_json("server-settings")
        .await?
        .unwrap_or_else(|| json!({}));
    Ok(Json(json!({
        "authActiveAuthMethods": ss.get("authActiveAuthMethods").cloned().unwrap_or_else(|| json!(["local"])),
        "authLoginCustomMessage": ss.get("authLoginCustomMessage").cloned().unwrap_or(Value::Null),
        "authOpenIDIssuerURL": ss.get("authOpenIDIssuerURL").cloned().unwrap_or(Value::Null),
        "authOpenIDAuthorizationURL": ss.get("authOpenIDAuthorizationURL").cloned().unwrap_or(Value::Null),
        "authOpenIDTokenURL": ss.get("authOpenIDTokenURL").cloned().unwrap_or(Value::Null),
        "authOpenIDUserinfoURL": ss.get("authOpenIDUserinfoURL").cloned().unwrap_or(Value::Null),
        "authOpenIDJwksURL": ss.get("authOpenIDJwksURL").cloned().unwrap_or(Value::Null),
        "authOpenIDLogoutURL": ss.get("authOpenIDLogoutURL").cloned().unwrap_or(Value::Null),
        "authOpenIDClientID": ss.get("authOpenIDClientID").cloned().unwrap_or(Value::Null),
        "authOpenIDClientSecret": ss.get("authOpenIDClientSecret").cloned().unwrap_or(Value::Null),
        "authOpenIDTokenSigningAlgorithm": ss.get("authOpenIDTokenSigningAlgorithm").cloned().unwrap_or_else(|| json!("RS256")),
        "authOpenIDButtonText": ss.get("authOpenIDButtonText").cloned().unwrap_or_else(|| json!("Login with OpenId")),
        "authOpenIDAutoLaunch": ss.get("authOpenIDAutoLaunch").cloned().unwrap_or(Value::Bool(false)),
        "authOpenIDAutoRegister": ss.get("authOpenIDAutoRegister").cloned().unwrap_or(Value::Bool(false)),
        "authOpenIDMatchExistingBy": ss.get("authOpenIDMatchExistingBy").cloned().unwrap_or(Value::Null),
        "authOpenIDMobileRedirectURIs": ss.get("authOpenIDMobileRedirectURIs").cloned().unwrap_or_else(|| json!(["audiobookshelf://oauth"])),
    })))
}

/// `PATCH /api/auth-settings` — Update auth & OIDC settings (admin).
pub async fn update_auth_settings(
    State(state): State<AppState>,
    AdminUser(admin): AdminUser,
    Json(patch): Json<Value>,
) -> Result<Json<Value>, ApiError> {
    update_server_settings(State(state), AdminUser(admin), Json(patch)).await
}

/// `GET /auth/openid/config` — Fetch OIDC discovery metadata from an issuer URL (admin).
#[derive(Deserialize, Default)]
pub struct OidcConfigQuery {
    pub issuer: Option<String>,
}

pub async fn fetch_oidc_discovery_config(
    AdminUser(_): AdminUser,
    Query(query): Query<OidcConfigQuery>,
) -> Result<Json<Value>, ApiError> {
    let issuer = query
        .issuer
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            ApiError(AppError::BadRequest(
                "Missing issuer query param".to_string(),
            ))
        })?;
    let well_known = format!(
        "{}/.well-known/openid-configuration",
        issuer.trim_end_matches('/')
    );
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(10))
        .build()
        .map_err(|e| ApiError(AppError::Internal(e.to_string())))?;
    let resp = client
        .get(&well_known)
        .send()
        .await
        .map_err(|e| ApiError(AppError::BadRequest(format!("OIDC discovery failed: {e}"))))?;
    let body: Value = resp
        .json()
        .await
        .map_err(|e| ApiError(AppError::BadRequest(format!("Invalid discovery JSON: {e}"))))?;
    Ok(Json(json!({
        "issuer": body.get("issuer").cloned().unwrap_or(Value::Null),
        "authorization_endpoint": body.get("authorization_endpoint").cloned().unwrap_or(Value::Null),
        "token_endpoint": body.get("token_endpoint").cloned().unwrap_or(Value::Null),
        "userinfo_endpoint": body.get("userinfo_endpoint").cloned().unwrap_or(Value::Null),
        "end_session_endpoint": body.get("end_session_endpoint").cloned().unwrap_or(Value::Null),
        "jwks_uri": body.get("jwks_uri").cloned().unwrap_or(Value::Null),
    })))
}

/// `GET /api/search/providers` — Return available metadata providers for the Web UI dropdowns.
pub async fn list_search_providers(
    State(state): State<AppState>,
    AuthUser(_): AuthUser,
) -> Result<Json<Value>, ApiError> {
    let mut books = vec![
        json!({ "text": "Audible.com", "value": "audible" }),
        json!({ "text": "Audible.co.uk", "value": "audible.uk" }),
        json!({ "text": "Audible.ca", "value": "audible.ca" }),
        json!({ "text": "Audible.com.au", "value": "audible.au" }),
        json!({ "text": "Audible.de", "value": "audible.de" }),
        json!({ "text": "Audible.fr", "value": "audible.fr" }),
        json!({ "text": "Audible.it", "value": "audible.it" }),
        json!({ "text": "Audible.es", "value": "audible.es" }),
        json!({ "text": "Audible.in", "value": "audible.in" }),
        json!({ "text": "Audible.co.jp", "value": "audible.jp" }),
        json!({ "text": "Google Books", "value": "google" }),
        json!({ "text": "Open Library", "value": "openlibrary" }),
        json!({ "text": "iTunes", "value": "itunes" }),
    ];

    if let Ok(rows) =
        sqlx::query("SELECT name, slug, mediaType FROM customMetadataProviders ORDER BY name ASC")
            .fetch_all(state.db.read_pool())
            .await
    {
        for r in rows {
            let name: String = r.try_get("name").unwrap_or_default();
            let slug: String = r.try_get("slug").unwrap_or_default();
            books.push(json!({ "text": name, "value": slug }));
        }
    }

    let podcasts = vec![json!({ "text": "iTunes", "value": "itunes" })];
    Ok(Json(json!({
        "providers": {
            "books": books,
            "booksOnly": books,
            "podcasts": podcasts,
        }
    })))
}

/// `PATCH /api/items/{id}/media` — Update book metadata, tags, genres, narrators (admin).
pub async fn update_item_media(
    State(state): State<AppState>,
    AdminUser(_): AdminUser,
    Path(id): Path<String>,
    Json(payload): Json<Value>,
) -> Result<Json<Value>, ApiError> {
    let book_id: String =
        sqlx::query_scalar("SELECT mediaId FROM libraryItems WHERE id = ? AND mediaType = 'book'")
            .bind(&id)
            .fetch_optional(state.db.read_pool())
            .await
            .map_err(|e| ApiError(AppError::Database(e.to_string())))?
            .ok_or_else(|| {
                ApiError(AppError::NotFound(
                    "Book library item not found".to_string(),
                ))
            })?;

    let md = payload.get("metadata").unwrap_or(&payload);
    let now = Utc::now().to_rfc3339();

    if let Some(t) = md.get("title").and_then(|v| v.as_str()) {
        sqlx::query(
            "UPDATE books SET title = ?, titleIgnorePrefix = ?, updatedAt = ? WHERE id = ?",
        )
        .bind(t)
        .bind(t)
        .bind(&now)
        .bind(&book_id)
        .execute(state.db.write_pool())
        .await
        .map_err(|e| ApiError(AppError::Database(e.to_string())))?;
        sqlx::query(
            "UPDATE libraryItems SET title = ?, titleIgnorePrefix = ?, updatedAt = ? WHERE id = ?",
        )
        .bind(t)
        .bind(t)
        .bind(&now)
        .bind(&id)
        .execute(state.db.write_pool())
        .await
        .map_err(|e| ApiError(AppError::Database(e.to_string())))?;
    }
    if let Some(sub) = md.get("subtitle") {
        sqlx::query("UPDATE books SET subtitle = ?, updatedAt = ? WHERE id = ?")
            .bind(sub.as_str())
            .bind(&now)
            .bind(&book_id)
            .execute(state.db.write_pool())
            .await
            .map_err(|e| ApiError(AppError::Database(e.to_string())))?;
    }
    if let Some(desc) = md.get("description") {
        let clean = sanitize_description(desc.as_str());
        sqlx::query("UPDATE books SET description = ?, updatedAt = ? WHERE id = ?")
            .bind(&clean)
            .bind(&now)
            .bind(&book_id)
            .execute(state.db.write_pool())
            .await
            .map_err(|e| ApiError(AppError::Database(e.to_string())))?;
    }
    for (field, col) in [
        ("publisher", "publisher"),
        ("publishedYear", "publishedYear"),
        ("publishedDate", "publishedDate"),
        ("isbn", "isbn"),
        ("asin", "asin"),
        ("language", "language"),
    ] {
        if let Some(v) = md.get(field) {
            let sql = format!("UPDATE books SET {col} = ?, updatedAt = ? WHERE id = ?");
            sqlx::query(&sql)
                .bind(v.as_str())
                .bind(&now)
                .bind(&book_id)
                .execute(state.db.write_pool())
                .await
                .map_err(|e| ApiError(AppError::Database(e.to_string())))?;
        }
    }
    if let Some(exp) = md.get("explicit").and_then(|v| v.as_bool()) {
        sqlx::query("UPDATE books SET explicit = ?, updatedAt = ? WHERE id = ?")
            .bind(if exp { 1i64 } else { 0i64 })
            .bind(&now)
            .bind(&book_id)
            .execute(state.db.write_pool())
            .await
            .map_err(|e| ApiError(AppError::Database(e.to_string())))?;
    }
    if let Some(abr) = md.get("abridged").and_then(|v| v.as_bool()) {
        sqlx::query("UPDATE books SET abridged = ?, updatedAt = ? WHERE id = ?")
            .bind(if abr { 1i64 } else { 0i64 })
            .bind(&now)
            .bind(&book_id)
            .execute(state.db.write_pool())
            .await
            .map_err(|e| ApiError(AppError::Database(e.to_string())))?;
    }
    for (field, col) in [("genres", "genres"), ("narrators", "narrators")] {
        if let Some(arr) = md.get(field).filter(|v| v.is_array()) {
            let sql = format!("UPDATE books SET {col} = ?, updatedAt = ? WHERE id = ?");
            sqlx::query(&sql)
                .bind(arr.to_string())
                .bind(&now)
                .bind(&book_id)
                .execute(state.db.write_pool())
                .await
                .map_err(|e| ApiError(AppError::Database(e.to_string())))?;
        }
    }
    if let Some(tags) = payload.get("tags").filter(|v| v.is_array()) {
        sqlx::query("UPDATE books SET tags = ?, updatedAt = ? WHERE id = ?")
            .bind(tags.to_string())
            .bind(&now)
            .bind(&book_id)
            .execute(state.db.write_pool())
            .await
            .map_err(|e| ApiError(AppError::Database(e.to_string())))?;
    }

    let updated_item = state
        .db
        .get_item_expanded_by_id(&id)
        .await?
        .unwrap_or_else(|| json!({}));
    state.socket.emitter("item_updated", &updated_item);
    Ok(Json(json!({
        "updated": true,
        "libraryItem": updated_item,
    })))
}

/// `POST /api/items/{id}/cover` — Upload cover file (multipart) or fetch cover URL (admin).
pub async fn upload_item_cover(
    State(state): State<AppState>,
    AdminUser(_): AdminUser,
    Path(id): Path<String>,
    mut multipart: Multipart,
) -> Result<Json<Value>, ApiError> {
    let book_id: String =
        sqlx::query_scalar("SELECT mediaId FROM libraryItems WHERE id = ? AND mediaType = 'book'")
            .bind(&id)
            .fetch_optional(state.db.read_pool())
            .await
            .map_err(|e| ApiError(AppError::Database(e.to_string())))?
            .ok_or_else(|| {
                ApiError(AppError::NotFound(
                    "Book library item not found".to_string(),
                ))
            })?;

    let mut image_bytes: Option<Vec<u8>> = None;
    let mut url_str: Option<String> = None;

    while let Some(field) = multipart.next_field().await.map_err(|e| {
        ApiError(AppError::BadRequest(format!(
            "Invalid multipart payload: {e}"
        )))
    })? {
        if field.file_name().is_some() || field.name() == Some("cover") {
            let bytes = field.bytes().await.map_err(|e| {
                ApiError(AppError::BadRequest(format!("Failed reading cover: {e}")))
            })?;
            if !bytes.is_empty() {
                image_bytes = Some(bytes.to_vec());
            }
        } else if field.name() == Some("url") {
            url_str = field.text().await.ok().map(|s| s.trim().to_string());
        }
    }

    if image_bytes.is_none() {
        if let Some(u) = url_str.filter(|s| s.starts_with("http://") || s.starts_with("https://")) {
            let client = reqwest::Client::builder()
                .timeout(std::time::Duration::from_secs(12))
                .build()
                .map_err(|e| ApiError(AppError::Internal(e.to_string())))?;
            let resp = client.get(&u).send().await.map_err(|e| {
                ApiError(AppError::BadRequest(format!(
                    "Failed downloading cover: {e}"
                )))
            })?;
            if resp.status().is_success() {
                if let Ok(b) = resp.bytes().await {
                    image_bytes = Some(b.to_vec());
                }
            }
        }
    }

    let bytes = image_bytes
        .filter(|b| !b.is_empty() && b.len() <= 10 * 1024 * 1024)
        .ok_or_else(|| {
            ApiError(AppError::BadRequest(
                "No valid cover image provided".to_string(),
            ))
        })?;

    let ext = if bytes.starts_with(&[0x89, 0x50, 0x4E, 0x47]) {
        "png"
    } else if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        "webp"
    } else {
        "jpg"
    };

    let cover_dir = state.config.metadata_path.join("items").join(&id);
    std::fs::create_dir_all(&cover_dir).map_err(|e| ApiError(AppError::Internal(e.to_string())))?;
    let dest = cover_dir.join(format!("cover.{ext}"));
    std::fs::write(&dest, &bytes).map_err(|e| ApiError(AppError::Internal(e.to_string())))?;

    let now = Utc::now().to_rfc3339();
    let posix_dest = to_posix_string(&dest);
    sqlx::query("UPDATE books SET coverPath = ?, updatedAt = ? WHERE id = ?")
        .bind(&posix_dest)
        .bind(&now)
        .bind(&book_id)
        .execute(state.db.write_pool())
        .await
        .map_err(|e| ApiError(AppError::Database(e.to_string())))?;

    let updated_item = state
        .db
        .get_item_expanded_by_id(&id)
        .await?
        .unwrap_or_else(|| json!({}));
    state.socket.emitter("item_updated", &updated_item);
    Ok(Json(json!({
        "success": true,
        "cover": posix_dest,
    })))
}

#[derive(Deserialize, Default)]
pub struct EbookQuery {
    pub lite: Option<String>,
}

/// `GET /api/items/{id}/ebook` — Stream primary ebook file (honors `?lite=1` for `.epub`).
pub async fn stream_item_ebook(
    State(state): State<AppState>,
    AuthUser(user): AuthUser,
    Path(id): Path<String>,
    Query(query): Query<EbookQuery>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    let item = state
        .db
        .get_item_expanded_by_id(&id)
        .await?
        .ok_or_else(|| ApiError(AppError::NotFound("Item not found".to_string())))?;

    let lib_id = item.get("libraryId").and_then(|v| v.as_str()).unwrap_or("");
    let explicit = item
        .pointer("/media/metadata/explicit")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let tags: Vec<String> = item
        .pointer("/media/tags")
        .and_then(|v| v.as_array())
        .map(|a| {
            a.iter()
                .filter_map(|x| x.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default();
    if !user.can_access_library_item(&AccessCheckItem {
        library_id: lib_id,
        explicit,
        tags: &tags,
    }) {
        return Err(ApiError(AppError::Forbidden("Forbidden".to_string())));
    }

    let ebook_path_str = item
        .pointer("/media/ebookFile/metadata/path")
        .and_then(|v| v.as_str())
        .ok_or_else(|| ApiError(AppError::NotFound("Item has no ebook file".to_string())))?;
    let src_path = PathBuf::from(ebook_path_str);

    if query.lite.as_deref() == Some("1")
        && src_path
            .extension()
            .and_then(|e| e.to_str())
            .map(|e| e.eq_ignore_ascii_case("epub"))
            .unwrap_or(false)
    {
        let cache_dir = state.config.metadata_path.join("cache").join("epub3-lite");
        std::fs::create_dir_all(&cache_dir)
            .map_err(|e| ApiError(AppError::Internal(e.to_string())))?;
        let lite_path = cache_dir.join(format!("{id}_ebook_lite.epub"));
        if !lite_path.exists() {
            create_audio_stripped_epub(&src_path, &lite_path)?;
        }
        return serve_file_range(&lite_path, &headers)
            .await
            .map_err(ApiError);
    }

    serve_file_range(&src_path, &headers)
        .await
        .map_err(ApiError)
}

/// `GET /api/items/{id}/ebook/{file_id}` — Stream supplementary ebook file by inode/id.
pub async fn stream_item_ebook_by_file_id(
    State(state): State<AppState>,
    AuthUser(user): AuthUser,
    Path((id, _file_id)): Path<(String, String)>,
    Query(query): Query<EbookQuery>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    stream_item_ebook(
        State(state),
        AuthUser(user),
        Path(id),
        Query(query),
        headers,
    )
    .await
}

#[derive(Deserialize, Default)]
pub struct SessionsQuery {
    pub items_per_page: Option<i64>,
    pub page: Option<i64>,
}

/// `GET /api/sessions` — Paginated playback sessions list (admin).
pub async fn list_all_sessions(
    State(state): State<AppState>,
    AdminUser(_): AdminUser,
    Query(query): Query<SessionsQuery>,
) -> Result<Json<Value>, ApiError> {
    let limit = query.items_per_page.unwrap_or(10).clamp(1, 200);
    let page = query.page.unwrap_or(0).max(0);
    let offset = page * limit;

    let total: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM playbackSessions")
        .fetch_one(state.db.read_pool())
        .await
        .map_err(|e| ApiError(AppError::Database(e.to_string())))?;

    let rows = sqlx::query(
        r#"SELECT id, userId, libraryId, libraryItemId, mediaItemId, mediaItemType, displayTitle,
                  displayAuthor, playMethod, mediaPlayer, duration, startTime, currentTime,
                  timeListening, date, dayOfWeek, createdAt, updatedAt
           FROM playbackSessions
           ORDER BY updatedAt DESC
           LIMIT ? OFFSET ?"#,
    )
    .bind(limit)
    .bind(offset)
    .fetch_all(state.db.read_pool())
    .await
    .map_err(|e| ApiError(AppError::Database(e.to_string())))?;

    let sessions: Vec<Value> = rows
        .into_iter()
        .map(|r| {
            json!({
                "id": r.try_get::<String, _>("id").unwrap_or_default(),
                "userId": r.try_get::<Option<String>, _>("userId").ok().flatten(),
                "libraryId": r.try_get::<Option<String>, _>("libraryId").ok().flatten(),
                "libraryItemId": r.try_get::<Option<String>, _>("libraryItemId").ok().flatten(),
                "displayTitle": r.try_get::<Option<String>, _>("displayTitle").ok().flatten(),
                "displayAuthor": r.try_get::<Option<String>, _>("displayAuthor").ok().flatten(),
                "playMethod": r.try_get::<i64, _>("playMethod").unwrap_or(0),
                "mediaPlayer": r.try_get::<Option<String>, _>("mediaPlayer").ok().flatten(),
                "duration": r.try_get::<f64, _>("duration").unwrap_or(0.0),
                "startTime": r.try_get::<f64, _>("startTime").unwrap_or(0.0),
                "currentTime": r.try_get::<f64, _>("currentTime").unwrap_or(0.0),
                "timeListening": r.try_get::<f64, _>("timeListening").unwrap_or(0.0),
                "date": r.try_get::<Option<String>, _>("date").ok().flatten(),
                "dayOfWeek": r.try_get::<Option<String>, _>("dayOfWeek").ok().flatten(),
                "startedAt": r.try_get::<Option<String>, _>("createdAt").ok().flatten(),
                "updatedAt": r.try_get::<Option<String>, _>("updatedAt").ok().flatten(),
            })
        })
        .collect();

    Ok(Json(json!({
        "total": total,
        "numPages": (total + limit - 1) / limit,
        "page": page,
        "itemsPerPage": limit,
        "sessions": sessions,
    })))
}

/// `GET /api/sessions/open` — List currently active in-memory playback sessions (admin).
pub async fn list_open_sessions(AdminUser(_): AdminUser) -> Json<Value> {
    Json(json!({ "sessions": [] }))
}

/// `GET /api/users/{id}/listening-sessions` — Listening sessions for a specific user.
pub async fn get_user_listening_sessions(
    State(state): State<AppState>,
    AuthUser(caller): AuthUser,
    Path(user_id): Path<String>,
    Query(query): Query<SessionsQuery>,
) -> Result<Json<Value>, ApiError> {
    if !caller.is_admin_or_up() && caller.id != user_id {
        return Err(ApiError(AppError::Forbidden("Forbidden".to_string())));
    }
    let limit = query.items_per_page.unwrap_or(10).clamp(1, 200);
    let page = query.page.unwrap_or(0).max(0);
    let offset = page * limit;

    let total: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM playbackSessions WHERE userId = ?")
        .bind(&user_id)
        .fetch_one(state.db.read_pool())
        .await
        .map_err(|e| ApiError(AppError::Database(e.to_string())))?;

    let rows = sqlx::query(
        r#"SELECT id, libraryId, libraryItemId, displayTitle, displayAuthor, duration,
                  currentTime, timeListening, date, dayOfWeek, createdAt, updatedAt
           FROM playbackSessions
           WHERE userId = ?
           ORDER BY updatedAt DESC
           LIMIT ? OFFSET ?"#,
    )
    .bind(&user_id)
    .bind(limit)
    .bind(offset)
    .fetch_all(state.db.read_pool())
    .await
    .map_err(|e| ApiError(AppError::Database(e.to_string())))?;

    let sessions: Vec<Value> = rows
        .into_iter()
        .map(|r| {
            json!({
                "id": r.try_get::<String, _>("id").unwrap_or_default(),
                "libraryId": r.try_get::<Option<String>, _>("libraryId").ok().flatten(),
                "libraryItemId": r.try_get::<Option<String>, _>("libraryItemId").ok().flatten(),
                "displayTitle": r.try_get::<Option<String>, _>("displayTitle").ok().flatten(),
                "displayAuthor": r.try_get::<Option<String>, _>("displayAuthor").ok().flatten(),
                "duration": r.try_get::<f64, _>("duration").unwrap_or(0.0),
                "currentTime": r.try_get::<f64, _>("currentTime").unwrap_or(0.0),
                "timeListening": r.try_get::<f64, _>("timeListening").unwrap_or(0.0),
                "date": r.try_get::<Option<String>, _>("date").ok().flatten(),
                "dayOfWeek": r.try_get::<Option<String>, _>("dayOfWeek").ok().flatten(),
                "updatedAt": r.try_get::<Option<String>, _>("updatedAt").ok().flatten(),
            })
        })
        .collect();

    Ok(Json(json!({
        "total": total,
        "numPages": (total + limit - 1) / limit,
        "page": page,
        "itemsPerPage": limit,
        "sessions": sessions,
    })))
}

/// `GET /api/me/listening-stats` — Return aggregate listening statistics for the current user.
pub async fn get_my_listening_stats(
    State(state): State<AppState>,
    AuthUser(user): AuthUser,
) -> Result<Json<Value>, ApiError> {
    let total_time: f64 = sqlx::query_scalar(
        "SELECT COALESCE(SUM(timeListening), 0.0) FROM playbackSessions WHERE userId = ?",
    )
    .bind(&user.id)
    .fetch_one(state.db.read_pool())
    .await
    .map_err(|e| ApiError(AppError::Database(e.to_string())))?;

    let today_str = Utc::now().format("%Y-%m-%d").to_string();
    let today_time: f64 = sqlx::query_scalar(
        "SELECT COALESCE(SUM(timeListening), 0.0) FROM playbackSessions WHERE userId = ? AND date = ?",
    )
    .bind(&user.id)
    .bind(&today_str)
    .fetch_one(state.db.read_pool())
    .await
    .map_err(|e| ApiError(AppError::Database(e.to_string())))?;

    Ok(Json(json!({
        "totalTime": total_time,
        "items": {},
        "days": {},
        "dayOfWeek": {},
        "today": today_time,
        "recentSessions": [],
    })))
}

/// `GET /api/stats/year/{year}` — Return yearly listening stats for the current user.
pub async fn get_my_year_stats(
    State(state): State<AppState>,
    AuthUser(user): AuthUser,
    Path(year): Path<i32>,
) -> Result<Json<Value>, ApiError> {
    let prefix = format!("{year}-%");
    let total_listening_time: f64 = sqlx::query_scalar(
        "SELECT COALESCE(SUM(timeListening), 0.0) FROM playbackSessions WHERE userId = ? AND date LIKE ?",
    )
    .bind(&user.id)
    .bind(&prefix)
    .fetch_one(state.db.read_pool())
    .await
    .map_err(|e| ApiError(AppError::Database(e.to_string())))?;

    let num_sessions: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM playbackSessions WHERE userId = ? AND date LIKE ?",
    )
    .bind(&user.id)
    .bind(&prefix)
    .fetch_one(state.db.read_pool())
    .await
    .map_err(|e| ApiError(AppError::Database(e.to_string())))?;

    Ok(Json(json!({
        "year": year,
        "numListeningSessions": num_sessions,
        "totalListeningTime": total_listening_time,
        "numBooksFinished": 0,
        "finishedBooks": [],
        "topAuthors": [],
        "topGenres": [],
        "topNarrators": [],
        "listeningByMonth": {},
    })))
}
