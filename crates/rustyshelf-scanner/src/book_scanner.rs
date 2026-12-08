use crate::path_safety::to_posix_string;
use chrono::Utc;
use rustyshelf_core::{AppError, AppResult};
use rustyshelf_db::Database;
use rustyshelf_media::probe_audio_file;
use serde::Serialize;
use serde_json::json;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use uuid::Uuid;
use walkdir::WalkDir;

const AUDIO_EXTENSIONS: &[&str] = &["mp3", "m4b", "m4a", "flac", "ogg", "opus", "wav", "aac"];

#[derive(Debug, Clone, Serialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct FolderScanStats {
    pub added: usize,
    pub updated: usize,
    pub skipped: usize,
}

fn is_audio_file(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .map(|s| AUDIO_EXTENSIONS.contains(&s.to_ascii_lowercase().as_str()))
        .unwrap_or(false)
}

/// Scan a book library folder recursively, probing audio files natively with `lofty`
/// and inserting new book items into SQLite.
pub async fn scan_book_library_folder(
    db: &Database,
    library_id: &str,
    folder_id: &str,
    folder_path: &Path,
) -> AppResult<FolderScanStats> {
    if !folder_path.exists() {
        return Err(AppError::NotFound(format!(
            "Library folder not found: {}",
            folder_path.display()
        )));
    }

    // Group discovered audio files by parent book directory
    let mut grouped: BTreeMap<PathBuf, Vec<PathBuf>> = BTreeMap::new();
    for entry in WalkDir::new(folder_path)
        .follow_links(false)
        .into_iter()
        .flatten()
    {
        if entry.file_type().is_file() && is_audio_file(entry.path()) {
            let parent = entry.path().parent().unwrap_or(folder_path).to_path_buf();
            grouped
                .entry(parent)
                .or_default()
                .push(entry.path().to_path_buf());
        }
    }

    let mut stats = FolderScanStats::default();
    let now = Utc::now().to_rfc3339();

    for (book_dir, mut audio_paths) in grouped {
        audio_paths.sort();
        let dir_posix = to_posix_string(&book_dir);

        // Skip if already present by path
        let existing: Option<String> = sqlx::query_scalar(
            "SELECT id FROM libraryItems WHERE libraryId = ? AND path = ? LIMIT 1",
        )
        .bind(library_id)
        .bind(&dir_posix)
        .fetch_optional(db.read_pool())
        .await
        .map_err(|e| AppError::Database(e.to_string()))?;

        if existing.is_some() {
            stats.skipped += 1;
            continue;
        }

        let mut total_duration = 0.0_f64;
        let mut total_size = 0_i64;
        let mut audio_files_json = Vec::with_capacity(audio_paths.len());
        let mut detected_title: Option<String> = None;
        let mut detected_author: Option<String> = None;
        let mut detected_year: Option<String> = None;
        let mut detected_genres: Vec<String> = Vec::new();

        for (idx, file_path) in audio_paths.iter().enumerate() {
            let size = std::fs::metadata(file_path)
                .map(|m| m.len() as i64)
                .unwrap_or(0);
            total_size += size;
            let probe = probe_audio_file(file_path);
            let dur = probe.as_ref().map(|p| p.duration).unwrap_or(0.0);
            total_duration += dur;

            if let Some(p) = &probe {
                if detected_title.is_none() {
                    detected_title = p.album.clone().or_else(|| p.title.clone());
                }
                if detected_author.is_none() {
                    detected_author = p.artist.clone();
                }
                if detected_year.is_none() {
                    detected_year = p.year.clone();
                }
                if let Some(g) = &p.genre {
                    if !g.trim().is_empty() && !detected_genres.contains(g) {
                        detected_genres.push(g.clone());
                    }
                }
            }

            let filename = file_path
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("track.mp3")
                .to_string();
            audio_files_json.push(json!({
                "index": idx + 1,
                "ino": format!("{idx}"),
                "metadata": {
                    "filename": filename,
                    "path": to_posix_string(file_path),
                    "size": size
                },
                "duration": dur,
                "exclude": false
            }));
        }

        let title = detected_title.unwrap_or_else(|| {
            book_dir
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("Untitled")
                .to_string()
        });
        let rel_path = book_dir
            .strip_prefix(folder_path)
            .map(to_posix_string)
            .unwrap_or_else(|_| title.clone());

        let book_id = Uuid::new_v4().to_string();
        let item_id = Uuid::new_v4().to_string();

        sqlx::query(
            r#"INSERT INTO books (id, title, titleIgnorePrefix, publishedYear, explicit, abridged, duration, narrators, audioFiles, chapters, tags, genres, createdAt, updatedAt)
               VALUES (?, ?, ?, ?, 0, 0, ?, '[]', ?, '[]', '[]', ?, ?, ?)"#,
        )
        .bind(&book_id)
        .bind(&title)
        .bind(&title)
        .bind(&detected_year)
        .bind(total_duration)
        .bind(serde_json::to_string(&audio_files_json).unwrap())
        .bind(serde_json::to_string(&detected_genres).unwrap())
        .bind(&now)
        .bind(&now)
        .execute(db.write_pool())
        .await
        .map_err(|e| AppError::Database(e.to_string()))?;

        sqlx::query(
            r#"INSERT INTO libraryItems (id, ino, isFile, isMissing, isInvalid, size, path, relPath, mediaId, mediaType, libraryId, libraryFolderId, libraryFiles, extraData, title, titleIgnorePrefix, authorNamesFirstLast, authorNamesLastFirst, createdAt, updatedAt)
               VALUES (?, ?, 0, 0, 0, ?, ?, ?, ?, 'book', ?, ?, '[]', '{}', ?, ?, ?, ?, ?, ?)"#,
        )
        .bind(&item_id)
        .bind(&item_id)
        .bind(total_size)
        .bind(&dir_posix)
        .bind(&rel_path)
        .bind(&book_id)
        .bind(library_id)
        .bind(folder_id)
        .bind(&title)
        .bind(&title)
        .bind(detected_author.as_deref().unwrap_or(""))
        .bind(detected_author.as_deref().unwrap_or(""))
        .bind(&now)
        .bind(&now)
        .execute(db.write_pool())
        .await
        .map_err(|e| AppError::Database(e.to_string()))?;

        stats.added += 1;
    }

    Ok(stats)
}
