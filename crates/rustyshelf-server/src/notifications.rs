use crate::state::{AdminUser, ApiError, AppState, AuthUser};
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::Json;
use chrono::Utc;
use rustyshelf_core::models::{User, SERVER_VERSION};
use rustyshelf_core::rbac::AccessCheckItem;
use rustyshelf_core::AppError;
use rustyshelf_notify::{
    dispatch_notification_rule, send_ebook_to_ereader, send_test_email,
    supported_notification_events, EmailSettings, EreaderDevice, NotificationRule,
    NotificationSettings,
};
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::PathBuf;
use tracing::warn;

pub async fn load_notification_settings(state: &AppState) -> NotificationSettings {
    state
        .db
        .get_setting_json("notification-settings")
        .await
        .ok()
        .flatten()
        .and_then(|v| serde_json::from_value(v).ok())
        .unwrap_or_default()
}

pub async fn save_notification_settings(
    state: &AppState,
    settings: &NotificationSettings,
) -> Result<(), AppError> {
    let val = serde_json::to_value(settings).map_err(|e| AppError::Internal(e.to_string()))?;
    state
        .db
        .set_setting_json("notification-settings", &val)
        .await?;
    state.socket.admin_emitter("notifications_updated", &val);
    Ok(())
}

pub async fn load_email_settings(state: &AppState) -> EmailSettings {
    state
        .db
        .get_setting_json("email-settings")
        .await
        .ok()
        .flatten()
        .and_then(|v| serde_json::from_value(v).ok())
        .unwrap_or_default()
}

pub async fn save_email_settings(
    state: &AppState,
    settings: &EmailSettings,
) -> Result<(), AppError> {
    let val = serde_json::to_value(settings).map_err(|e| AppError::Internal(e.to_string()))?;
    state.db.set_setting_json("email-settings", &val).await?;
    Ok(())
}

/// Fire all enabled notification rules matching `event_name` (and optional `library_id`) asynchronously.
pub fn spawn_notification_event(
    state: AppState,
    event_name: &'static str,
    library_id: Option<String>,
    vars: HashMap<String, String>,
) {
    tokio::spawn(async move {
        let mut settings = load_notification_settings(&state).await;
        let matching_indices: Vec<usize> = settings
            .notifications
            .iter()
            .enumerate()
            .filter(|(_, r)| {
                r.enabled
                    && r.event_name == event_name
                    && (r.library_id.is_none()
                        || r.library_id.as_deref() == Some("")
                        || r.library_id == library_id)
            })
            .map(|(i, _)| i)
            .collect();

        if matching_indices.is_empty() {
            return;
        }

        let mut dirty = false;
        let settings_snapshot = settings.clone();
        for idx in matching_indices {
            let rule_snapshot = settings.notifications[idx].clone();
            match dispatch_notification_rule(&settings_snapshot, &rule_snapshot, &vars).await {
                Ok(()) => {
                    let r = &mut settings.notifications[idx];
                    r.last_fired_at = Some(Utc::now().timestamp_millis());
                    r.last_attempt_failed = false;
                    r.num_consecutive_failed_attempts = 0;
                    r.num_times_fired += 1;
                    dirty = true;
                }
                Err(e) => {
                    warn!(event = event_name, rule_id = %rule_snapshot.id, error = %e, "Notification dispatch failed");
                    let r = &mut settings.notifications[idx];
                    r.last_attempt_failed = true;
                    r.num_consecutive_failed_attempts += 1;
                    if settings.max_failed_attempts > 0
                        && r.num_consecutive_failed_attempts >= settings.max_failed_attempts
                    {
                        r.enabled = false;
                    }
                    dirty = true;
                }
            }
        }
        if dirty {
            let _ = save_notification_settings(&state, &settings).await;
        }
    });
}

/// `GET /api/notifications` — Return notification settings + supported events catalog (admin).
pub async fn get_notifications(
    State(state): State<AppState>,
    AdminUser(_): AdminUser,
) -> Result<Json<Value>, ApiError> {
    let settings = load_notification_settings(&state).await;
    Ok(Json(json!({
        "data": {
            "events": supported_notification_events(),
        },
        "settings": settings,
    })))
}

/// `GET /api/notificationdata` — Return supported notification events catalog (admin).
pub async fn get_notification_data(AdminUser(_): AdminUser) -> Json<Value> {
    Json(json!({
        "events": supported_notification_events(),
    }))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateNotificationSettingsPayload {
    pub apprise_type: Option<String>,
    pub apprise_api_url: Option<String>,
    pub max_failed_attempts: Option<u32>,
    pub max_notification_queue: Option<u32>,
    pub notification_delay: Option<u64>,
}

/// `PATCH /api/notifications` — Update global notification settings (admin).
pub async fn update_notification_settings(
    State(state): State<AppState>,
    AdminUser(_): AdminUser,
    Json(payload): Json<UpdateNotificationSettingsPayload>,
) -> Result<Json<Value>, ApiError> {
    let mut settings = load_notification_settings(&state).await;
    if let Some(t) = payload.apprise_type {
        settings.apprise_type = t;
    }
    if let Some(u) = payload.apprise_api_url {
        settings.apprise_api_url = if u.trim().is_empty() {
            None
        } else {
            Some(u.trim().to_string())
        };
    }
    if let Some(m) = payload.max_failed_attempts {
        settings.max_failed_attempts = m;
    }
    if let Some(q) = payload.max_notification_queue {
        settings.max_notification_queue = q;
    }
    if let Some(d) = payload.notification_delay {
        settings.notification_delay = d;
    }
    save_notification_settings(&state, &settings).await?;
    Ok(Json(json!({ "settings": settings })))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateNotificationPayload {
    pub library_id: Option<String>,
    pub event_name: String,
    #[serde(default)]
    pub urls: Vec<String>,
    #[serde(default)]
    pub title_template: String,
    #[serde(default)]
    pub body_template: String,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(rename = "type", default = "default_info")]
    pub notification_type: String,
}

fn default_true() -> bool {
    true
}
fn default_info() -> String {
    "info".to_string()
}

/// `POST /api/notifications` — Create a new notification rule (admin).
pub async fn create_notification(
    State(state): State<AppState>,
    AdminUser(_): AdminUser,
    Json(payload): Json<CreateNotificationPayload>,
) -> Result<Json<Value>, ApiError> {
    if payload.event_name.trim().is_empty() {
        return Err(ApiError(AppError::BadRequest(
            "eventName is required".to_string(),
        )));
    }
    let mut settings = load_notification_settings(&state).await;
    let rule = NotificationRule {
        id: uuid::Uuid::new_v4().to_string(),
        library_id: payload.library_id.filter(|s| !s.trim().is_empty()),
        event_name: payload.event_name.trim().to_string(),
        urls: payload.urls,
        title_template: payload.title_template,
        body_template: payload.body_template,
        enabled: payload.enabled,
        notification_type: payload.notification_type,
        use_title_template: true,
        use_body_template: true,
        last_fired_at: None,
        last_attempt_failed: false,
        num_consecutive_failed_attempts: 0,
        num_times_fired: 0,
        created_at: Utc::now().timestamp_millis(),
    };
    settings.notifications.push(rule.clone());
    save_notification_settings(&state, &settings).await?;
    Ok(Json(json!({
        "notification": rule,
        "settings": settings,
    })))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateNotificationRulePayload {
    pub library_id: Option<String>,
    pub event_name: Option<String>,
    pub urls: Option<Vec<String>>,
    pub title_template: Option<String>,
    pub body_template: Option<String>,
    pub enabled: Option<bool>,
    #[serde(rename = "type")]
    pub notification_type: Option<String>,
}

/// `PATCH /api/notifications/{id}` — Update a notification rule (admin).
pub async fn update_notification_rule(
    State(state): State<AppState>,
    AdminUser(_): AdminUser,
    Path(id): Path<String>,
    Json(payload): Json<UpdateNotificationRulePayload>,
) -> Result<Json<Value>, ApiError> {
    let mut settings = load_notification_settings(&state).await;
    let Some(rule) = settings.notifications.iter_mut().find(|r| r.id == id) else {
        return Err(ApiError(AppError::NotFound(
            "Notification rule not found".to_string(),
        )));
    };
    if let Some(lib) = payload.library_id {
        rule.library_id = if lib.trim().is_empty() {
            None
        } else {
            Some(lib)
        };
    }
    if let Some(ev) = payload.event_name {
        rule.event_name = ev;
    }
    if let Some(urls) = payload.urls {
        rule.urls = urls;
    }
    if let Some(t) = payload.title_template {
        rule.title_template = t;
    }
    if let Some(b) = payload.body_template {
        rule.body_template = b;
    }
    if let Some(en) = payload.enabled {
        rule.enabled = en;
        if en {
            rule.num_consecutive_failed_attempts = 0;
        }
    }
    if let Some(nt) = payload.notification_type {
        rule.notification_type = nt;
    }
    save_notification_settings(&state, &settings).await?;
    Ok(Json(json!({ "settings": settings })))
}

/// `DELETE /api/notifications/{id}` — Delete a notification rule (admin).
pub async fn delete_notification_rule(
    State(state): State<AppState>,
    AdminUser(_): AdminUser,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    let mut settings = load_notification_settings(&state).await;
    let before = settings.notifications.len();
    settings.notifications.retain(|r| r.id != id);
    if settings.notifications.len() == before {
        return Err(ApiError(AppError::NotFound(
            "Notification rule not found".to_string(),
        )));
    }
    save_notification_settings(&state, &settings).await?;
    Ok(Json(json!({ "settings": settings })))
}

/// `GET /api/notifications/{id}/test` — Fire a live test notification for a rule (admin).
pub async fn test_notification_rule(
    State(state): State<AppState>,
    AdminUser(admin): AdminUser,
    Path(id): Path<String>,
) -> Result<StatusCode, ApiError> {
    let settings = load_notification_settings(&state).await;
    let Some(rule) = settings.notifications.iter().find(|r| r.id == id) else {
        return Err(ApiError(AppError::NotFound(
            "Notification rule not found".to_string(),
        )));
    };
    let mut vars = HashMap::new();
    vars.insert("version".into(), SERVER_VERSION.to_string());
    vars.insert("username".into(), admin.username);
    vars.insert("libraryName".into(), "Test Library".into());
    vars.insert("mediaTitle".into(), "Test Audiobook".into());
    vars.insert("mediaAuthor".into(), "Test Author".into());
    vars.insert(
        "backupPath".into(),
        "/metadata/backups/test.audiobookshelf".into(),
    );
    vars.insert("backupSize".into(), "1048576".into());

    dispatch_notification_rule(&settings, rule, &vars).await?;
    Ok(StatusCode::OK)
}

/// `GET /api/emails/settings` — Retrieve SMTP & eReader device settings (admin).
pub async fn get_email_settings(
    State(state): State<AppState>,
    AdminUser(_): AdminUser,
) -> Result<Json<Value>, ApiError> {
    let settings = load_email_settings(&state).await;
    Ok(Json(json!({ "settings": settings })))
}

/// `PATCH /api/emails/settings` — Update SMTP email settings (admin).
pub async fn update_email_settings(
    State(state): State<AppState>,
    AdminUser(_): AdminUser,
    Json(payload): Json<Value>,
) -> Result<Json<Value>, ApiError> {
    let mut settings = load_email_settings(&state).await;
    if let Some(h) = payload.get("host").and_then(|v| v.as_str()) {
        settings.host = if h.trim().is_empty() {
            None
        } else {
            Some(h.trim().to_string())
        };
    }
    if let Some(p) = payload.get("port").and_then(|v| v.as_u64()) {
        settings.port = p as u16;
    }
    if let Some(s) = payload.get("secure").and_then(|v| v.as_bool()) {
        settings.secure = s;
    }
    if let Some(r) = payload.get("rejectUnauthorized").and_then(|v| v.as_bool()) {
        settings.reject_unauthorized = r;
    }
    if let Some(u) = payload.get("user").and_then(|v| v.as_str()) {
        settings.user = if u.trim().is_empty() {
            None
        } else {
            Some(u.trim().to_string())
        };
    }
    if let Some(p) = payload.get("pass").and_then(|v| v.as_str()) {
        settings.pass = if p.is_empty() {
            None
        } else {
            Some(p.to_string())
        };
    }
    if let Some(f) = payload.get("fromAddress").and_then(|v| v.as_str()) {
        settings.from_address = if f.trim().is_empty() {
            None
        } else {
            Some(f.trim().to_string())
        };
    }
    if let Some(t) = payload.get("testAddress").and_then(|v| v.as_str()) {
        settings.test_address = if t.trim().is_empty() {
            None
        } else {
            Some(t.trim().to_string())
        };
    }
    save_email_settings(&state, &settings).await?;
    Ok(Json(json!({ "settings": settings })))
}

/// `POST /api/emails/test` — Send a test email via configured SMTP (admin).
pub async fn test_email_endpoint(
    State(state): State<AppState>,
    AdminUser(_): AdminUser,
) -> Result<StatusCode, ApiError> {
    let settings = load_email_settings(&state).await;
    send_test_email(&settings).await?;
    Ok(StatusCode::OK)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateEreaderDevicesPayload {
    pub ereader_devices: Vec<EreaderDevice>,
}

/// `PATCH /api/emails/ereader-devices` — Update configured Kindle/Kobo eReader devices (admin).
pub async fn update_ereader_devices(
    State(state): State<AppState>,
    AdminUser(_): AdminUser,
    Json(payload): Json<UpdateEreaderDevicesPayload>,
) -> Result<Json<Value>, ApiError> {
    let mut settings = load_email_settings(&state).await;
    settings.ereader_devices = payload.ereader_devices;
    save_email_settings(&state, &settings).await?;
    Ok(Json(json!({ "ereaderDevices": settings.ereader_devices })))
}

fn can_use_ereader_device(user: &User, device: &EreaderDevice) -> bool {
    if user.is_admin_or_up() {
        return true;
    }
    match device.availability_option.as_str() {
        "guestOrUp" => true,
        "userOrUp" => !user.is_guest(),
        "specificUsers" => device.users.iter().any(|uid| uid == &user.id),
        _ => false,
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SendEbookPayload {
    pub library_item_id: String,
    pub device_name: String,
}

/// `POST /api/emails/send-ebook-to-device` — Email an item's ebook/EPUB3 to a configured eReader.
pub async fn send_ebook_to_device_endpoint(
    State(state): State<AppState>,
    AuthUser(user): AuthUser,
    Json(payload): Json<SendEbookPayload>,
) -> Result<StatusCode, ApiError> {
    let settings = load_email_settings(&state).await;
    let Some(device) = settings
        .ereader_devices
        .iter()
        .find(|d| d.name == payload.device_name)
    else {
        return Err(ApiError(AppError::NotFound(
            "eReader device not found".to_string(),
        )));
    };
    if !can_use_ereader_device(&user, device) {
        return Err(ApiError(AppError::Forbidden(
            "User is not allowed to send to this eReader device".to_string(),
        )));
    }

    let item = state
        .db
        .get_item_expanded_by_id(&payload.library_item_id)
        .await?
        .ok_or_else(|| ApiError(AppError::NotFound("Library item not found".to_string())))?;

    let lib_id = item.get("libraryId").and_then(|v| v.as_str()).unwrap_or("");
    let explicit = item
        .pointer("/media/metadata/explicit")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let tags: Vec<String> = item
        .pointer("/media/tags")
        .and_then(|v| v.as_array())
        .map(|a| {
            a.iter()
                .filter_map(|x| x.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default();
    if !user.can_access_library_item(&AccessCheckItem {
        library_id: lib_id,
        explicit,
        tags: &tags,
    }) {
        return Err(ApiError(AppError::Forbidden(
            "Access denied to library item".to_string(),
        )));
    }

    let ebook_path_str = item
        .pointer("/media/ebookFile/metadata/path")
        .or_else(|| item.pointer("/epub3File/metadata/path"))
        .and_then(|v| v.as_str())
        .ok_or_else(|| {
            ApiError(AppError::BadRequest(
                "Library item does not have an ebook file".to_string(),
            ))
        })?;
    let title = item
        .pointer("/media/metadata/title")
        .and_then(|v| v.as_str())
        .unwrap_or("Ebook");

    send_ebook_to_ereader(
        &settings,
        &device.email,
        title,
        &PathBuf::from(ebook_path_str),
    )
    .await?;
    Ok(StatusCode::OK)
}
