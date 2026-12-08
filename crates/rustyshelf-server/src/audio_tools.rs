use crate::state::{AdminUser, ApiError, AppState};
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::Json;
use chrono::Utc;
use rustyshelf_core::AppError;
use rustyshelf_media::{
    embed_metadata_into_file, encode_m4b, AudioToolTask, BookChapterMeta, BookTagMetadata,
    EncodeM4bOptions,
};
use serde::Deserialize;
use serde_json::{json, Value};
use std::path::PathBuf;
use tracing::{info, warn};

fn extract_book_tag_metadata(item: &Value) -> BookTagMetadata {
    let md = item.pointer("/media/metadata").unwrap_or(&Value::Null);
    let authors: Vec<String> = md
        .get("authors")
        .and_then(|v| v.as_array())
        .map(|a| {
            a.iter()
                .filter_map(|x| x.get("name").and_then(|n| n.as_str()).map(str::to_string))
                .collect()
        })
        .unwrap_or_default();
    let narrators: Vec<String> = md
        .get("narrators")
        .and_then(|v| v.as_array())
        .map(|a| {
            a.iter()
                .filter_map(|x| x.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default();
    let genres: Vec<String> = md
        .get("genres")
        .and_then(|v| v.as_array())
        .map(|a| {
            a.iter()
                .filter_map(|x| x.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default();
    let series = md
        .get("series")
        .and_then(|v| v.as_array())
        .and_then(|a| a.first())
        .and_then(|s| s.get("name").and_then(|v| v.as_str()))
        .map(str::to_string);

    let chapters: Vec<BookChapterMeta> = item
        .pointer("/media/chapters")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .enumerate()
                .map(|(i, c)| BookChapterMeta {
                    id: c.get("id").and_then(|v| v.as_u64()).unwrap_or(i as u64) as usize,
                    start: c.get("start").and_then(|v| v.as_f64()).unwrap_or(0.0),
                    end: c.get("end").and_then(|v| v.as_f64()).unwrap_or(0.0),
                    title: c
                        .get("title")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_string(),
                })
                .collect()
        })
        .unwrap_or_default();

    BookTagMetadata {
        title: md
            .get("title")
            .and_then(|v| v.as_str())
            .unwrap_or("Audiobook")
            .to_string(),
        subtitle: md
            .get("subtitle")
            .and_then(|v| v.as_str())
            .map(str::to_string),
        author: if authors.is_empty() {
            None
        } else {
            Some(authors.join(", "))
        },
        narrator: if narrators.is_empty() {
            None
        } else {
            Some(narrators.join(", "))
        },
        publisher: md
            .get("publisher")
            .and_then(|v| v.as_str())
            .map(str::to_string),
        published_year: md
            .get("publishedYear")
            .and_then(|v| v.as_str())
            .map(str::to_string),
        description: md
            .get("description")
            .and_then(|v| v.as_str())
            .map(str::to_string),
        genres,
        isbn: md.get("isbn").and_then(|v| v.as_str()).map(str::to_string),
        asin: md.get("asin").and_then(|v| v.as_str()).map(str::to_string),
        series,
        chapters,
    }
}

fn extract_audio_paths(item: &Value) -> Vec<PathBuf> {
    item.pointer("/media/audioFiles")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter(|af| !af.get("exclude").and_then(|v| v.as_bool()).unwrap_or(false))
                .filter_map(|af| af.pointer("/metadata/path").and_then(|v| v.as_str()))
                .map(PathBuf::from)
                .collect()
        })
        .unwrap_or_default()
}

fn sanitize_filename(raw: &str) -> String {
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
        "audiobook".to_string()
    } else {
        trimmed.to_string()
    }
}

#[derive(Deserialize, Default)]
pub struct EncodeM4bQuery {
    pub bitrate: Option<String>,
    pub codec: Option<String>,
    pub channels: Option<u8>,
}

/// `POST /api/tools/item/{id}/encode-m4b` — Merge audiobook tracks into a single chapterized `.m4b` (admin).
pub async fn start_encode_m4b(
    State(state): State<AppState>,
    AdminUser(_): AdminUser,
    Path(id): Path<String>,
    Query(query): Query<EncodeM4bQuery>,
) -> Result<StatusCode, ApiError> {
    let item = state
        .db
        .get_item_expanded_by_id(&id)
        .await?
        .ok_or_else(|| ApiError(AppError::NotFound("Library item not found".to_string())))?;

    let input_files = extract_audio_paths(&item);
    if input_files.is_empty() {
        return Err(ApiError(AppError::BadRequest(
            "Book has no audio files to encode".to_string(),
        )));
    }
    let meta = extract_book_tag_metadata(&item);
    let cover_path = item
        .pointer("/media/coverPath")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .map(PathBuf::from);
    let item_dir = item
        .get("path")
        .and_then(|v| v.as_str())
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            input_files[0]
                .parent()
                .map(PathBuf::from)
                .unwrap_or_else(|| {
                    state
                        .config
                        .metadata_path
                        .join("cache")
                        .join("items")
                        .join(&id)
                })
        });
    let output_path = item_dir.join(format!("{}.m4b", sanitize_filename(&meta.title)));

    let task = AudioToolTask {
        id: uuid::Uuid::new_v4().to_string(),
        action: "encode-m4b".to_string(),
        title: format!("Encoding {}", meta.title),
        description: format!("Merging {} tracks into M4B", input_files.len()),
        error: None,
        show_success: true,
        library_item_id: id.clone(),
        data: json!({ "libraryItemId": id }),
        is_finished: false,
        is_failed: false,
        failed_message: None,
        started_at: Utc::now().timestamp_millis(),
        finished_at: None,
    };
    state.audio_tasks.start_task(task.clone())?;
    state.socket.admin_emitter("task_started", &json!(task));

    let opts = EncodeM4bOptions {
        bitrate: query.bitrate.unwrap_or_else(|| "64k".to_string()),
        codec: query.codec.unwrap_or_else(|| "aac".to_string()),
        channels: query.channels.unwrap_or(2),
    };
    let work_dir = state
        .config
        .metadata_path
        .join("cache")
        .join("items")
        .join(&id)
        .join("m4b-work");

    let bg_state = state.clone();
    tokio::spawn(async move {
        let res = encode_m4b(
            &input_files,
            &output_path,
            &meta,
            cover_path.as_deref(),
            &work_dir,
            &opts,
        )
        .await;
        if bg_state.audio_tasks.is_cancelled(&id) {
            return;
        }
        match res {
            Ok(()) => {
                info!(item_id = %id, output = %output_path.display(), "M4B merge completed");
                if let Some(done) = bg_state.audio_tasks.finish_task(&id, None, None) {
                    bg_state.socket.admin_emitter("task_finished", &json!(done));
                }
            }
            Err(e) => {
                warn!(item_id = %id, error = %e, "M4B merge failed");
                if let Some(done) = bg_state
                    .audio_tasks
                    .finish_task(&id, None, Some(e.to_string()))
                {
                    bg_state.socket.admin_emitter("task_finished", &json!(done));
                }
            }
        }
    });

    Ok(StatusCode::OK)
}

/// `DELETE /api/tools/item/{id}/encode-m4b` — Cancel an active M4B encode task (admin).
pub async fn cancel_encode_m4b(
    State(state): State<AppState>,
    AdminUser(_): AdminUser,
    Path(id): Path<String>,
) -> Result<StatusCode, ApiError> {
    if state.audio_tasks.cancel_task(&id) {
        state.socket.admin_emitter(
            "task_finished",
            &json!({ "libraryItemId": id, "isFinished": true, "isFailed": true, "failedMessage": "Cancelled by user" }),
        );
    }
    Ok(StatusCode::OK)
}

#[derive(Deserialize, Default)]
pub struct EmbedMetadataQuery {
    #[serde(default = "default_true")]
    pub backup: bool,
}

fn default_true() -> bool {
    true
}

/// `POST /api/tools/item/{id}/embed-metadata` — Embed book tags, chapters, and cover into audio files (admin).
pub async fn start_embed_metadata(
    State(state): State<AppState>,
    AdminUser(_): AdminUser,
    Path(id): Path<String>,
    Query(query): Query<EmbedMetadataQuery>,
) -> Result<StatusCode, ApiError> {
    let item = state
        .db
        .get_item_expanded_by_id(&id)
        .await?
        .ok_or_else(|| ApiError(AppError::NotFound("Library item not found".to_string())))?;

    let input_files = extract_audio_paths(&item);
    if input_files.is_empty() {
        return Err(ApiError(AppError::BadRequest(
            "Book has no audio files to embed metadata into".to_string(),
        )));
    }
    let meta = extract_book_tag_metadata(&item);
    let cover_path = item
        .pointer("/media/coverPath")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .map(PathBuf::from);

    let task = AudioToolTask {
        id: uuid::Uuid::new_v4().to_string(),
        action: "embed-metadata".to_string(),
        title: format!("Embedding metadata for {}", meta.title),
        description: format!("Updating {} audio file(s)", input_files.len()),
        error: None,
        show_success: true,
        library_item_id: id.clone(),
        data: json!({ "libraryItemId": id }),
        is_finished: false,
        is_failed: false,
        failed_message: None,
        started_at: Utc::now().timestamp_millis(),
        finished_at: None,
    };
    state.audio_tasks.start_task(task.clone())?;
    state.socket.admin_emitter("task_started", &json!(task));

    let work_dir = state
        .config
        .metadata_path
        .join("cache")
        .join("items")
        .join(&id)
        .join("embed-work");
    let backup_dir = if query.backup {
        Some(
            state
                .config
                .metadata_path
                .join("cache")
                .join("items")
                .join(&id)
                .join("backups"),
        )
    } else {
        None
    };

    let bg_state = state.clone();
    tokio::spawn(async move {
        let mut last_err: Option<String> = None;
        for file in &input_files {
            if bg_state.audio_tasks.is_cancelled(&id) {
                return;
            }
            if let Err(e) = embed_metadata_into_file(
                file,
                &meta,
                cover_path.as_deref(),
                &work_dir,
                backup_dir.as_deref(),
            )
            .await
            {
                warn!(item_id = %id, file = %file.display(), error = %e, "Metadata embed failed");
                last_err = Some(e.to_string());
                break;
            }
        }
        if let Some(done) = bg_state.audio_tasks.finish_task(&id, None, last_err) {
            bg_state.socket.admin_emitter("task_finished", &json!(done));
        }
    });

    Ok(StatusCode::OK)
}

/// `GET /api/tasks` & `GET /api/tools/tasks` — Return active/recent background tasks.
pub async fn list_tasks(State(state): State<AppState>, AdminUser(_): AdminUser) -> Json<Value> {
    let tasks = state.audio_tasks.list_tasks();
    Json(json!({
        "tasks": tasks,
        "queuedTaskData": {}
    }))
}
