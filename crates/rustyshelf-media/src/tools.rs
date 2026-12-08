use dashmap::DashMap;
use rustyshelf_core::{AppError, AppResult};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tokio::process::Command;

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct BookChapterMeta {
    pub id: usize,
    pub start: f64,
    pub end: f64,
    pub title: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct BookTagMetadata {
    pub title: String,
    pub subtitle: Option<String>,
    pub author: Option<String>,
    pub narrator: Option<String>,
    pub publisher: Option<String>,
    pub published_year: Option<String>,
    pub description: Option<String>,
    pub genres: Vec<String>,
    pub isbn: Option<String>,
    pub asin: Option<String>,
    pub series: Option<String>,
    pub chapters: Vec<BookChapterMeta>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AudioToolTask {
    pub id: String,
    pub action: String, // "library-scan" | "encode-m4b" | "embed-metadata"
    pub title: String,
    pub description: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(default = "default_true_val")]
    pub show_success: bool,
    pub library_item_id: String,
    #[serde(default)]
    pub data: serde_json::Value,
    pub is_finished: bool,
    pub is_failed: bool,
    pub failed_message: Option<String>,
    pub started_at: i64,
    pub finished_at: Option<i64>,
}

fn default_true_val() -> bool {
    true
}

/// Thread-safe registry for active/recent audio tool tasks (M4B merge, metadata embedding).
#[derive(Clone, Default)]
pub struct AudioTaskManager {
    tasks: Arc<DashMap<String, AudioToolTask>>,
    cancelled: Arc<DashMap<String, bool>>,
}

impl AudioTaskManager {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn start_task(&self, task: AudioToolTask) -> AppResult<()> {
        if let Some(existing) = self.tasks.get(&task.library_item_id) {
            if !existing.is_finished {
                return Err(AppError::BadRequest(format!(
                    "Task '{}' is already running for this item",
                    existing.action
                )));
            }
        }
        self.cancelled.remove(&task.library_item_id);
        self.tasks.insert(task.library_item_id.clone(), task);
        Ok(())
    }

    pub fn cancel_task(&self, library_item_id: &str) -> bool {
        if let Some(mut entry) = self.tasks.get_mut(library_item_id) {
            if !entry.is_finished {
                self.cancelled.insert(library_item_id.to_string(), true);
                entry.is_finished = true;
                entry.is_failed = true;
                entry.failed_message = Some("Cancelled by user".to_string());
                entry.finished_at = Some(chrono::Utc::now().timestamp_millis());
                return true;
            }
        }
        false
    }

    pub fn is_cancelled(&self, library_item_id: &str) -> bool {
        self.cancelled
            .get(library_item_id)
            .map(|v| *v)
            .unwrap_or(false)
    }

    pub fn update_description(&self, key: &str, description: String) -> Option<AudioToolTask> {
        let mut entry = self.tasks.get_mut(key)?;
        entry.description = description;
        Some(entry.clone())
    }

    pub fn finish_task(
        &self,
        key: &str,
        description: Option<String>,
        err: Option<String>,
    ) -> Option<AudioToolTask> {
        let mut entry = self.tasks.get_mut(key)?;
        entry.is_finished = true;
        entry.finished_at = Some(chrono::Utc::now().timestamp_millis());
        if let Some(desc) = description {
            entry.description = desc;
        }
        if let Some(msg) = err {
            entry.is_failed = true;
            entry.failed_message = Some(msg.clone());
            entry.error = Some(msg);
        }
        Some(entry.clone())
    }

    pub fn list_tasks(&self) -> Vec<AudioToolTask> {
        self.tasks.iter().map(|e| e.value().clone()).collect()
    }
}

/// Escape special characters for FFmpeg `;FFMETADATA1` files (`=`, `;`, `#`, `\`, newline).
pub fn escape_ffmetadata_value(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        match ch {
            '\\' | '=' | ';' | '#' => {
                out.push('\\');
                out.push(ch);
            }
            '\n' => out.push_str("\\\n"),
            '\r' => {}
            _ => out.push(ch),
        }
    }
    out
}

/// Build an FFmpeg `;FFMETADATA1` string containing global book metadata and `[CHAPTER]` markers.
pub fn build_ffmetadata(meta: &BookTagMetadata) -> String {
    let mut buf = String::from(";FFMETADATA1\n");
    if !meta.title.trim().is_empty() {
        buf.push_str(&format!("title={}\n", escape_ffmetadata_value(&meta.title)));
        buf.push_str(&format!("album={}\n", escape_ffmetadata_value(&meta.title)));
    }
    if let Some(sub) = meta.subtitle.as_deref().filter(|s| !s.trim().is_empty()) {
        buf.push_str(&format!("subtitle={}\n", escape_ffmetadata_value(sub)));
    }
    if let Some(author) = meta.author.as_deref().filter(|s| !s.trim().is_empty()) {
        buf.push_str(&format!("artist={}\n", escape_ffmetadata_value(author)));
        buf.push_str(&format!(
            "album_artist={}\n",
            escape_ffmetadata_value(author)
        ));
    }
    if let Some(narrator) = meta.narrator.as_deref().filter(|s| !s.trim().is_empty()) {
        buf.push_str(&format!("composer={}\n", escape_ffmetadata_value(narrator)));
    }
    if let Some(pub_name) = meta.publisher.as_deref().filter(|s| !s.trim().is_empty()) {
        buf.push_str(&format!(
            "publisher={}\n",
            escape_ffmetadata_value(pub_name)
        ));
    }
    if let Some(year) = meta
        .published_year
        .as_deref()
        .filter(|s| !s.trim().is_empty())
    {
        buf.push_str(&format!("date={}\n", escape_ffmetadata_value(year)));
    }
    if !meta.genres.is_empty() {
        let joined = meta.genres.join("; ");
        buf.push_str(&format!("genre={}\n", escape_ffmetadata_value(&joined)));
    }
    if let Some(desc) = meta.description.as_deref().filter(|s| !s.trim().is_empty()) {
        buf.push_str(&format!("comment={}\n", escape_ffmetadata_value(desc)));
        buf.push_str(&format!("description={}\n", escape_ffmetadata_value(desc)));
    }
    if let Some(asin) = meta.asin.as_deref().filter(|s| !s.trim().is_empty()) {
        buf.push_str(&format!("ASIN={}\n", escape_ffmetadata_value(asin)));
    }
    if let Some(isbn) = meta.isbn.as_deref().filter(|s| !s.trim().is_empty()) {
        buf.push_str(&format!("ISBN={}\n", escape_ffmetadata_value(isbn)));
    }
    if let Some(series) = meta.series.as_deref().filter(|s| !s.trim().is_empty()) {
        buf.push_str(&format!("SERIES={}\n", escape_ffmetadata_value(series)));
    }

    for ch in &meta.chapters {
        let start_ms = (ch.start.max(0.0) * 1000.0).round() as u64;
        let end_ms = (ch.end.max(ch.start) * 1000.0).round() as u64;
        buf.push_str("\n[CHAPTER]\nTIMEBASE=1/1000\n");
        buf.push_str(&format!("START={start_ms}\n"));
        buf.push_str(&format!("END={end_ms}\n"));
        buf.push_str(&format!("title={}\n", escape_ffmetadata_value(&ch.title)));
    }
    buf
}

/// Build an FFmpeg `concat` demuxer file list with proper single-quote escaping.
pub fn build_concat_list(input_files: &[PathBuf]) -> String {
    let mut out = String::new();
    for p in input_files {
        let posix = p.to_string_lossy().replace('\\', "/");
        let escaped = posix.replace('\'', "'\\''");
        out.push_str(&format!("file '{escaped}'\n"));
    }
    out
}

#[derive(Debug, Clone)]
pub struct EncodeM4bOptions {
    pub bitrate: String,
    pub codec: String,
    pub channels: u8,
}

impl Default for EncodeM4bOptions {
    fn default() -> Self {
        Self {
            bitrate: "64k".to_string(),
            codec: "aac".to_string(),
            channels: 2,
        }
    }
}

/// Merge one or more audiobook tracks into a single chapterized `.m4b` file via `ffmpeg`.
pub async fn encode_m4b(
    input_files: &[PathBuf],
    output_path: &Path,
    meta: &BookTagMetadata,
    cover_path: Option<&Path>,
    work_dir: &Path,
    opts: &EncodeM4bOptions,
) -> AppResult<()> {
    if input_files.is_empty() {
        return Err(AppError::BadRequest(
            "No input audio files provided for M4B merge".to_string(),
        ));
    }
    tokio::fs::create_dir_all(work_dir)
        .await
        .map_err(|e| AppError::Internal(e.to_string()))?;

    let concat_path = work_dir.join("files.txt");
    let ffmeta_path = work_dir.join("ffmetadata.txt");
    tokio::fs::write(&concat_path, build_concat_list(input_files))
        .await
        .map_err(|e| AppError::Internal(e.to_string()))?;
    tokio::fs::write(&ffmeta_path, build_ffmetadata(meta))
        .await
        .map_err(|e| AppError::Internal(e.to_string()))?;

    let tmp_output = work_dir.join("output.tmp.m4b");
    let mut cmd = Command::new("ffmpeg");
    cmd.arg("-y")
        .arg("-f")
        .arg("concat")
        .arg("-safe")
        .arg("0")
        .arg("-i")
        .arg(&concat_path)
        .arg("-i")
        .arg(&ffmeta_path);

    let has_cover = cover_path.map(|p| p.exists()).unwrap_or(false);
    if let Some(cp) = cover_path.filter(|p| p.exists()) {
        cmd.arg("-i").arg(cp);
    }

    cmd.arg("-map")
        .arg("0:a")
        .arg("-map_metadata")
        .arg("1")
        .arg("-map_chapters")
        .arg("1");

    if has_cover {
        cmd.arg("-map")
            .arg("2:v")
            .arg("-c:v")
            .arg("copy")
            .arg("-disposition:v:0")
            .arg("attached_pic");
    }

    cmd.arg("-c:a")
        .arg(&opts.codec)
        .arg("-b:a")
        .arg(&opts.bitrate)
        .arg("-ac")
        .arg(opts.channels.to_string())
        .arg("-movflags")
        .arg("+faststart")
        .arg("-f")
        .arg("ipod")
        .arg(&tmp_output);

    let output = cmd
        .output()
        .await
        .map_err(|e| AppError::Internal(format!("Failed spawning ffmpeg: {e}")))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(AppError::Internal(format!(
            "ffmpeg M4B encode failed: {}",
            stderr.chars().take(500).collect::<String>()
        )));
    }

    if let Some(parent) = output_path.parent() {
        tokio::fs::create_dir_all(parent)
            .await
            .map_err(|e| AppError::Internal(e.to_string()))?;
    }
    if tokio::fs::rename(&tmp_output, output_path).await.is_err() {
        tokio::fs::copy(&tmp_output, output_path)
            .await
            .map_err(|e| AppError::Internal(e.to_string()))?;
        let _ = tokio::fs::remove_file(&tmp_output).await;
    }
    Ok(())
}

/// Embed metadata tags, chapters, and optional cover art into an existing audio file atomically
/// using `ffmpeg -c copy` (preserving original audio bitstream with zero re-encoding).
pub async fn embed_metadata_into_file(
    target_audio: &Path,
    meta: &BookTagMetadata,
    cover_path: Option<&Path>,
    work_dir: &Path,
    backup_dir: Option<&Path>,
) -> AppResult<()> {
    if !target_audio.exists() {
        return Err(AppError::NotFound(
            "Target audio file does not exist".to_string(),
        ));
    }
    tokio::fs::create_dir_all(work_dir)
        .await
        .map_err(|e| AppError::Internal(e.to_string()))?;

    if let Some(bdir) = backup_dir {
        tokio::fs::create_dir_all(bdir)
            .await
            .map_err(|e| AppError::Internal(e.to_string()))?;
        if let Some(fname) = target_audio.file_name() {
            let backup_file = bdir.join(fname);
            if !backup_file.exists() {
                let _ = tokio::fs::copy(target_audio, &backup_file).await;
            }
        }
    }

    let ffmeta_path = work_dir.join("ffmetadata.txt");
    tokio::fs::write(&ffmeta_path, build_ffmetadata(meta))
        .await
        .map_err(|e| AppError::Internal(e.to_string()))?;

    let ext = target_audio
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("m4b");
    let tmp_output = work_dir.join(format!("embedded.tmp.{ext}"));

    let mut cmd = Command::new("ffmpeg");
    cmd.arg("-y")
        .arg("-i")
        .arg(target_audio)
        .arg("-i")
        .arg(&ffmeta_path);

    let has_cover = cover_path.map(|p| p.exists()).unwrap_or(false);
    if let Some(cp) = cover_path.filter(|p| p.exists()) {
        cmd.arg("-i").arg(cp);
    }

    cmd.arg("-map")
        .arg("0:a")
        .arg("-map_metadata")
        .arg("1")
        .arg("-map_chapters")
        .arg("1")
        .arg("-c:a")
        .arg("copy");

    if has_cover {
        cmd.arg("-map")
            .arg("2:v")
            .arg("-c:v")
            .arg("copy")
            .arg("-disposition:v:0")
            .arg("attached_pic");
    }

    if ext.eq_ignore_ascii_case("m4b") || ext.eq_ignore_ascii_case("m4a") {
        cmd.arg("-movflags").arg("+faststart");
    }
    cmd.arg(&tmp_output);

    let output = cmd
        .output()
        .await
        .map_err(|e| AppError::Internal(format!("Failed spawning ffmpeg: {e}")))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(AppError::Internal(format!(
            "ffmpeg metadata embed failed: {}",
            stderr.chars().take(500).collect::<String>()
        )));
    }

    if tokio::fs::rename(&tmp_output, target_audio).await.is_err() {
        tokio::fs::copy(&tmp_output, target_audio)
            .await
            .map_err(|e| AppError::Internal(e.to_string()))?;
        let _ = tokio::fs::remove_file(&tmp_output).await;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generates_escaped_ffmetadata_chapters_and_concat_list() {
        let meta = BookTagMetadata {
            title: "Dune; Part=1 #Special".into(),
            author: Some("Frank Herbert".into()),
            narrator: Some("Scott Brick".into()),
            published_year: Some("1965".into()),
            genres: vec!["Sci-Fi".into(), "Classic".into()],
            asin: Some("B000R34YKC".into()),
            chapters: vec![
                BookChapterMeta {
                    id: 0,
                    start: 0.0,
                    end: 120.5,
                    title: "Chapter 1".into(),
                },
                BookChapterMeta {
                    id: 1,
                    start: 120.5,
                    end: 300.0,
                    title: "Chapter 2".into(),
                },
            ],
            ..Default::default()
        };

        let ff = build_ffmetadata(&meta);
        assert!(ff.starts_with(";FFMETADATA1\n"));
        assert!(ff.contains("title=Dune\\; Part\\=1 \\#Special\n"));
        assert!(ff.contains("artist=Frank Herbert\n"));
        assert!(ff.contains("composer=Scott Brick\n"));
        assert!(ff.contains("ASIN=B000R34YKC\n"));
        assert!(ff.contains("[CHAPTER]\nTIMEBASE=1/1000\nSTART=0\nEND=120500\ntitle=Chapter 1\n"));
        assert!(ff.contains("START=120500\nEND=300000\ntitle=Chapter 2\n"));

        let concat = build_concat_list(&[PathBuf::from("/books/Ender's Game/part1.mp3")]);
        assert_eq!(concat, "file '/books/Ender'\\''s Game/part1.mp3'\n");
    }

    #[test]
    fn manages_audio_task_lifecycle_and_cancellation() {
        let mgr = AudioTaskManager::new();
        let task = AudioToolTask {
            id: "t1".into(),
            action: "encode-m4b".into(),
            title: "Encoding Dune".into(),
            description: "Merging tracks".into(),
            library_item_id: "item-1".into(),
            error: None,
            show_success: true,
            data: serde_json::json!({ "libraryItemId": "item-1" }),
            is_finished: false,
            is_failed: false,
            failed_message: None,
            started_at: 1000,
            finished_at: None,
        };
        mgr.start_task(task.clone()).unwrap();
        // Duplicate task for same item is rejected while active
        assert!(mgr.start_task(task).is_err());
        assert!(mgr.cancel_task("item-1"));
        assert!(mgr.is_cancelled("item-1"));
        assert_eq!(mgr.list_tasks().len(), 1);
        assert!(mgr.list_tasks()[0].is_failed);
    }
}
