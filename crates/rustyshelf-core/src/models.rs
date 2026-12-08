use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashMap;

/// Server version string preserving SemVer 2.0.0 build metadata compatibility
/// with upstream Audiobookshelf mobile apps (`2.38.0`).
pub const SERVER_VERSION: &str = "2.38.0+rustyshelf.1";
pub const UPSTREAM_COMPAT_VERSION: &str = "2.38.0";

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum UserType {
    Root,
    Admin,
    User,
    Guest,
}

impl UserType {
    pub fn parse_lossy(s: &str) -> Self {
        match s.to_lowercase().as_str() {
            "root" => Self::Root,
            "admin" => Self::Admin,
            "guest" => Self::Guest,
            _ => Self::User,
        }
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Root => "root",
            Self::Admin => "admin",
            Self::User => "user",
            Self::Guest => "guest",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UserPermissions {
    #[serde(default)]
    pub download: bool,
    #[serde(default)]
    pub update: bool,
    #[serde(default)]
    pub delete: bool,
    #[serde(default)]
    pub upload: bool,
    #[serde(default = "default_true")]
    pub access_all_libraries: bool,
    #[serde(default = "default_true")]
    pub access_all_tags: bool,
    #[serde(default = "default_true")]
    pub access_explicit_content: bool,
    #[serde(default)]
    pub selected_tags_not_accessible: bool,
    #[serde(default = "default_true")]
    pub epub3_read_along: bool,
    #[serde(default)]
    pub libraries_accessible: Vec<String>,
    #[serde(default)]
    pub item_tags_selected: Vec<String>,
}

fn default_true() -> bool {
    true
}

impl Default for UserPermissions {
    fn default() -> Self {
        Self {
            download: true,
            update: false,
            delete: false,
            upload: false,
            access_all_libraries: true,
            access_all_tags: true,
            access_explicit_content: true,
            selected_tags_not_accessible: false,
            epub3_read_along: true,
            libraries_accessible: Vec::new(),
            item_tags_selected: Vec::new(),
        }
    }
}

/// Core User domain model mapped from the `users` SQLite table.
#[derive(Debug, Clone)]
pub struct User {
    pub id: String,
    pub username: String,
    pub email: Option<String>,
    pub pash: Option<String>,
    pub user_type: UserType,
    pub token: Option<String>,
    pub is_active: bool,
    pub is_locked: bool,
    pub last_seen: Option<i64>,
    pub created_at: i64,
    pub permissions: UserPermissions,
    pub bookmarks: Vec<Value>,
    pub extra_data: Value,
}

impl User {
    /// Extract per-user 1..=5 book ratings from `extraData.bookRatings`.
    pub fn book_ratings(&self) -> HashMap<String, u8> {
        let mut out = HashMap::new();
        if let Some(obj) = self
            .extra_data
            .get("bookRatings")
            .and_then(|v| v.as_object())
        {
            for (k, v) in obj {
                if let Some(n) = v.as_u64() {
                    if (1..=5).contains(&n) {
                        out.insert(k.clone(), n as u8);
                    }
                }
            }
        }
        out
    }

    /// Serialize to Audiobookshelf's `toOldJSONForBrowser()` wire shape.
    pub fn to_browser_json(&self, media_progress: Vec<Value>) -> UserForBrowser {
        let home_shelves_by_library = self
            .extra_data
            .get("homeShelvesByLibrary")
            .cloned()
            .unwrap_or_else(|| Value::Object(serde_json::Map::new()));
        let branding_color_scheme = self
            .extra_data
            .get("brandingColorScheme")
            .and_then(|v| v.as_str())
            .map(String::from);
        let branding_custom_colors = self.extra_data.get("brandingCustomColors").cloned();

        UserForBrowser {
            id: self.id.clone(),
            username: self.username.clone(),
            email: self.email.clone(),
            user_type: self.user_type.as_str().to_string(),
            token: self.token.clone().unwrap_or_default(),
            media_progress,
            series_hide_from_continue_listening: Vec::new(),
            bookmarks: self.bookmarks.clone(),
            is_active: self.is_active,
            is_locked: self.is_locked,
            last_seen: self.last_seen,
            created_at: self.created_at,
            permissions: self.permissions.clone(),
            libraries_accessible: self.permissions.libraries_accessible.clone(),
            item_tags_selected: self.permissions.item_tags_selected.clone(),
            has_open_id_link: self.extra_data.get("openIdSub").is_some(),
            book_ratings: self.book_ratings(),
            home_shelves_by_library,
            branding_color_scheme,
            branding_custom_colors,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UserForBrowser {
    pub id: String,
    pub username: String,
    pub email: Option<String>,
    #[serde(rename = "type")]
    pub user_type: String,
    pub token: String,
    pub media_progress: Vec<Value>,
    pub series_hide_from_continue_listening: Vec<String>,
    pub bookmarks: Vec<Value>,
    pub is_active: bool,
    pub is_locked: bool,
    pub last_seen: Option<i64>,
    pub created_at: i64,
    pub permissions: UserPermissions,
    pub libraries_accessible: Vec<String>,
    pub item_tags_selected: Vec<String>,
    #[serde(rename = "hasOpenIDLink")]
    pub has_open_id_link: bool,
    pub book_ratings: HashMap<String, u8>,
    pub home_shelves_by_library: Value,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub branding_color_scheme: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub branding_custom_colors: Option<Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LibraryFolderDto {
    pub id: String,
    pub full_path: String,
    pub library_id: String,
    pub added_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LibraryDto {
    pub id: String,
    pub name: String,
    pub folders: Vec<LibraryFolderDto>,
    pub display_order: i64,
    pub icon: String,
    pub media_type: String,
    pub provider: String,
    pub settings: Value,
    pub created_at: i64,
    pub last_update: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ServerRating {
    pub average_rating: f64,
    pub num_ratings: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BrandingResponse {
    pub title: String,
    pub subtitle: String,
    pub logo_url: Option<String>,
    pub color_scheme: String,
    pub custom_colors: Option<Value>,
}

impl Default for BrandingResponse {
    fn default() -> Self {
        Self {
            title: "RustyShelf".to_string(),
            subtitle: "Audiobookshelf Plus (Rust)".to_string(),
            logo_url: None,
            color_scheme: "default".to_string(),
            custom_colors: None,
        }
    }
}

/// Extract `hasEpub3` strictly matching `LibraryItem.hasEpub3` in Audiobookshelf Plus:
/// requires `isEpub3 && hasMediaOverlays && hasEmbeddedAudio`.
pub fn compute_has_epub3(extra_data: &Value, ebook_file: Option<&Value>) -> bool {
    if let Some(ef) = extra_data.get("epub3File") {
        let is_epub3 = ef.get("isEpub3").and_then(|v| v.as_bool()).unwrap_or(false);
        let has_overlays = ef
            .get("hasMediaOverlays")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        let has_audio = ef
            .get("hasEmbeddedAudio")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        if is_epub3 && has_overlays && has_audio {
            return true;
        }
    }
    if let Some(eb) = ebook_file {
        let has_overlays = eb
            .get("hasMediaOverlays")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        let has_audio = eb
            .get("hasEmbeddedAudio")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        if has_overlays && has_audio {
            return true;
        }
    }
    false
}
