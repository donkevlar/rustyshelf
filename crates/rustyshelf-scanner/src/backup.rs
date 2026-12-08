use chrono::Utc;
use rustyshelf_core::{AppError, AppResult};
use serde::Serialize;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BackupInfo {
    pub id: String,
    pub path: String,
    pub size: u64,
    pub created_at: i64,
}

/// Create a timestamped backup snapshot of `absdatabase.sqlite` inside `backups_dir`
/// and prune older backups beyond `max_keep`.
pub fn create_backup(db_path: &Path, backups_dir: &Path, max_keep: usize) -> AppResult<BackupInfo> {
    if !db_path.exists() {
        return Err(AppError::NotFound("Database file not found".to_string()));
    }
    std::fs::create_dir_all(backups_dir)
        .map_err(|e| AppError::Internal(format!("Failed to create backups dir: {e}")))?;

    let now = Utc::now();
    let id = now.format("%Y-%m-%dT%H-%M-%SZ").to_string();
    let dest = backups_dir.join(format!("{id}.sqlite"));
    std::fs::copy(db_path, &dest)
        .map_err(|e| AppError::Internal(format!("Failed to write backup: {e}")))?;
    let size = std::fs::metadata(&dest).map(|m| m.len()).unwrap_or(0);

    // Retention pruning
    if max_keep > 0 {
        let mut existing = list_backups(backups_dir)?;
        existing.sort_by(|a, b| b.id.cmp(&a.id));
        for old in existing.into_iter().skip(max_keep) {
            let _ = std::fs::remove_file(PathBuf::from(&old.path));
        }
    }

    Ok(BackupInfo {
        id,
        path: dest.display().to_string(),
        size,
        created_at: now.timestamp_millis(),
    })
}

pub fn list_backups(backups_dir: &Path) -> AppResult<Vec<BackupInfo>> {
    if !backups_dir.exists() {
        return Ok(vec![]);
    }
    let mut out = Vec::new();
    for entry in std::fs::read_dir(backups_dir)
        .map_err(|e| AppError::Internal(format!("Failed to read backups dir: {e}")))?
        .flatten()
    {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) == Some("sqlite") {
            let id = path
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or_default()
                .to_string();
            let meta = entry.metadata().ok();
            let size = meta.as_ref().map(|m| m.len()).unwrap_or(0);
            let created_at = meta
                .and_then(|m| m.modified().ok())
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|d| d.as_millis() as i64)
                .unwrap_or(0);
            out.push(BackupInfo {
                id,
                path: path.display().to_string(),
                size,
                created_at,
            });
        }
    }
    out.sort_by_key(|a| std::cmp::Reverse(a.created_at));
    Ok(out)
}
