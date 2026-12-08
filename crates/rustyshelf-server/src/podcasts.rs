use crate::notifications::spawn_notification_event;
use crate::state::{AdminUser, ApiError, AppState};
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::Json;
use chrono::Utc;
use rustyshelf_core::validation::sanitize_description;
use rustyshelf_core::AppError;
use rustyshelf_media::probe_audio_file;
use rustyshelf_scanner::path_safety::to_posix_string;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sqlx::Row;
use std::collections::HashMap;
use std::path::PathBuf;
use std::time::Duration;
use url::Url;

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct ParsedRssEpisode {
    pub title: String,
    pub subtitle: Option<String>,
    pub description: Option<String>,
    pub pub_date: Option<String>,
    pub season: Option<String>,
    pub episode: Option<String>,
    pub episode_type: Option<String>,
    pub enclosure_url: String,
    pub enclosure_type: Option<String>,
    pub enclosure_length: Option<u64>,
    pub duration: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct ParsedPodcastFeed {
    pub title: String,
    pub author: Option<String>,
    pub description: Option<String>,
    pub image_url: Option<String>,
    pub language: Option<String>,
    pub explicit: bool,
    pub categories: Vec<String>,
    pub episodes: Vec<ParsedRssEpisode>,
}

/// Parse a standard RSS 2.0 / iTunes podcast XML feed using `roxmltree`.
pub fn parse_podcast_rss_xml(xml: &str) -> Result<ParsedPodcastFeed, AppError> {
    let doc = roxmltree::Document::parse(xml)
        .map_err(|e| AppError::BadRequest(format!("Invalid RSS XML: {e}")))?;

    let channel = doc
        .descendants()
        .find(|n| n.is_element() && n.tag_name().name() == "channel")
        .ok_or_else(|| AppError::BadRequest("RSS XML missing <channel> element".to_string()))?;

    let child_text = |parent: roxmltree::Node<'_, '_>, name: &str| -> Option<String> {
        parent
            .children()
            .find(|n| n.is_element() && n.tag_name().name() == name)
            .and_then(|n| n.text())
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
    };

    let title = child_text(channel, "title").unwrap_or_else(|| "Untitled Podcast".to_string());
    let author = child_text(channel, "author");
    let description = sanitize_description(child_text(channel, "description").as_deref());
    let language = child_text(channel, "language");
    let explicit = child_text(channel, "explicit")
        .map(|s| {
            matches!(
                s.to_ascii_lowercase().as_str(),
                "yes" | "true" | "1" | "explicit"
            )
        })
        .unwrap_or(false);

    let image_url = channel
        .children()
        .find(|n| n.is_element() && n.tag_name().name() == "image")
        .and_then(|n| {
            n.attribute("href")
                .map(str::to_string)
                .or_else(|| child_text(n, "url"))
        });

    let categories: Vec<String> = channel
        .children()
        .filter(|n| n.is_element() && n.tag_name().name() == "category")
        .filter_map(|n| {
            n.attribute("text")
                .map(str::to_string)
                .or_else(|| n.text().map(|s| s.trim().to_string()))
        })
        .filter(|s| !s.is_empty())
        .collect();

    let mut episodes = Vec::new();
    for item in channel
        .children()
        .filter(|n| n.is_element() && n.tag_name().name() == "item")
    {
        let Some(enc) = item
            .children()
            .find(|n| n.is_element() && n.tag_name().name() == "enclosure")
        else {
            continue;
        };
        let Some(enc_url) = enc.attribute("url").filter(|s| !s.trim().is_empty()) else {
            continue;
        };
        let ep_title = child_text(item, "title").unwrap_or_else(|| "Untitled Episode".to_string());
        episodes.push(ParsedRssEpisode {
            title: ep_title,
            subtitle: child_text(item, "subtitle"),
            description: sanitize_description(child_text(item, "description").as_deref()),
            pub_date: child_text(item, "pubDate"),
            season: child_text(item, "season"),
            episode: child_text(item, "episode"),
            episode_type: child_text(item, "episodeType"),
            enclosure_url: enc_url.trim().to_string(),
            enclosure_type: enc.attribute("type").map(str::to_string),
            enclosure_length: enc.attribute("length").and_then(|s| s.parse::<u64>().ok()),
            duration: child_text(item, "duration"),
        });
    }

    Ok(ParsedPodcastFeed {
        title,
        author,
        description,
        image_url,
        language,
        explicit,
        categories,
        episodes,
    })
}

fn validate_http_url(raw: &str) -> Result<Url, AppError> {
    let parsed =
        Url::parse(raw.trim()).map_err(|_| AppError::BadRequest("Invalid feed URL".to_string()))?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err(AppError::BadRequest(
            "Feed URL must use http or https".to_string(),
        ));
    }
    Ok(parsed)
}

fn sanitize_path_name(raw: &str) -> String {
    let cleaned: String = raw
        .trim()
        .chars()
        .map(|c| match c {
            '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|' | '\0' => '_',
            _ => c,
        })
        .collect();
    let trimmed = cleaned.trim().trim_matches('.');
    if trimmed.is_empty() {
        "podcast".to_string()
    } else {
        trimmed.to_string()
    }
}

async fn fetch_rss_feed(url: &str) -> Result<ParsedPodcastFeed, AppError> {
    let parsed = validate_http_url(url)?;
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(15))
        .user_agent("RustyShelf/0.1")
        .build()
        .map_err(|e| AppError::Internal(e.to_string()))?;
    let resp = client
        .get(parsed)
        .send()
        .await
        .map_err(|e| AppError::BadRequest(format!("Failed fetching RSS feed: {e}")))?;
    if !resp.status().is_success() {
        return Err(AppError::BadRequest(format!(
            "RSS feed returned HTTP {}",
            resp.status()
        )));
    }
    let xml = resp
        .text()
        .await
        .map_err(|e| AppError::BadRequest(format!("Failed reading RSS feed body: {e}")))?;
    parse_podcast_rss_xml(&xml)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GetFeedPayload {
    pub rss_feed: String,
}

/// `POST /api/podcasts/feed` — Fetch and parse an external podcast RSS feed (admin).
pub async fn fetch_podcast_feed_endpoint(
    AdminUser(_): AdminUser,
    Json(payload): Json<GetFeedPayload>,
) -> Result<Json<Value>, ApiError> {
    let parsed = fetch_rss_feed(&payload.rss_feed).await?;
    Ok(Json(json!({
        "podcast": {
            "metadata": {
                "title": parsed.title,
                "author": parsed.author,
                "description": parsed.description,
                "feedUrl": payload.rss_feed,
                "imageUrl": parsed.image_url,
                "language": parsed.language,
                "explicit": parsed.explicit,
                "categories": parsed.categories,
            },
            "episodes": parsed.episodes,
        }
    })))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreatePodcastPayload {
    pub path: Option<String>,
    pub folder_id: String,
    pub library_id: String,
    pub media: Value,
    #[serde(default)]
    pub auto_download_episodes: bool,
    pub auto_download_schedule: Option<String>,
}

/// `POST /api/podcasts` — Create a new podcast item in a podcast library (admin).
pub async fn create_podcast_endpoint(
    State(state): State<AppState>,
    AdminUser(_): AdminUser,
    Json(payload): Json<CreatePodcastPayload>,
) -> Result<Json<Value>, ApiError> {
    let lib = state
        .db
        .find_library_by_id(&payload.library_id)
        .await?
        .ok_or_else(|| ApiError(AppError::NotFound("Library not found".to_string())))?;
    let folder = lib
        .folders
        .iter()
        .find(|f| f.id == payload.folder_id)
        .ok_or_else(|| ApiError(AppError::NotFound("Library folder not found".to_string())))?;

    let md = payload.media.get("metadata").unwrap_or(&payload.media);
    let title = md
        .get("title")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            ApiError(AppError::BadRequest(
                "Podcast title is required".to_string(),
            ))
        })?;
    let author = md
        .get("author")
        .and_then(|v| v.as_str())
        .map(str::to_string);
    let description = sanitize_description(md.get("description").and_then(|v| v.as_str()));
    let feed_url = md
        .get("feedUrl")
        .and_then(|v| v.as_str())
        .map(str::to_string);
    let image_url = md
        .get("imageUrl")
        .and_then(|v| v.as_str())
        .map(str::to_string);
    let language = md
        .get("language")
        .and_then(|v| v.as_str())
        .map(str::to_string);
    let explicit = md
        .get("explicit")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let genres_json = md
        .get("genres")
        .or_else(|| md.get("categories"))
        .map(|v| v.to_string())
        .unwrap_or_else(|| "[]".to_string());

    let folder_name = sanitize_path_name(title);
    let item_path = payload
        .path
        .filter(|s| !s.trim().is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(&folder.full_path).join(&folder_name));
    std::fs::create_dir_all(&item_path).map_err(|e| ApiError(AppError::Internal(e.to_string())))?;

    let podcast_id = uuid::Uuid::new_v4().to_string();
    let item_id = uuid::Uuid::new_v4().to_string();
    let now = Utc::now().to_rfc3339();

    sqlx::query(
        r#"INSERT INTO podcasts
           (id, title, titleIgnorePrefix, author, feedURL, imageURL, description, language, explicit,
            autoDownloadEpisodes, autoDownloadSchedule, tags, genres, createdAt, updatedAt)
           VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, '[]', ?, ?, ?)"#,
    )
    .bind(&podcast_id)
    .bind(title)
    .bind(title)
    .bind(&author)
    .bind(&feed_url)
    .bind(&image_url)
    .bind(&description)
    .bind(&language)
    .bind(if explicit { 1i64 } else { 0i64 })
    .bind(if payload.auto_download_episodes { 1i64 } else { 0i64 })
    .bind(&payload.auto_download_schedule)
    .bind(&genres_json)
    .bind(&now)
    .bind(&now)
    .execute(state.db.write_pool())
    .await
    .map_err(|e| ApiError(AppError::Database(e.to_string())))?;

    sqlx::query(
        r#"INSERT INTO libraryItems
           (id, isFile, isMissing, isInvalid, path, relPath, mediaId, mediaType, libraryId, libraryFolderId,
            libraryFiles, extraData, title, titleIgnorePrefix, authorNamesFirstLast, createdAt, updatedAt)
           VALUES (?, 0, 0, 0, ?, ?, ?, 'podcast', ?, ?, '[]', '{}', ?, ?, ?, ?, ?)"#,
    )
    .bind(&item_id)
    .bind(to_posix_string(&item_path))
    .bind(&folder_name)
    .bind(&podcast_id)
    .bind(&payload.library_id)
    .bind(&payload.folder_id)
    .bind(title)
    .bind(title)
    .bind(author.as_deref().unwrap_or(""))
    .bind(&now)
    .bind(&now)
    .execute(state.db.write_pool())
    .await
    .map_err(|e| ApiError(AppError::Database(e.to_string())))?;

    let created = json!({
        "id": item_id,
        "libraryId": payload.library_id,
        "folderId": payload.folder_id,
        "path": to_posix_string(&item_path),
        "relPath": folder_name,
        "mediaType": "podcast",
        "media": {
            "id": podcast_id,
            "metadata": {
                "title": title,
                "author": author,
                "description": description,
                "feedUrl": feed_url,
                "imageUrl": image_url,
                "language": language,
                "explicit": explicit,
            },
            "episodes": []
        }
    });
    state.socket.emitter("item_added", &created);
    Ok(Json(created))
}

/// `GET /api/podcasts/{id}/checknew` — Check podcast RSS feed for undownloaded episodes (admin).
pub async fn check_new_episodes_endpoint(
    State(state): State<AppState>,
    AdminUser(_): AdminUser,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    let row = sqlx::query(
        r#"SELECT p.id as podcastId, p.feedURL
           FROM libraryItems li
           JOIN podcasts p ON p.id = li.mediaId
           WHERE li.id = ? AND li.mediaType = 'podcast'"#,
    )
    .bind(&id)
    .fetch_optional(state.db.read_pool())
    .await
    .map_err(|e| ApiError(AppError::Database(e.to_string())))?
    .ok_or_else(|| ApiError(AppError::NotFound("Podcast not found".to_string())))?;

    let podcast_id: String = row.try_get("podcastId").unwrap_or_default();
    let feed_url: String = row
        .try_get::<Option<String>, _>("feedURL")
        .ok()
        .flatten()
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| ApiError(AppError::BadRequest("Podcast has no feedURL".to_string())))?;

    let parsed = fetch_rss_feed(&feed_url).await?;
    let existing_titles: Vec<String> =
        sqlx::query_scalar("SELECT LOWER(title) FROM podcastEpisodes WHERE podcastId = ?")
            .bind(&podcast_id)
            .fetch_all(state.db.read_pool())
            .await
            .map_err(|e| ApiError(AppError::Database(e.to_string())))?;

    let new_eps: Vec<ParsedRssEpisode> = parsed
        .episodes
        .into_iter()
        .filter(|ep| !existing_titles.contains(&ep.title.to_ascii_lowercase()))
        .collect();

    Ok(Json(json!({ "episodes": new_eps })))
}

/// `POST /api/podcasts/{id}/download-episodes` — Download selected RSS episodes into the podcast folder (admin).
pub async fn download_podcast_episodes_endpoint(
    State(state): State<AppState>,
    AdminUser(_): AdminUser,
    Path(id): Path<String>,
    Json(episodes): Json<Vec<ParsedRssEpisode>>,
) -> Result<StatusCode, ApiError> {
    let row = sqlx::query(
        r#"SELECT li.libraryId, li.path, p.id as podcastId, p.title as podcastTitle
           FROM libraryItems li
           JOIN podcasts p ON p.id = li.mediaId
           WHERE li.id = ? AND li.mediaType = 'podcast'"#,
    )
    .bind(&id)
    .fetch_optional(state.db.read_pool())
    .await
    .map_err(|e| ApiError(AppError::Database(e.to_string())))?
    .ok_or_else(|| ApiError(AppError::NotFound("Podcast not found".to_string())))?;

    let lib_id: String = row.try_get("libraryId").unwrap_or_default();
    let item_path = PathBuf::from(row.try_get::<String, _>("path").unwrap_or_default());
    let podcast_id: String = row.try_get("podcastId").unwrap_or_default();
    let podcast_title: String = row.try_get("podcastTitle").unwrap_or_default();

    let bg_state = state.clone();
    tokio::spawn(async move {
        let Ok(client) = reqwest::Client::builder()
            .timeout(Duration::from_secs(120))
            .user_agent("RustyShelf/0.1")
            .build()
        else {
            return;
        };

        for ep in episodes {
            let Ok(url) = validate_http_url(&ep.enclosure_url) else {
                continue;
            };
            let Ok(resp) = client.get(url).send().await else {
                continue;
            };
            if !resp.status().is_success() {
                continue;
            }
            let Ok(bytes) = resp.bytes().await else {
                continue;
            };
            let filename = format!("{}.mp3", sanitize_path_name(&ep.title));
            let dest = item_path.join(&filename);
            if tokio::fs::write(&dest, &bytes).await.is_err() {
                continue;
            }

            let duration = probe_audio_file(&dest).map(|p| p.duration).unwrap_or(0.0);
            let ep_id = uuid::Uuid::new_v4().to_string();
            let now = Utc::now().to_rfc3339();
            let audio_file = json!({
                "duration": duration,
                "metadata": {
                    "filename": filename,
                    "path": to_posix_string(&dest),
                    "size": bytes.len(),
                }
            });
            let enclosure = json!({
                "url": ep.enclosure_url,
                "type": ep.enclosure_type.unwrap_or_else(|| "audio/mpeg".into()),
                "length": ep.enclosure_length.unwrap_or(bytes.len() as u64),
            });

            let _ = sqlx::query(
                r#"INSERT INTO podcastEpisodes
                   (id, season, episode, episodeType, title, subtitle, description, pubDate,
                    enclosure, audioFile, chapters, podcastId, createdAt, updatedAt)
                   VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, '[]', ?, ?, ?)"#,
            )
            .bind(&ep_id)
            .bind(&ep.season)
            .bind(&ep.episode)
            .bind(&ep.episode_type)
            .bind(&ep.title)
            .bind(&ep.subtitle)
            .bind(&ep.description)
            .bind(&ep.pub_date)
            .bind(enclosure.to_string())
            .bind(audio_file.to_string())
            .bind(&podcast_id)
            .bind(&now)
            .bind(&now)
            .execute(bg_state.db.write_pool())
            .await;

            let mut vars = HashMap::new();
            vars.insert("libraryName".into(), "Podcasts".into());
            vars.insert("podcastTitle".into(), podcast_title.clone());
            vars.insert("episodeTitle".into(), ep.title.clone());
            spawn_notification_event(
                bg_state.clone(),
                "onPodcastEpisodeDownloaded",
                Some(lib_id.clone()),
                vars,
            );
        }
    });

    Ok(StatusCode::OK)
}

#[derive(Deserialize, Default)]
pub struct DeleteEpisodeQuery {
    pub hard: Option<String>,
}

/// `DELETE /api/podcasts/{id}/episode/{episode_id}` — Remove a podcast episode (admin).
pub async fn delete_podcast_episode_endpoint(
    State(state): State<AppState>,
    AdminUser(_): AdminUser,
    Path((_id, episode_id)): Path<(String, String)>,
    Query(query): Query<DeleteEpisodeQuery>,
) -> Result<StatusCode, ApiError> {
    if query.hard.as_deref() == Some("1") {
        if let Ok(Some(af_raw)) = sqlx::query_scalar::<_, Option<String>>(
            "SELECT audioFile FROM podcastEpisodes WHERE id = ?",
        )
        .bind(&episode_id)
        .fetch_optional(state.db.read_pool())
        .await
        {
            if let Some(path_str) = af_raw
                .and_then(|s| serde_json::from_str::<Value>(&s).ok())
                .and_then(|v| {
                    v.pointer("/metadata/path")
                        .and_then(|p| p.as_str())
                        .map(str::to_string)
                })
            {
                let _ = tokio::fs::remove_file(path_str).await;
            }
        }
    }

    let res = sqlx::query("DELETE FROM podcastEpisodes WHERE id = ?")
        .bind(&episode_id)
        .execute(state.db.write_pool())
        .await
        .map_err(|e| ApiError(AppError::Database(e.to_string())))?;
    if res.rows_affected() == 0 {
        return Err(ApiError(AppError::NotFound(
            "Podcast episode not found".to_string(),
        )));
    }
    Ok(StatusCode::OK)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_standard_itunes_podcast_rss_xml() {
        let xml = r#"<?xml version="1.0" encoding="UTF-8"?>
        <rss version="2.0" xmlns:itunes="http://www.itunes.com/dtds/podcast-1.0.dtd">
          <channel>
            <title>Rusty Cast</title>
            <itunes:author>Jane Dev</itunes:author>
            <description><![CDATA[<p>Systems audio</p><script>bad()</script>]]></description>
            <language>en-us</language>
            <itunes:explicit>no</itunes:explicit>
            <itunes:image href="https://example.com/cover.jpg" />
            <itunes:category text="Technology" />
            <item>
              <title>Episode 1: Ownership</title>
              <pubDate>Mon, 07 Dec 2026 12:00:00 GMT</pubDate>
              <itunes:season>1</itunes:season>
              <itunes:episode>1</itunes:episode>
              <enclosure url="https://example.com/ep1.mp3" length="123456" type="audio/mpeg" />
            </item>
          </channel>
        </rss>"#;

        let parsed = parse_podcast_rss_xml(xml).unwrap();
        assert_eq!(parsed.title, "Rusty Cast");
        assert_eq!(parsed.author.as_deref(), Some("Jane Dev"));
        assert!(!parsed.explicit);
        assert_eq!(
            parsed.image_url.as_deref(),
            Some("https://example.com/cover.jpg")
        );
        assert!(!parsed.description.as_deref().unwrap().contains("<script>"));
        assert_eq!(parsed.episodes.len(), 1);
        assert_eq!(parsed.episodes[0].title, "Episode 1: Ownership");
        assert_eq!(
            parsed.episodes[0].enclosure_url,
            "https://example.com/ep1.mp3"
        );
    }
}
