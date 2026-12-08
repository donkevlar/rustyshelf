use crate::state::{AdminUser, ApiError, AppState};
use axum::extract::{Path, State};
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use chrono::Utc;
use rustyshelf_core::AppError;
use rustyshelf_media::serve_file_range;
use serde::Deserialize;
use serde_json::{json, Value};
use sqlx::Row;
use std::path::PathBuf;

fn xml_escape(raw: &str) -> String {
    raw.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

fn is_valid_feed_slug(slug: &str) -> bool {
    !slug.is_empty()
        && slug.len() <= 128
        && slug
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

/// `GET /api/feeds` — List all open RSS feeds (admin).
pub async fn list_feeds(
    State(state): State<AppState>,
    AdminUser(_): AdminUser,
) -> Result<Json<Value>, ApiError> {
    let rows = sqlx::query(
        r#"SELECT id, slug, entityType, entityId, serverAddress, feedURL, imageURL, siteURL,
                  title, description, author, language, ownerName, ownerEmail, explicit, preventIndexing,
                  userId, createdAt, updatedAt
           FROM feeds
           ORDER BY createdAt DESC"#,
    )
    .fetch_all(state.db.read_pool())
    .await
    .map_err(|e| ApiError(AppError::Database(e.to_string())))?;

    let feeds: Vec<Value> = rows
        .into_iter()
        .map(|r| {
            json!({
                "id": r.try_get::<String, _>("id").unwrap_or_default(),
                "slug": r.try_get::<String, _>("slug").unwrap_or_default(),
                "entityType": r.try_get::<String, _>("entityType").unwrap_or_else(|_| "libraryItem".into()),
                "entityId": r.try_get::<String, _>("entityId").unwrap_or_default(),
                "serverAddress": r.try_get::<Option<String>, _>("serverAddress").ok().flatten(),
                "feedUrl": r.try_get::<Option<String>, _>("feedURL").ok().flatten(),
                "imageUrl": r.try_get::<Option<String>, _>("imageURL").ok().flatten(),
                "siteUrl": r.try_get::<Option<String>, _>("siteURL").ok().flatten(),
                "meta": {
                    "title": r.try_get::<String, _>("title").unwrap_or_default(),
                    "description": r.try_get::<Option<String>, _>("description").ok().flatten().unwrap_or_default(),
                    "author": r.try_get::<Option<String>, _>("author").ok().flatten().unwrap_or_default(),
                    "language": r.try_get::<Option<String>, _>("language").ok().flatten().unwrap_or_else(|| "en".into()),
                    "ownerName": r.try_get::<Option<String>, _>("ownerName").ok().flatten(),
                    "ownerEmail": r.try_get::<Option<String>, _>("ownerEmail").ok().flatten(),
                    "explicit": r.try_get::<i64, _>("explicit").unwrap_or(0) != 0,
                    "preventIndexing": r.try_get::<i64, _>("preventIndexing").unwrap_or(1) != 0,
                },
                "userId": r.try_get::<Option<String>, _>("userId").ok().flatten(),
                "createdAt": r.try_get::<Option<String>, _>("createdAt").ok().flatten(),
                "updatedAt": r.try_get::<Option<String>, _>("updatedAt").ok().flatten(),
            })
        })
        .collect();

    Ok(Json(json!({ "feeds": feeds })))
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct OpenFeedMetadataDetails {
    #[serde(default = "default_true")]
    pub prevent_indexing: bool,
    pub owner_name: Option<String>,
    pub owner_email: Option<String>,
}

fn default_true() -> bool {
    true
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OpenFeedPayload {
    pub server_address: String,
    pub slug: String,
    #[serde(default)]
    pub metadata_details: OpenFeedMetadataDetails,
}

/// `POST /api/feeds/item/{id}/open` — Open a public RSS feed for a library item (admin).
pub async fn open_item_feed(
    State(state): State<AppState>,
    AdminUser(admin): AdminUser,
    Path(item_id): Path<String>,
    Json(payload): Json<OpenFeedPayload>,
) -> Result<Json<Value>, ApiError> {
    let slug = payload.slug.trim();
    if !is_valid_feed_slug(slug) {
        return Err(ApiError(AppError::BadRequest(
            "Invalid RSS feed slug (use letters, numbers, '-' or '_')".to_string(),
        )));
    }
    let existing: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM feeds WHERE slug = ?")
        .bind(slug)
        .fetch_one(state.db.read_pool())
        .await
        .map_err(|e| ApiError(AppError::Database(e.to_string())))?;
    if existing > 0 {
        return Err(ApiError(AppError::Conflict(
            "RSS feed slug is already in use".to_string(),
        )));
    }

    let item = state
        .db
        .get_item_expanded_by_id(&item_id)
        .await?
        .ok_or_else(|| ApiError(AppError::NotFound("Library item not found".to_string())))?;

    let server_addr = payload
        .server_address
        .trim()
        .trim_end_matches('/')
        .to_string();
    let feed_url = format!("{server_addr}/feed/{slug}");
    let image_url = format!("{server_addr}/feed/{slug}/cover");
    let site_url = format!("{server_addr}/item/{item_id}");

    let title = item
        .pointer("/media/metadata/title")
        .and_then(|v| v.as_str())
        .unwrap_or("Audiobook")
        .to_string();
    let description = item
        .pointer("/media/metadata/description")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let author = item
        .pointer("/media/metadata/authorName")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let language = item
        .pointer("/media/metadata/language")
        .and_then(|v| v.as_str())
        .unwrap_or("en")
        .to_string();
    let explicit = item
        .pointer("/media/metadata/explicit")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);

    let feed_id = uuid::Uuid::new_v4().to_string();
    let now = Utc::now().to_rfc3339();
    let pub_date = Utc::now().to_rfc2822();

    let mut tx = state
        .db
        .write_pool()
        .begin()
        .await
        .map_err(|e| ApiError(AppError::Database(e.to_string())))?;

    sqlx::query(
        r#"INSERT INTO feeds
           (id, slug, entityType, entityId, serverAddress, feedURL, imageURL, siteURL,
            title, description, author, podcastType, language, ownerName, ownerEmail,
            explicit, preventIndexing, meta, userId, createdAt, updatedAt)
           VALUES (?, ?, 'libraryItem', ?, ?, ?, ?, ?, ?, ?, ?, 'episodic', ?, ?, ?, ?, ?, '{}', ?, ?, ?)"#,
    )
    .bind(&feed_id)
    .bind(slug)
    .bind(&item_id)
    .bind(&server_addr)
    .bind(&feed_url)
    .bind(&image_url)
    .bind(&site_url)
    .bind(&title)
    .bind(&description)
    .bind(&author)
    .bind(&language)
    .bind(&payload.metadata_details.owner_name)
    .bind(&payload.metadata_details.owner_email)
    .bind(if explicit { 1i64 } else { 0i64 })
    .bind(if payload.metadata_details.prevent_indexing { 1i64 } else { 0i64 })
    .bind(&admin.id)
    .bind(&now)
    .bind(&now)
    .execute(&mut *tx)
    .await
    .map_err(|e| ApiError(AppError::Database(e.to_string())))?;

    if let Some(af_arr) = item.pointer("/media/audioFiles").and_then(|v| v.as_array()) {
        for (i, af) in af_arr.iter().enumerate() {
            if af.get("exclude").and_then(|v| v.as_bool()).unwrap_or(false) {
                continue;
            }
            let Some(file_path) = af.pointer("/metadata/path").and_then(|v| v.as_str()) else {
                continue;
            };
            let ep_id = uuid::Uuid::new_v4().to_string();
            let filename = af
                .pointer("/metadata/filename")
                .and_then(|v| v.as_str())
                .unwrap_or("track.mp3");
            let ep_title = format!("{title} - Part {}", i + 1);
            let enc_url = format!("{server_addr}/feed/{slug}/item/{ep_id}/{filename}");
            let enc_type = af
                .get("mimeType")
                .and_then(|v| v.as_str())
                .unwrap_or("audio/mpeg");
            let enc_size = af
                .pointer("/metadata/size")
                .and_then(|v| v.as_i64())
                .unwrap_or_else(|| {
                    std::fs::metadata(file_path)
                        .map(|m| m.len() as i64)
                        .unwrap_or(0)
                });
            let duration = af.get("duration").and_then(|v| v.as_f64()).unwrap_or(0.0);

            sqlx::query(
                r#"INSERT INTO feedEpisodes
                   (id, title, author, description, siteURL, enclosureURL, enclosureType, enclosureSize,
                    pubDate, episode, duration, filePath, explicit, feedId, createdAt, updatedAt)
                   VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)"#,
            )
            .bind(&ep_id)
            .bind(&ep_title)
            .bind(&author)
            .bind(&description)
            .bind(&site_url)
            .bind(&enc_url)
            .bind(enc_type)
            .bind(enc_size)
            .bind(&pub_date)
            .bind((i + 1).to_string())
            .bind(duration)
            .bind(file_path)
            .bind(if explicit { 1i64 } else { 0i64 })
            .bind(&feed_id)
            .bind(&now)
            .bind(&now)
            .execute(&mut *tx)
            .await
            .map_err(|e| ApiError(AppError::Database(e.to_string())))?;
        }
    }

    tx.commit()
        .await
        .map_err(|e| ApiError(AppError::Database(e.to_string())))?;

    let feed_obj = json!({
        "id": feed_id,
        "slug": slug,
        "entityType": "libraryItem",
        "entityId": item_id,
        "feedUrl": feed_url,
        "imageUrl": image_url,
        "siteUrl": site_url,
        "meta": {
            "title": title,
            "description": description,
            "author": author,
            "language": language,
            "explicit": explicit,
            "preventIndexing": payload.metadata_details.prevent_indexing,
        }
    });
    state.socket.admin_emitter("rss_feed_open", &feed_obj);
    Ok(Json(json!({ "feed": feed_obj })))
}

/// `POST /api/feeds/{id}/close` — Close and remove an open RSS feed (admin).
pub async fn close_feed(
    State(state): State<AppState>,
    AdminUser(_): AdminUser,
    Path(id): Path<String>,
) -> Result<StatusCode, ApiError> {
    let mut tx = state
        .db
        .write_pool()
        .begin()
        .await
        .map_err(|e| ApiError(AppError::Database(e.to_string())))?;
    sqlx::query("DELETE FROM feedEpisodes WHERE feedId = ?")
        .bind(&id)
        .execute(&mut *tx)
        .await
        .map_err(|e| ApiError(AppError::Database(e.to_string())))?;
    let res = sqlx::query("DELETE FROM feeds WHERE id = ?")
        .bind(&id)
        .execute(&mut *tx)
        .await
        .map_err(|e| ApiError(AppError::Database(e.to_string())))?;
    tx.commit()
        .await
        .map_err(|e| ApiError(AppError::Database(e.to_string())))?;

    if res.rows_affected() == 0 {
        return Err(ApiError(AppError::NotFound(
            "RSS feed not found".to_string(),
        )));
    }
    state
        .socket
        .admin_emitter("rss_feed_closed", &json!({ "id": id }));
    Ok(StatusCode::OK)
}

/// `GET /feed/{slug}` — Public RSS 2.0 + iTunes XML feed.
pub async fn get_public_rss_feed(
    State(state): State<AppState>,
    Path(slug): Path<String>,
) -> Result<Response, ApiError> {
    let feed = sqlx::query(
        r#"SELECT id, title, description, author, language, siteURL, imageURL,
                  ownerName, ownerEmail, explicit, preventIndexing
           FROM feeds WHERE slug = ?"#,
    )
    .bind(&slug)
    .fetch_optional(state.db.read_pool())
    .await
    .map_err(|e| ApiError(AppError::Database(e.to_string())))?
    .ok_or_else(|| ApiError(AppError::NotFound("RSS feed not found".to_string())))?;

    let feed_id: String = feed.try_get("id").unwrap_or_default();
    let title: String = feed.try_get("title").unwrap_or_default();
    let description: String = feed
        .try_get::<Option<String>, _>("description")
        .ok()
        .flatten()
        .unwrap_or_default();
    let author: String = feed
        .try_get::<Option<String>, _>("author")
        .ok()
        .flatten()
        .unwrap_or_default();
    let language: String = feed
        .try_get::<Option<String>, _>("language")
        .ok()
        .flatten()
        .unwrap_or_else(|| "en".into());
    let site_url: String = feed
        .try_get::<Option<String>, _>("siteURL")
        .ok()
        .flatten()
        .unwrap_or_default();
    let image_url: String = feed
        .try_get::<Option<String>, _>("imageURL")
        .ok()
        .flatten()
        .unwrap_or_default();
    let explicit = feed.try_get::<i64, _>("explicit").unwrap_or(0) != 0;
    let prevent_indexing = feed.try_get::<i64, _>("preventIndexing").unwrap_or(1) != 0;

    let episodes = sqlx::query(
        r#"SELECT id, title, author, description, enclosureURL, enclosureType, enclosureSize,
                  pubDate, duration, explicit
           FROM feedEpisodes WHERE feedId = ? ORDER BY createdAt ASC"#,
    )
    .bind(&feed_id)
    .fetch_all(state.db.read_pool())
    .await
    .map_err(|e| ApiError(AppError::Database(e.to_string())))?;

    let mut xml = String::from(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<rss version="2.0" xmlns:itunes="http://www.itunes.com/dtds/podcast-1.0.dtd">
  <channel>
"#,
    );
    xml.push_str(&format!("    <title>{}</title>\n", xml_escape(&title)));
    xml.push_str(&format!("    <link>{}</link>\n", xml_escape(&site_url)));
    xml.push_str(&format!(
        "    <description>{}</description>\n",
        xml_escape(&description)
    ));
    xml.push_str(&format!(
        "    <language>{}</language>\n",
        xml_escape(&language)
    ));
    xml.push_str(&format!(
        "    <itunes:author>{}</itunes:author>\n",
        xml_escape(&author)
    ));
    xml.push_str(&format!(
        "    <itunes:explicit>{}</itunes:explicit>\n",
        if explicit { "true" } else { "false" }
    ));
    if prevent_indexing {
        xml.push_str("    <itunes:block>yes</itunes:block>\n");
    }
    if !image_url.is_empty() {
        xml.push_str(&format!(
            "    <itunes:image href=\"{}\" />\n",
            xml_escape(&image_url)
        ));
    }

    for ep in episodes {
        let ep_id: String = ep.try_get("id").unwrap_or_default();
        let ep_title: String = ep.try_get("title").unwrap_or_default();
        let ep_desc: String = ep
            .try_get::<Option<String>, _>("description")
            .ok()
            .flatten()
            .unwrap_or_default();
        let enc_url: String = ep.try_get("enclosureURL").unwrap_or_default();
        let enc_type: String = ep
            .try_get::<Option<String>, _>("enclosureType")
            .ok()
            .flatten()
            .unwrap_or_else(|| "audio/mpeg".into());
        let enc_size: i64 = ep
            .try_get::<Option<i64>, _>("enclosureSize")
            .ok()
            .flatten()
            .unwrap_or(0);
        let pub_date: String = ep
            .try_get::<Option<String>, _>("pubDate")
            .ok()
            .flatten()
            .unwrap_or_default();
        let duration: f64 = ep
            .try_get::<Option<f64>, _>("duration")
            .ok()
            .flatten()
            .unwrap_or(0.0);

        xml.push_str("    <item>\n");
        xml.push_str(&format!("      <title>{}</title>\n", xml_escape(&ep_title)));
        xml.push_str(&format!(
            "      <guid isPermaLink=\"false\">{}</guid>\n",
            xml_escape(&ep_id)
        ));
        xml.push_str(&format!(
            "      <description>{}</description>\n",
            xml_escape(&ep_desc)
        ));
        if !pub_date.is_empty() {
            xml.push_str(&format!(
                "      <pubDate>{}</pubDate>\n",
                xml_escape(&pub_date)
            ));
        }
        xml.push_str(&format!(
            "      <enclosure url=\"{}\" length=\"{}\" type=\"{}\" />\n",
            xml_escape(&enc_url),
            enc_size.max(0),
            xml_escape(&enc_type)
        ));
        xml.push_str(&format!(
            "      <itunes:duration>{}</itunes:duration>\n",
            duration.round() as u64
        ));
        xml.push_str("    </item>\n");
    }

    xml.push_str("  </channel>\n</rss>\n");

    let mut resp = xml.into_response();
    resp.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/rss+xml; charset=utf-8"),
    );
    Ok(resp)
}

/// `GET /feed/{slug}/item/{episode_id}/{filename}` — Public HTTP 206 Range stream for an RSS feed episode.
pub async fn stream_feed_episode(
    State(state): State<AppState>,
    Path((slug, episode_id, _filename)): Path<(String, String, String)>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    let file_path: Option<String> = sqlx::query_scalar(
        r#"SELECT fe.filePath
           FROM feedEpisodes fe
           JOIN feeds f ON f.id = fe.feedId
           WHERE f.slug = ? AND fe.id = ?"#,
    )
    .bind(&slug)
    .bind(&episode_id)
    .fetch_optional(state.db.read_pool())
    .await
    .map_err(|e| ApiError(AppError::Database(e.to_string())))?
    .flatten();

    let Some(path_str) = file_path.filter(|s| !s.is_empty()) else {
        return Err(ApiError(AppError::NotFound(
            "Feed episode audio file not found".to_string(),
        )));
    };
    Ok(serve_file_range(&PathBuf::from(path_str), &headers).await?)
}

/// `GET /feed/{slug}/cover` — Public cover image for an RSS feed.
pub async fn get_feed_cover(
    State(state): State<AppState>,
    Path(slug): Path<String>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    let entity_id: Option<String> = sqlx::query_scalar("SELECT entityId FROM feeds WHERE slug = ?")
        .bind(&slug)
        .fetch_optional(state.db.read_pool())
        .await
        .map_err(|e| ApiError(AppError::Database(e.to_string())))?;

    let Some(item_id) = entity_id else {
        return Err(ApiError(AppError::NotFound(
            "RSS feed not found".to_string(),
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
        return Err(ApiError(AppError::NotFound(
            "Feed cover not found".to_string(),
        )));
    };
    Ok(serve_file_range(&PathBuf::from(path_str), &headers).await?)
}
