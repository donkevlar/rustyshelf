use dashmap::DashMap;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::path::PathBuf;
use std::sync::Arc;
use uuid::Uuid;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AudioTrackEntry {
    pub index: usize,
    pub start_offset: f64,
    pub duration: f64,
    pub title: String,
    pub content_url: String,
    pub mime_type: String,
    #[serde(skip_serializing)]
    pub file_path: PathBuf,
}

#[derive(Debug, Clone)]
pub struct ActivePlaybackSession {
    pub id: String,
    pub user_id: String,
    pub library_id: String,
    pub library_item_id: String,
    pub media_item_id: String,
    pub display_title: String,
    pub display_author: String,
    pub duration: f64,
    pub start_time: f64,
    pub current_time: f64,
    pub time_listening: f64,
    pub play_method: u8, // 0 = DirectPlay, 3 = Transcode
    pub audio_tracks: Vec<AudioTrackEntry>,
    pub updated_at: i64,
}

impl ActivePlaybackSession {
    pub fn to_client_json(&self) -> Value {
        json!({
            "id": self.id,
            "userId": self.user_id,
            "libraryId": self.library_id,
            "libraryItemId": self.library_item_id,
            "displayTitle": self.display_title,
            "displayAuthor": self.display_author,
            "duration": self.duration,
            "startTime": self.start_time,
            "currentTime": self.current_time,
            "timeListening": self.time_listening,
            "playMethod": self.play_method,
            "audioTracks": self.audio_tracks
        })
    }
}

/// Zero-DB in-memory active playback session registry.
#[derive(Clone, Default)]
pub struct PlaybackSessionManager {
    sessions: Arc<DashMap<String, ActivePlaybackSession>>,
}

impl PlaybackSessionManager {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn open_session(&self, mut session: ActivePlaybackSession) -> ActivePlaybackSession {
        if session.id.is_empty() {
            session.id = Uuid::new_v4().to_string();
        }
        // Rewrite content URLs to include the final session ID
        let sid = session.id.clone();
        for (i, t) in session.audio_tracks.iter_mut().enumerate() {
            t.index = i + 1;
            t.content_url = format!("/api/session/{sid}/track/{}", t.index);
        }
        self.sessions.insert(sid, session.clone());
        session
    }

    pub fn get(&self, session_id: &str) -> Option<ActivePlaybackSession> {
        self.sessions.get(session_id).map(|s| s.clone())
    }

    /// Zero-DB track path lookup for HTTP 206 Direct Play streaming hot path.
    pub fn get_track_path(&self, session_id: &str, track_index_1based: usize) -> Option<PathBuf> {
        let sess = self.sessions.get(session_id)?;
        sess.audio_tracks
            .iter()
            .find(|t| t.index == track_index_1based)
            .map(|t| t.file_path.clone())
    }

    pub fn sync_progress(
        &self,
        session_id: &str,
        user_id: &str,
        current_time: f64,
        time_listened_delta: f64,
    ) -> Option<ActivePlaybackSession> {
        let mut entry = self.sessions.get_mut(session_id)?;
        if entry.user_id != user_id {
            return None;
        }
        entry.current_time = current_time.max(0.0);
        entry.time_listening += time_listened_delta.max(0.0);
        entry.updated_at = chrono::Utc::now().timestamp_millis();
        Some(entry.clone())
    }

    pub fn close_session(&self, session_id: &str, user_id: &str) -> Option<ActivePlaybackSession> {
        let matches = self
            .sessions
            .get(session_id)
            .map(|s| s.user_id == user_id)
            .unwrap_or(false);
        if !matches {
            return None;
        }
        self.sessions.remove(session_id).map(|(_, s)| s)
    }
}
