pub mod parser;

pub use parser::{
    create_audio_stripped_epub, parse_epub3_media_overlays, parse_smil_clock_value,
    resolve_epub_path, Epub3OverlayManifest, SmilAudioTrack, SmilCue,
};
