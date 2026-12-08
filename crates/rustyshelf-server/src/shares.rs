use crate::state::{AdminUser, ApiError, AppState};
use axum::extract::{Path, Query, State};
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use chrono::{DateTime, Utc};
use rustyshelf_auth::{hash_password, verify_password};
use rustyshelf_core::AppError;
use rustyshelf_media::serve_file_range;
use serde::Deserialize;
use serde_json::{json, Value};
use sqlx::Row;
use std::path::PathBuf;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OpenSharePayload {
    pub media_item_id: String,
    #[serde(default = "default_media_item_type")]
    pub media_item_type: String,
    pub slug: String,
    pub password: Option<String>,
    /// ISO-8601 string or epoch milliseconds
    pub expires_at: Option<Value>,
    #[serde(default)]
    pub is_downloadable: bool,
}

fn default_media_item_type() -> String {
    "book".to_string()
}

fn parse_expires_at(val: &Option<Value>) -> Result<Option<String>, AppError> {
    let Some(v) = val else {
        return Ok(None);
    };
    if v.is_null() {
        return Ok(None);
    }
    if let Some(ms) = v.as_i64() {
        if ms <= 0 {
            return Ok(None);
        }
        let dt = DateTime::from_timestamp_millis(ms)
            .ok_or_else(|| AppError::BadRequest("Invalid expiresAt timestamp".to_string()))?;
        return Ok(Some(dt.to_rfc3339()));
    }
    if let Some(s) = v.as_str() {
        let trimmed = s.trim();
        if trimmed.is_empty() {
            return Ok(None);
        }
        let dt = DateTime::parse_from_rfc3339(trimmed)
            .map_err(|_| AppError::BadRequest("Invalid expiresAt ISO-8601 date".to_string()))?;
        return Ok(Some(dt.with_timezone(&Utc).to_rfc3339()));
    }
    Err(AppError::BadRequest(
        "Unsupported expiresAt value".to_string(),
    ))
}

fn is_valid_slug(slug: &str) -> bool {
    !slug.is_empty()
        && slug.len() <= 128
        && slug
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

fn is_expired(expires_at: Option<&str>) -> bool {
    let Some(raw) = expires_at else {
        return false;
    };
    if raw.trim().is_empty() {
        return false;
    }
    if let Ok(dt) = DateTime::parse_from_rfc3339(raw) {
        return dt.with_timezone(&Utc) < Utc::now();
    }
    if let Ok(ms) = raw.parse::<i64>() {
        if let Some(dt) = DateTime::from_timestamp_millis(ms) {
            return dt < Utc::now();
        }
    }
    false
}

/// `GET /api/share/all` — List all active media item shares (admin).
pub async fn list_shares(
    State(state): State<AppState>,
    AdminUser(_): AdminUser,
) -> Result<Json<Value>, ApiError> {
    let rows = sqlx::query(
        r#"SELECT id, slug, mediaItemId, mediaItemType, pash, expiresAt, isDownloadable, userId, createdAt, updatedAt
           FROM mediaItemShares
           ORDER BY createdAt DESC"#,
    )
    .fetch_all(state.db.read_pool())
    .await
    .map_err(|e| ApiError(AppError::Database(e.to_string())))?;

    let shares: Vec<Value> = rows
        .into_iter()
        .map(|r| {
            let pash: Option<String> = r.try_get("pash").ok().flatten();
            json!({
                "id": r.try_get::<String, _>("id").unwrap_or_default(),
                "slug": r.try_get::<String, _>("slug").unwrap_or_default(),
                "mediaItemId": r.try_get::<String, _>("mediaItemId").unwrap_or_default(),
                "mediaItemType": r.try_get::<String, _>("mediaItemType").unwrap_or_else(|_| "book".into()),
                "hasPassword": pash.as_deref().map(|s| !s.is_empty()).unwrap_or(false),
                "expiresAt": r.try_get::<Option<String>, _>("expiresAt").ok().flatten(),
                "isDownloadable": r.try_get::<i64, _>("isDownloadable").unwrap_or(0) != 0,
                "userId": r.try_get::<Option<String>, _>("userId").ok().flatten(),
                "createdAt": r.try_get::<Option<String>, _>("createdAt").ok().flatten(),
                "updatedAt": r.try_get::<Option<String>, _>("updatedAt").ok().flatten(),
            })
        })
        .collect();

    Ok(Json(json!({ "shares": shares })))
}

/// `POST /api/share/open` — Create a public share link for a media item (admin).
pub async fn open_share(
    State(state): State<AppState>,
    AdminUser(admin): AdminUser,
    Json(payload): Json<OpenSharePayload>,
) -> Result<Json<Value>, ApiError> {
    let slug = payload.slug.trim();
    if !is_valid_slug(slug) {
        return Err(ApiError(AppError::BadRequest(
            "Invalid share slug (use letters, numbers, '-' or '_')".to_string(),
        )));
    }

    // Verify slug uniqueness
    let exists: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM mediaItemShares WHERE slug = ?")
        .bind(slug)
        .fetch_one(state.db.read_pool())
        .await
        .map_err(|e| ApiError(AppError::Database(e.to_string())))?;
    if exists > 0 {
        return Err(ApiError(AppError::Conflict(
            "Share slug is already in use".to_string(),
        )));
    }

    let expires_at = parse_expires_at(&payload.expires_at)?;
    let pash = match payload.password.as_deref().map(str::trim) {
        Some(pw) if !pw.is_empty() => Some(hash_password(pw)?),
        _ => None,
    };

    let id = uuid::Uuid::new_v4().to_string();
    let now = Utc::now().to_rfc3339();
    sqlx::query(
        r#"INSERT INTO mediaItemShares
           (id, slug, mediaItemId, mediaItemType, pash, expiresAt, isDownloadable, userId, createdAt, updatedAt)
           VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)"#,
    )
    .bind(&id)
    .bind(slug)
    .bind(&payload.media_item_id)
    .bind(&payload.media_item_type)
    .bind(&pash)
    .bind(&expires_at)
    .bind(if payload.is_downloadable { 1i64 } else { 0i64 })
    .bind(&admin.id)
    .bind(&now)
    .bind(&now)
    .execute(state.db.write_pool())
    .await
    .map_err(|e| ApiError(AppError::Database(e.to_string())))?;

    let share_obj = json!({
        "id": id,
        "slug": slug,
        "mediaItemId": payload.media_item_id,
        "mediaItemType": payload.media_item_type,
        "hasPassword": pash.is_some(),
        "expiresAt": expires_at,
        "isDownloadable": payload.is_downloadable,
        "userId": admin.id,
        "createdAt": now,
        "updatedAt": now,
    });
    state.socket.admin_emitter("share_open", &share_obj);
    Ok(Json(share_obj))
}

/// `DELETE /api/share/{id}` — Close and remove a public share (admin).
pub async fn close_share(
    State(state): State<AppState>,
    AdminUser(_): AdminUser,
    Path(id): Path<String>,
) -> Result<StatusCode, ApiError> {
    let res = sqlx::query("DELETE FROM mediaItemShares WHERE id = ?")
        .bind(&id)
        .execute(state.db.write_pool())
        .await
        .map_err(|e| ApiError(AppError::Database(e.to_string())))?;
    if res.rows_affected() == 0 {
        return Err(ApiError(AppError::NotFound("Share not found".to_string())));
    }
    state
        .socket
        .admin_emitter("share_closed", &json!({ "id": id }));
    Ok(StatusCode::OK)
}

#[derive(Deserialize, Default)]
pub struct ShareAuthQuery {
    pub password: Option<String>,
}

struct ShareRecord {
    id: String,
    slug: String,
    media_item_id: String,
    media_item_type: String,
    pash: Option<String>,
    expires_at: Option<String>,
    is_downloadable: bool,
}

async fn load_and_verify_share(
    state: &AppState,
    slug: &str,
    headers: &HeaderMap,
    query: &ShareAuthQuery,
    require_password: bool,
) -> Result<ShareRecord, ApiError> {
    let row = sqlx::query(
        r#"SELECT id, slug, mediaItemId, mediaItemType, pash, expiresAt, isDownloadable
           FROM mediaItemShares WHERE slug = ?"#,
    )
    .bind(slug)
    .fetch_optional(state.db.read_pool())
    .await
    .map_err(|e| ApiError(AppError::Database(e.to_string())))?
    .ok_or_else(|| ApiError(AppError::NotFound("Share not found".to_string())))?;

    let rec = ShareRecord {
        id: row.try_get("id").unwrap_or_default(),
        slug: row.try_get("slug").unwrap_or_default(),
        media_item_id: row.try_get("mediaItemId").unwrap_or_default(),
        media_item_type: row
            .try_get("mediaItemType")
            .unwrap_or_else(|_| "book".into()),
        pash: row.try_get("pash").ok().flatten(),
        expires_at: row.try_get("expiresAt").ok().flatten(),
        is_downloadable: row.try_get::<i64, _>("isDownloadable").unwrap_or(0) != 0,
    };

    if is_expired(rec.expires_at.as_deref()) {
        return Err(ApiError(AppError::NotFound(
            "This share link has expired".to_string(),
        )));
    }

    if require_password {
        if let Some(hash) = rec.pash.as_deref().filter(|s| !s.is_empty()) {
            let supplied = headers
                .get("x-share-password")
                .and_then(|v| v.to_str().ok())
                .map(str::to_string)
                .or_else(|| query.password.clone());
            let ok = supplied
                .as_deref()
                .map(|pw| verify_password(pw, hash))
                .unwrap_or(false);
            if !ok {
                return Err(ApiError(AppError::Unauthorized(
                    "Invalid or missing share password".to_string(),
                )));
            }
        }
    }

    Ok(rec)
}

async fn resolve_library_item_id(
    state: &AppState,
    share: &ShareRecord,
) -> Result<Option<String>, ApiError> {
    // mediaItemId may match either books.id (libraryItems.mediaId) or libraryItems.id directly
    let item_id: Option<String> =
        sqlx::query_scalar("SELECT id FROM libraryItems WHERE mediaId = ? OR id = ? LIMIT 1")
            .bind(&share.media_item_id)
            .bind(&share.media_item_id)
            .fetch_optional(state.db.read_pool())
            .await
            .map_err(|e| ApiError(AppError::Database(e.to_string())))?;
    Ok(item_id)
}

/// `GET /public/share/{slug}` — Public share view endpoint.
pub async fn get_public_share(
    State(state): State<AppState>,
    Path(slug): Path<String>,
    headers: HeaderMap,
    Query(query): Query<ShareAuthQuery>,
) -> Result<Response, ApiError> {
    let rec = load_and_verify_share(&state, &slug, &headers, &query, true).await?;
    let Some(item_id) = resolve_library_item_id(&state, &rec).await? else {
        return Err(ApiError(AppError::NotFound(
            "Shared media item no longer exists".to_string(),
        )));
    };
    let item = state
        .db
        .get_item_expanded_by_id(&item_id)
        .await?
        .ok_or_else(|| ApiError(AppError::NotFound("Shared item not found".to_string())))?;

    let mut tracks = Vec::new();
    if let Some(af_arr) = item.pointer("/media/audioFiles").and_then(|v| v.as_array()) {
        for (i, af) in af_arr.iter().enumerate() {
            if af.get("exclude").and_then(|v| v.as_bool()).unwrap_or(false) {
                continue;
            }
            let idx = af
                .get("index")
                .and_then(|v| v.as_u64())
                .unwrap_or((i + 1) as u64);
            tracks.push(json!({
                "index": idx,
                "duration": af.get("duration").and_then(|v| v.as_f64()).unwrap_or(0.0),
                "contentUrl": format!("/public/share/{}/track/{}", rec.slug, idx),
                "mimeType": af.get("mimeType").cloned().unwrap_or_else(|| json!("audio/mpeg")),
            }));
        }
    }

    Ok(Json(json!({
        "id": rec.id,
        "slug": rec.slug,
        "mediaItemId": rec.media_item_id,
        "mediaItemType": rec.media_item_type,
        "isDownloadable": rec.is_downloadable,
        "expiresAt": rec.expires_at,
        "libraryItem": item,
        "audioTracks": tracks,
    }))
    .into_response())
}

/// `GET /public/share/{slug}/track/{index}` — HTTP 206 Range stream for a shared track.
pub async fn stream_public_share_track(
    State(state): State<AppState>,
    Path((slug, index)): Path<(String, usize)>,
    headers: HeaderMap,
    Query(query): Query<ShareAuthQuery>,
) -> Result<Response, ApiError> {
    let rec = load_and_verify_share(&state, &slug, &headers, &query, true).await?;
    let Some(item_id) = resolve_library_item_id(&state, &rec).await? else {
        return Err(ApiError(AppError::NotFound(
            "Shared item not found".to_string(),
        )));
    };
    let item = state
        .db
        .get_item_expanded_by_id(&item_id)
        .await?
        .ok_or_else(|| ApiError(AppError::NotFound("Shared item not found".to_string())))?;

    let af_arr = item
        .pointer("/media/audioFiles")
        .and_then(|v| v.as_array())
        .ok_or_else(|| ApiError(AppError::NotFound("No audio tracks available".to_string())))?;

    let target = af_arr
        .iter()
        .find(|af| af.get("index").and_then(|v| v.as_u64()) == Some(index as u64))
        .or_else(|| index.checked_sub(1).and_then(|i| af_arr.get(i)))
        .ok_or_else(|| ApiError(AppError::NotFound("Track index not found".to_string())))?;

    let path_str = target
        .pointer("/metadata/path")
        .and_then(|v| v.as_str())
        .ok_or_else(|| ApiError(AppError::NotFound("Track file path missing".to_string())))?;
    let path = PathBuf::from(path_str);
    Ok(serve_file_range(&path, &headers).await?)
}

/// `GET /public/share/{slug}/cover` — Public cover image for a shared item.
pub async fn get_public_share_cover(
    State(state): State<AppState>,
    Path(slug): Path<String>,
    headers: HeaderMap,
    Query(query): Query<ShareAuthQuery>,
) -> Result<Response, ApiError> {
    let rec = load_and_verify_share(&state, &slug, &headers, &query, false).await?;
    let Some(item_id) = resolve_library_item_id(&state, &rec).await? else {
        return Err(ApiError(AppError::NotFound(
            "Shared item not found".to_string(),
        )));
    };
    let cover_path: Option<String> = sqlx::query_scalar(
        "SELECT b.coverPath FROM libraryItems li JOIN books b ON b.id = li.mediaId WHERE li.id = ?",
    )
    .bind(&item_id)
    .fetch_optional(state.db.read_pool())
    .await
    .map_err(|e| ApiError(AppError::Database(e.to_string())))?
    .flatten();

    let Some(path_str) = cover_path.filter(|s| !s.is_empty()) else {
        return Err(ApiError(AppError::NotFound("Cover not found".to_string())));
    };
    let path = PathBuf::from(path_str);
    Ok(serve_file_range(&path, &headers).await?)
}

/// `GET /public/share/{slug}/download` — Public download for a shared item (when `isDownloadable = true`).
pub async fn download_public_share(
    State(state): State<AppState>,
    Path(slug): Path<String>,
    headers: HeaderMap,
    Query(query): Query<ShareAuthQuery>,
) -> Result<Response, ApiError> {
    let rec = load_and_verify_share(&state, &slug, &headers, &query, true).await?;
    if !rec.is_downloadable {
        return Err(ApiError(AppError::Forbidden(
            "Downloads are not enabled for this share".to_string(),
        )));
    }
    let Some(item_id) = resolve_library_item_id(&state, &rec).await? else {
        return Err(ApiError(AppError::NotFound(
            "Shared item not found".to_string(),
        )));
    };
    let item = state
        .db
        .get_item_expanded_by_id(&item_id)
        .await?
        .ok_or_else(|| ApiError(AppError::NotFound("Shared item not found".to_string())))?;

    let path_str = item
        .pointer("/media/audioFiles/0/metadata/path")
        .and_then(|v| v.as_str())
        .ok_or_else(|| {
            ApiError(AppError::NotFound(
                "No downloadable audio file found".to_string(),
            ))
        })?;
    let path = PathBuf::from(path_str);
    let filename = path
        .file_name()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_else(|| "audiobook.mp3".to_string());
    let mut resp = serve_file_range(&path, &headers).await?;
    if let Ok(val) = HeaderValue::from_str(&format!("attachment; filename=\"{filename}\"")) {
        resp.headers_mut().insert(header::CONTENT_DISPOSITION, val);
    }
    Ok(resp)
}
