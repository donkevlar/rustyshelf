use lofty::prelude::{Accessor, AudioFile, TaggedFileExt};
use lofty::probe::Probe;
use serde::{Deserialize, Serialize};
use std::path::Path;

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct AudioProbeResult {
    pub duration: f64,
    pub bit_rate: u32,
    pub channels: u8,
    pub title: Option<String>,
    pub artist: Option<String>,
    pub album: Option<String>,
    pub year: Option<String>,
    pub genre: Option<String>,
    pub has_embedded_cover: bool,
}

/// Fast native Rust audio metadata & duration probe via `lofty` (avoids spawning `ffprobe` per file).
pub fn probe_audio_file(path: &Path) -> Option<AudioProbeResult> {
    let tagged = Probe::open(path).ok()?.read().ok()?;
    let props = tagged.properties();
    let mut out = AudioProbeResult {
        duration: props.duration().as_secs_f64(),
        bit_rate: props.audio_bitrate().unwrap_or(0) * 1000,
        channels: props.channels().unwrap_or(0),
        ..Default::default()
    };

    if let Some(tag) = tagged.primary_tag().or_else(|| tagged.first_tag()) {
        out.title = tag.title().map(|s| s.to_string());
        out.artist = tag.artist().map(|s| s.to_string());
        out.album = tag.album().map(|s| s.to_string());
        out.year = tag.year().map(|y| y.to_string());
        out.genre = tag.genre().map(|s| s.to_string());
        out.has_embedded_cover = !tag.pictures().is_empty();
    }

    Some(out)
}
