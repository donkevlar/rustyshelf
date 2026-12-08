use lofty::prelude::TaggedFileExt;
use lofty::probe::Probe;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// Extract the first embedded cover picture from an audio file via `lofty`
/// (checking all tags, with an `ffmpeg` fallback for quirky M4B containers)
/// and cache it on disk inside `cache_dir` (idempotent).
pub fn extract_embedded_cover(
    audio_path: &Path,
    item_id: &str,
    cache_dir: &Path,
) -> Option<PathBuf> {
    for ext in ["jpg", "png", "webp"] {
        let cached = cache_dir.join(format!("{item_id}.{ext}"));
        if cached.exists()
            && std::fs::metadata(&cached)
                .map(|m| m.len() > 0)
                .unwrap_or(false)
        {
            return Some(cached);
        }
    }

    // 1. Fast native Rust extraction via `lofty` across ALL tags in the container
    if let Ok(probe) = Probe::open(audio_path) {
        if let Ok(tagged) = probe.read() {
            if let Some(pic) = tagged.tags().iter().flat_map(|t| t.pictures()).next() {
                let data = pic.data();
                if !data.is_empty() {
                    let ext = if data.starts_with(&[0x89, b'P', b'N', b'G']) {
                        "png"
                    } else if data.len() >= 12 && &data[0..4] == b"RIFF" && &data[8..12] == b"WEBP"
                    {
                        "webp"
                    } else {
                        "jpg"
                    };
                    if std::fs::create_dir_all(cache_dir).is_ok() {
                        let out_path = cache_dir.join(format!("{item_id}.{ext}"));
                        if std::fs::write(&out_path, data).is_ok() {
                            return Some(out_path);
                        }
                    }
                }
            }
        }
    }

    // 2. Fallback to `ffmpeg` for M4B / MP4 / Audible files with non-standard atoms
    if std::fs::create_dir_all(cache_dir).is_err() {
        return None;
    }
    let out_jpg = cache_dir.join(format!("{item_id}.jpg"));
    let status = Command::new("ffmpeg")
        .args(["-y", "-loglevel", "error", "-i"])
        .arg(audio_path)
        .args(["-an", "-map", "0:v:0", "-frames:v", "1"])
        .arg(&out_jpg)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();

    if let Ok(st) = status {
        if st.success()
            && std::fs::metadata(&out_jpg)
                .map(|m| m.len() > 0)
                .unwrap_or(false)
        {
            return Some(out_jpg);
        }
    }
    let _ = std::fs::remove_file(&out_jpg);
    None
}
