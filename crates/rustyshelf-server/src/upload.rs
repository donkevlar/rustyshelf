use crate::state::{ApiError, AppState, AuthUser};
use axum::extract::{Multipart, State};
use axum::Json;
use rustyshelf_core::AppError;
use rustyshelf_scanner::path_safety::{to_posix_string, validate_upload_target};
use rustyshelf_scanner::{scan_book_library_folder_with_progress, BookScanOptions};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use tokio::io::AsyncWriteExt;

/// Sanitize a single directory or filename segment supplied via multipart upload.
fn sanitize_segment(raw: &str) -> Option<String> {
    let cleaned: String = raw
        .trim()
        .chars()
        .map(|c| match c {
            '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|' | '\0' => '_',
            _ => c,
        })
        .collect();
    let trimmed = cleaned.trim().trim_matches('.');
    if trimmed.is_empty() || trimmed == "." || trimmed == ".." {
        None
    } else {
        Some(trimmed.to_string())
    }
}

struct StagedFile {
    temp_path: PathBuf,
    filename: String,
    size: u64,
}

/// `POST /api/upload` — Multipart audiobook/ebook/podcast file upload with strict
/// canonical path-safety, overwrite/delete permission checks, and automatic temp cleanup.
pub async fn handle_upload(
    State(state): State<AppState>,
    AuthUser(user): AuthUser,
    mut multipart: Multipart,
) -> Result<Json<Value>, ApiError> {
    if !user.can_upload() {
        return Err(ApiError(AppError::Forbidden(
            "User does not have permission to upload".to_string(),
        )));
    }

    let tmp_root = state.config.metadata_path.join("tmp");
    std::fs::create_dir_all(&tmp_root).map_err(|e| ApiError(AppError::Internal(e.to_string())))?;
    // Dropped automatically on any early return (400 / 403 / 409 / 500), guaranteeing temp cleanup.
    let staging_dir =
        tempfile::tempdir_in(&tmp_root).map_err(|e| ApiError(AppError::Internal(e.to_string())))?;

    let mut library_id: Option<String> = None;
    let mut folder_id: Option<String> = None;
    let mut title: Option<String> = None;
    let mut author: Option<String> = None;
    let mut series: Option<String> = None;
    let mut overwrite = false;
    let mut staged_files: Vec<StagedFile> = Vec::new();
    let mut file_counter = 0usize;

    while let Some(mut field) = multipart.next_field().await.map_err(|e| {
        ApiError(AppError::BadRequest(format!(
            "Invalid multipart payload: {e}"
        )))
    })? {
        let field_name = field.name().unwrap_or("").to_string();
        if let Some(raw_filename) = field.file_name().map(str::to_string) {
            let safe_name = sanitize_segment(&raw_filename).ok_or_else(|| {
                ApiError(AppError::BadRequest(format!(
                    "Invalid uploaded filename: \"{raw_filename}\""
                )))
            })?;
            file_counter += 1;
            let temp_path = staging_dir
                .path()
                .join(format!("{file_counter:04}_{safe_name}"));
            let mut out = tokio::fs::File::create(&temp_path)
                .await
                .map_err(|e| ApiError(AppError::Internal(e.to_string())))?;
            let mut total_bytes = 0u64;
            while let Some(chunk) = field.chunk().await.map_err(|e| {
                ApiError(AppError::BadRequest(format!(
                    "Failed reading upload chunk: {e}"
                )))
            })? {
                total_bytes += chunk.len() as u64;
                out.write_all(&chunk)
                    .await
                    .map_err(|e| ApiError(AppError::Internal(e.to_string())))?;
            }
            out.flush()
                .await
                .map_err(|e| ApiError(AppError::Internal(e.to_string())))?;
            staged_files.push(StagedFile {
                temp_path,
                filename: safe_name,
                size: total_bytes,
            });
        } else {
            let text = field
                .text()
                .await
                .map_err(|e| ApiError(AppError::BadRequest(format!("Invalid form field: {e}"))))?;
            match field_name.as_str() {
                "library" => library_id = Some(text.trim().to_string()),
                "folder" => folder_id = Some(text.trim().to_string()),
                "title" => title = Some(text.trim().to_string()),
                "author" => author = Some(text.trim().to_string()),
                "series" => series = Some(text.trim().to_string()),
                "overwrite" => {
                    let v = text.trim().to_ascii_lowercase();
                    overwrite = v == "true" || v == "1";
                }
                _ => {}
            }
        }
    }

    if staged_files.is_empty() {
        return Err(ApiError(AppError::BadRequest(
            "No files were uploaded".to_string(),
        )));
    }

    let library_id = library_id
        .filter(|s| !s.is_empty())
        .ok_or_else(|| ApiError(AppError::BadRequest("Missing library field".to_string())))?;
    let folder_id = folder_id
        .filter(|s| !s.is_empty())
        .ok_or_else(|| ApiError(AppError::BadRequest("Missing folder field".to_string())))?;
    let title_seg = title
        .as_deref()
        .and_then(sanitize_segment)
        .ok_or_else(|| ApiError(AppError::BadRequest("Missing or invalid title".to_string())))?;

    if !user.can_access_library(&library_id) {
        return Err(ApiError(AppError::Forbidden(
            "User cannot access target library".to_string(),
        )));
    }

    let lib = state
        .db
        .find_library_by_id(&library_id)
        .await?
        .ok_or_else(|| ApiError(AppError::NotFound("Library not found".to_string())))?;
    let folder = lib
        .folders
        .iter()
        .find(|f| f.id == folder_id)
        .ok_or_else(|| ApiError(AppError::NotFound("Library folder not found".to_string())))?;

    let folder_root = PathBuf::from(&folder.full_path);
    if !folder_root.exists() {
        return Err(ApiError(AppError::BadRequest(
            "Target library folder does not exist on disk".to_string(),
        )));
    }

    // Load existing libraryItem paths for collision detection
    let existing_paths: Vec<PathBuf> = sqlx::query_scalar::<_, String>(
        "SELECT path FROM libraryItems WHERE libraryId = ? AND path IS NOT NULL",
    )
    .bind(&library_id)
    .fetch_all(state.db.read_pool())
    .await
    .map_err(|e| ApiError(AppError::Database(e.to_string())))?
    .into_iter()
    .map(PathBuf::from)
    .collect();

    let mut dir_segments: Vec<String> = Vec::new();
    if let Some(a) = author.as_deref().and_then(sanitize_segment) {
        dir_segments.push(a);
    }
    if let Some(s) = series.as_deref().and_then(sanitize_segment) {
        dir_segments.push(s);
    }
    dir_segments.push(title_seg);

    let can_delete = user.is_admin_or_up() || user.permissions.delete;

    // Validate ALL target paths before moving a single file into the library folder
    let mut validated_moves: Vec<(&StagedFile, PathBuf)> = Vec::with_capacity(staged_files.len());
    for sf in &staged_files {
        let mut rel_owned = dir_segments.clone();
        rel_owned.push(sf.filename.clone());
        let rel_refs: Vec<&str> = rel_owned.iter().map(String::as_str).collect();
        let check = validate_upload_target(
            &folder_root,
            &rel_refs,
            &existing_paths,
            overwrite,
            can_delete,
        )?;
        validated_moves.push((sf, check.destination_path));
    }

    let mut uploaded_json = Vec::with_capacity(validated_moves.len());
    for (sf, dest) in validated_moves {
        if let Some(parent) = dest.parent() {
            tokio::fs::create_dir_all(parent)
                .await
                .map_err(|e| ApiError(AppError::Internal(e.to_string())))?;
        }
        move_file_with_fallback(&sf.temp_path, &dest)
            .await
            .map_err(|e| ApiError(AppError::Internal(e.to_string())))?;
        uploaded_json.push(json!({
            "filename": sf.filename,
            "path": to_posix_string(&dest),
            "size": sf.size,
        }));
    }

    // Scan folder so the uploaded item is immediately indexed in SQLite
    let scan_summary = if lib.media_type == "book" {
        let scan_opts = BookScanOptions {
            metadata_path: state.config.metadata_path.clone(),
            force: false,
        };
        scan_book_library_folder_with_progress(
            &state.db,
            &library_id,
            &folder_id,
            &folder_root,
            &scan_opts,
            |_| {},
        )
        .await
        .ok()
        .map(|r| {
            json!({
                "added": r.added,
                "updated": r.updated,
                "skipped": r.skipped,
            })
        })
    } else {
        None
    };

    Ok(Json(json!({
        "success": true,
        "uploadedFiles": uploaded_json,
        "scan": scan_summary,
    })))
}

async fn move_file_with_fallback(src: &Path, dst: &Path) -> std::io::Result<()> {
    match tokio::fs::rename(src, dst).await {
        Ok(()) => Ok(()),
        Err(_) => {
            tokio::fs::copy(src, dst).await?;
            let _ = tokio::fs::remove_file(src).await;
            Ok(())
        }
    }
}
