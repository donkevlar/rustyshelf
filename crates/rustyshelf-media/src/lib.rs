pub mod cover;
pub mod hls;
pub mod probe;
pub mod range;
pub mod session;
pub mod tools;

pub use cover::extract_embedded_cover;
pub use hls::HlsStreamManager;
pub use probe::{probe_audio_file, AudioProbeResult};
pub use range::serve_file_range;
pub use session::{ActivePlaybackSession, AudioTrackEntry, PlaybackSessionManager};
pub use tools::{
    build_concat_list, build_ffmetadata, embed_metadata_into_file, encode_m4b, AudioTaskManager,
    AudioToolTask, BookChapterMeta, BookTagMetadata, EncodeM4bOptions,
};
