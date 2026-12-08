use lofty::prelude::TaggedFileExt;
use lofty::probe::Probe;
use std::path::{Path, PathBuf};

/// Extract the first embedded cover picture from an audio file via `lofty`
/// and cache it on disk inside `cache_dir` (idempotent).
pub fn extract_embedded_cover(
    audio_path: &Path,
    item_id: &str,
    cache_dir: &Path,
) -> Option<PathBuf> {
    for ext in ["jpg", "png", "webp"] {
        let cached = cache_dir.join(format!("{item_id}.{ext}"));
        if cached.exists() {
            return Some(cached);
        }
    }

    let tagged = Probe::open(audio_path).ok()?.read().ok()?;
    let tag = tagged.primary_tag().or_else(|| tagged.first_tag())?;
    let pic = tag.pictures().first()?;
    let data = pic.data();
    if data.is_empty() {
        return None;
    }

    let ext = if data.starts_with(&[0x89, b'P', b'N', b'G']) {
        "png"
    } else if data.len() >= 12 && &data[0..4] == b"RIFF" && &data[8..12] == b"WEBP" {
        "webp"
    } else {
        "jpg"
    };

    std::fs::create_dir_all(cache_dir).ok()?;
    let out_path = cache_dir.join(format!("{item_id}.{ext}"));
    std::fs::write(&out_path, data).ok()?;
    Some(out_path)
}
