use lofty::prelude::{Accessor, AudioFile, TaggedFileExt};
use lofty::probe::Probe;
use lofty::tag::ItemKey;
use serde::{Deserialize, Serialize};
use std::path::Path;

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct AudioProbeResult {
    pub duration: f64,
    pub bit_rate: u32,
    pub channels: u8,
    pub title: Option<String>,
    pub subtitle: Option<String>,
    pub artist: Option<String>,
    pub album_artist: Option<String>,
    pub narrator: Option<String>,
    pub album: Option<String>,
    pub year: Option<String>,
    pub genre: Option<String>,
    pub publisher: Option<String>,
    pub description: Option<String>,
    pub language: Option<String>,
    pub series: Option<String>,
    pub series_part: Option<String>,
    pub asin: Option<String>,
    pub isbn: Option<String>,
    pub has_embedded_cover: bool,
}

fn first_non_empty(tag: &lofty::tag::Tag, keys: &[ItemKey]) -> Option<String> {
    for key in keys {
        if let Some(val) = tag.get_string(key) {
            let trimmed = val.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_string());
            }
        }
    }
    None
}

fn first_unknown(tag: &lofty::tag::Tag, names: &[&str]) -> Option<String> {
    for item in tag.items() {
        if let ItemKey::Unknown(k) = item.key() {
            if names.iter().any(|n| k.eq_ignore_ascii_case(n)) {
                if let Some(val) = item.value().text() {
                    let trimmed = val.trim();
                    if !trimmed.is_empty() {
                        return Some(trimmed.to_string());
                    }
                }
            }
        }
    }
    None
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

    // Inspect primary tag, falling back across all tags for fields like cover art or custom atoms
    let tags: Vec<&lofty::tag::Tag> = tagged.tags().iter().collect();
    if let Some(tag) = tagged.primary_tag().or_else(|| tagged.first_tag()) {
        out.title = tag
            .title()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        out.artist = tag
            .artist()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        out.album = tag
            .album()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        out.year = tag.year().map(|y| y.to_string()).or_else(|| {
            first_non_empty(tag, &[ItemKey::RecordingDate, ItemKey::ReleaseDate])
                .and_then(|d| d.split('-').next().map(str::to_string))
        });
        out.genre = tag
            .genre()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        out.album_artist = first_non_empty(tag, &[ItemKey::AlbumArtist]);
        out.narrator = first_non_empty(tag, &[ItemKey::Composer])
            .or_else(|| first_unknown(tag, &["NARRATOR", "NARRATEDBY", "TXXX:NARRATOR"]));
        out.subtitle = first_non_empty(tag, &[ItemKey::TrackSubtitle, ItemKey::ContentGroup])
            .or_else(|| first_unknown(tag, &["SUBTITLE"]));
        out.publisher = first_non_empty(tag, &[ItemKey::Publisher])
            .or_else(|| first_unknown(tag, &["PUBLISHER"]));
        out.description = first_non_empty(tag, &[ItemKey::Description, ItemKey::Comment])
            .or_else(|| first_unknown(tag, &["DESCRIPTION", "LONGDESC", "DES"]));
        out.language = first_non_empty(tag, &[ItemKey::Language]);
        out.series = first_non_empty(tag, &[ItemKey::Movement])
            .or_else(|| first_unknown(tag, &["SERIES", "MVNM", "SHOW"]));
        out.series_part = first_non_empty(tag, &[ItemKey::MovementNumber])
            .or_else(|| first_unknown(tag, &["SERIES-PART", "SERIESPART", "MVIN"]));
        out.asin = first_unknown(
            tag,
            &["ASIN", "AUDIBLE_ASIN", "CDEK", "----:com.apple.iTunes:ASIN"],
        );
        out.isbn = first_unknown(tag, &["ISBN", "----:com.apple.iTunes:ISBN"]);
    }

    out.has_embedded_cover = tags.iter().any(|t| !t.pictures().is_empty());

    Some(out)
}
