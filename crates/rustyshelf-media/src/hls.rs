use dashmap::DashMap;
use rustyshelf_core::{AppError, AppResult};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tokio::process::Command;
use tracing::{info, warn};
use uuid::Uuid;

#[derive(Debug, Clone)]
pub struct HlsStreamHandle {
    pub stream_id: String,
    pub output_dir: PathBuf,
    pub playlist_path: PathBuf,
}

/// Manages FFmpeg HLS transcoding directories with atomic segment output (`temp_file` flag).
#[derive(Clone)]
pub struct HlsStreamManager {
    streams_root: PathBuf,
    active: Arc<DashMap<String, HlsStreamHandle>>,
}

impl HlsStreamManager {
    pub fn new(streams_root: PathBuf) -> Self {
        Self {
            streams_root,
            active: Arc::new(DashMap::new()),
        }
    }

    pub fn get(&self, stream_id: &str) -> Option<HlsStreamHandle> {
        self.active.get(stream_id).map(|h| h.clone())
    }

    /// Resolve a safe file path inside an active HLS stream directory (blocks `..` traversal).
    pub fn resolve_segment_path(&self, stream_id: &str, filename: &str) -> Option<PathBuf> {
        if filename.contains('/') || filename.contains('\\') || filename.contains("..") {
            return None;
        }
        let handle = self.active.get(stream_id)?;
        let candidate = handle.output_dir.join(filename);
        if candidate.exists() {
            Some(candidate)
        } else {
            None
        }
    }

    /// Start an FFmpeg HLS transcode job using `hls_flags temp_file` for atomic segment writes.
    pub async fn start_transcode(
        &self,
        input_path: &Path,
        start_time_secs: f64,
    ) -> AppResult<HlsStreamHandle> {
        let stream_id = Uuid::new_v4().to_string();
        let output_dir = self.streams_root.join(&stream_id);
        tokio::fs::create_dir_all(&output_dir)
            .await
            .map_err(|e| AppError::Internal(format!("Failed to create HLS dir: {e}")))?;

        let playlist_path = output_dir.join("output.m3u8");
        let segment_pattern = output_dir.join("output-%d.ts");

        let mut cmd = Command::new("ffmpeg");
        cmd.arg("-hide_banner")
            .arg("-loglevel")
            .arg("error")
            .arg("-ss")
            .arg(format!("{:.3}", start_time_secs.max(0.0)))
            .arg("-i")
            .arg(input_path)
            .arg("-vn")
            .arg("-c:a")
            .arg("aac")
            .arg("-b:a")
            .arg("128k")
            .arg("-f")
            .arg("hls")
            .arg("-hls_time")
            .arg("6")
            .arg("-hls_list_size")
            .arg("0")
            .arg("-hls_flags")
            .arg("temp_file")
            .arg("-hls_segment_filename")
            .arg(&segment_pattern)
            .arg(&playlist_path);

        let mut child = cmd
            .spawn()
            .map_err(|e| AppError::Internal(format!("Failed to spawn ffmpeg: {e}")))?;

        let sid_log = stream_id.clone();
        tokio::spawn(async move {
            match child.wait().await {
                Ok(status) => info!(stream_id = %sid_log, %status, "FFmpeg HLS transcode exited"),
                Err(e) => warn!(stream_id = %sid_log, error = %e, "FFmpeg HLS wait failed"),
            }
        });

        let handle = HlsStreamHandle {
            stream_id: stream_id.clone(),
            output_dir,
            playlist_path,
        };
        self.active.insert(stream_id, handle.clone());
        Ok(handle)
    }

    pub async fn close_stream(&self, stream_id: &str) {
        if let Some((_, handle)) = self.active.remove(stream_id) {
            let _ = tokio::fs::remove_dir_all(handle.output_dir).await;
        }
    }
}
