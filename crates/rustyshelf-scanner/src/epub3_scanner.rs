use crate::path_safety::{to_posix_string, verify_canonical_containment};
use chrono::Utc;
use rustyshelf_core::{AppError, AppResult};
use rustyshelf_db::Database;
use rustyshelf_epub3::parse_epub3_media_overlays;
use serde::Serialize;
use serde_json::{json, Value};
use sqlx::Row;
use std::path::Path;
use walkdir::WalkDir;

#[derive(Debug, Clone, Serialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct Epub3ScanStats {
    pub discovered: usize,
    pub invalid_skipped: usize,
    pub linked: usize,
    pub unlinked: usize,
    pub read_along_shelf_enabled: bool,
}

fn normalize_match_str(raw: &str) -> String {
    let lower = raw.to_ascii_lowercase();
    let trimmed = lower
        .strip_prefix("the ")
        .or_else(|| lower.strip_prefix("a "))
        .or_else(|| lower.strip_prefix("an "))
        .unwrap_or(&lower);
    trimmed
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { ' ' })
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

/// Scan configured `epub3Folders` for a book library:
/// - Strictly validates `is_epub3 && has_media_overlays && has_embedded_audio`
/// - Rejects symlinks escaping the configured folder
/// - Auto-matches valid EPUB3s to existing audiobooks by normalized title
/// - Auto-enables the default "Read-along Books" home shelf on first valid EPUB3 link
pub async fn scan_epub3_folders(
    db: &Database,
    library_id: &str,
    epub3_folders: &[String],
) -> AppResult<Epub3ScanStats> {
    let mut stats = Epub3ScanStats::default();
    if epub3_folders.is_empty() {
        return Ok(stats);
    }

    // Load existing book items for matching
    let item_rows = sqlx::query(
        r#"SELECT li.id, li.title, li.extraData FROM libraryItems li
           WHERE li.libraryId = ? AND li.mediaType = 'book'"#,
    )
    .bind(library_id)
    .fetch_all(db.read_pool())
    .await
    .map_err(|e| AppError::Database(e.to_string()))?;

    let mut books_by_norm_title: std::collections::HashMap<String, (String, Value)> =
        std::collections::HashMap::new();
    for r in item_rows {
        let id: String = r.try_get("id").unwrap_or_default();
        let title: String = r
            .try_get::<Option<String>, _>("title")
            .ok()
            .flatten()
            .unwrap_or_default();
        let extra: Value = r
            .try_get::<Option<String>, _>("extraData")
            .ok()
            .flatten()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_else(|| json!({}));
        let norm = normalize_match_str(&title);
        if !norm.is_empty() {
            books_by_norm_title.insert(norm, (id, extra));
        }
    }

    for folder_str in epub3_folders {
        let root = Path::new(folder_str);
        if !root.exists() {
            continue;
        }
        for entry in WalkDir::new(root).follow_links(false).into_iter().flatten() {
            if !entry.file_type().is_file() {
                continue;
            }
            let is_epub = entry
                .path()
                .extension()
                .and_then(|e| e.to_str())
                .map(|s| s.eq_ignore_ascii_case("epub"))
                .unwrap_or(false);
            if !is_epub {
                continue;
            }
            if verify_canonical_containment(root, entry.path()).is_err() {
                stats.invalid_skipped += 1;
                continue;
            }

            let Ok(manifest) = parse_epub3_media_overlays(entry.path()) else {
                stats.invalid_skipped += 1;
                continue;
            };
            if !manifest.is_valid_read_along {
                stats.invalid_skipped += 1;
                continue;
            }

            stats.discovered += 1;
            let epub_title = manifest.title.clone().unwrap_or_else(|| {
                entry
                    .path()
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .unwrap_or_default()
                    .to_string()
            });
            let norm = normalize_match_str(&epub_title);

            if let Some((item_id, mut extra)) = books_by_norm_title.remove(&norm) {
                let posix_path = to_posix_string(entry.path());
                let size = std::fs::metadata(entry.path())
                    .map(|m| m.len())
                    .unwrap_or(0);
                let now_ms = Utc::now().timestamp_millis();
                let epub3_obj = json!({
                    "ebookFormat": "epub",
                    "epubVersion": manifest.epub_version,
                    "isEpub3": true,
                    "hasMediaOverlays": true,
                    "hasEmbeddedAudio": true,
                    "duration": manifest.total_duration,
                    "cueCount": manifest.cues.len(),
                    "syncMode": "auto",
                    "audioOffset": 0,
                    "autoMatched": true,
                    "linkedAt": now_ms,
                    "updatedAt": now_ms,
                    "metadata": {
                        "filename": entry.file_name().to_string_lossy(),
                        "ext": ".epub",
                        "path": posix_path,
                        "size": size
                    }
                });
                if !extra.is_object() {
                    extra = json!({});
                }
                extra
                    .as_object_mut()
                    .unwrap()
                    .insert("epub3File".to_string(), epub3_obj);
                let now = Utc::now().to_rfc3339();
                sqlx::query("UPDATE libraryItems SET extraData = ?, updatedAt = ? WHERE id = ?")
                    .bind(serde_json::to_string(&extra).unwrap())
                    .bind(&now)
                    .bind(&item_id)
                    .execute(db.write_pool())
                    .await
                    .map_err(|e| AppError::Database(e.to_string()))?;
                stats.linked += 1;
            }
        }
    }

    if stats.linked > 0 {
        stats.read_along_shelf_enabled = db.auto_enable_read_along_shelf(library_id).await?;
    }

    Ok(stats)
}
