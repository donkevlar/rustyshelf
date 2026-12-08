use crate::discord::{build_book_embed, send_discord_embed, BookNotificationEvent};
use rustyshelf_core::{AppError, AppResult};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::time::Duration;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NotificationRule {
    pub id: String,
    #[serde(default)]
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
    #[serde(rename = "type", default = "default_type")]
    pub notification_type: String,
    #[serde(default = "default_true")]
    pub use_title_template: bool,
    #[serde(default = "default_true")]
    pub use_body_template: bool,
    #[serde(default)]
    pub last_fired_at: Option<i64>,
    #[serde(default)]
    pub last_attempt_failed: bool,
    #[serde(default)]
    pub num_consecutive_failed_attempts: u32,
    #[serde(default)]
    pub num_times_fired: u64,
    #[serde(default)]
    pub created_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NotificationSettings {
    #[serde(default = "default_settings_id")]
    pub id: String,
    #[serde(default = "default_apprise_type")]
    pub apprise_type: String,
    #[serde(default)]
    pub apprise_api_url: Option<String>,
    #[serde(default)]
    pub notifications: Vec<NotificationRule>,
    #[serde(default = "default_max_failed")]
    pub max_failed_attempts: u32,
    #[serde(default = "default_max_queue")]
    pub max_notification_queue: u32,
    #[serde(default = "default_delay")]
    pub notification_delay: u64,
}

fn default_true() -> bool {
    true
}
fn default_type() -> String {
    "info".to_string()
}
fn default_settings_id() -> String {
    "notification-settings".to_string()
}
fn default_apprise_type() -> String {
    "api".to_string()
}
fn default_max_failed() -> u32 {
    5
}
fn default_max_queue() -> u32 {
    20
}
fn default_delay() -> u64 {
    1000
}

impl Default for NotificationSettings {
    fn default() -> Self {
        Self {
            id: default_settings_id(),
            apprise_type: default_apprise_type(),
            apprise_api_url: None,
            notifications: Vec::new(),
            max_failed_attempts: default_max_failed(),
            max_notification_queue: default_max_queue(),
            notification_delay: default_delay(),
        }
    }
}

/// Catalog of supported notification events (matches upstream Audiobookshelf Web UI).
pub fn supported_notification_events() -> Vec<Value> {
    vec![
        json!({
            "name": "onTest",
            "requiresLibrary": false,
            "description": "Event for testing the notification system",
            "variables": ["version"],
            "defaults": {
                "title": "Test Notification on RustyShelf",
                "body": "Test notification body for v{{version}}."
            }
        }),
        json!({
            "name": "onBookAdded",
            "requiresLibrary": true,
            "description": "Triggered when a new book is added to a library",
            "variables": ["libraryName", "mediaTitle", "mediaAuthor", "mediaUrl", "coverUrl"],
            "defaults": {
                "title": "New Book Added: {{mediaTitle}}",
                "body": "{{mediaTitle}} by {{mediaAuthor}} was added to {{libraryName}}."
            }
        }),
        json!({
            "name": "onBookStarted",
            "requiresLibrary": true,
            "description": "Triggered when a user starts listening to a book",
            "variables": ["libraryName", "mediaTitle", "mediaAuthor", "username", "mediaUrl", "coverUrl"],
            "defaults": {
                "title": "{{username}} started {{mediaTitle}}",
                "body": "{{username}} started listening to {{mediaTitle}} by {{mediaAuthor}}."
            }
        }),
        json!({
            "name": "onBookFinished",
            "requiresLibrary": true,
            "description": "Triggered when a user finishes listening to a book",
            "variables": ["libraryName", "mediaTitle", "mediaAuthor", "username", "mediaUrl", "coverUrl"],
            "defaults": {
                "title": "{{username}} finished {{mediaTitle}}",
                "body": "{{username}} finished {{mediaTitle}} by {{mediaAuthor}} in {{libraryName}}."
            }
        }),
        json!({
            "name": "onBackupCompleted",
            "requiresLibrary": false,
            "description": "Triggered when a scheduled or manual server backup completes",
            "variables": ["backupPath", "backupSize"],
            "defaults": {
                "title": "RustyShelf Backup Completed",
                "body": "Backup saved to {{backupPath}} ({{backupSize}} bytes)."
            }
        }),
        json!({
            "name": "onPodcastEpisodeDownloaded",
            "requiresLibrary": true,
            "description": "Triggered when a podcast episode is downloaded",
            "variables": ["libraryName", "podcastTitle", "episodeTitle"],
            "defaults": {
                "title": "New Episode: {{episodeTitle}}",
                "body": "{{episodeTitle}} from {{podcastTitle}} was downloaded to {{libraryName}}."
            }
        }),
    ]
}

/// Replace `{{varName}}` placeholders with supplied variable values.
pub fn render_template(template: &str, vars: &HashMap<String, String>) -> String {
    let mut out = template.to_string();
    for (k, v) in vars {
        let token = format!("{{{{{k}}}}}");
        out = out.replace(&token, v);
    }
    out
}

fn is_discord_webhook_url(url: &str) -> bool {
    let lower = url.trim().to_ascii_lowercase();
    lower.starts_with("https://discord.com/api/webhooks/")
        || lower.starts_with("https://discordapp.com/api/webhooks/")
        || lower.starts_with("https://ptb.discord.com/api/webhooks/")
        || lower.starts_with("https://canary.discord.com/api/webhooks/")
}

fn is_generic_http_webhook(url: &str) -> bool {
    let lower = url.trim().to_ascii_lowercase();
    lower.starts_with("http://")
        || lower.starts_with("https://")
        || lower.starts_with("json://")
        || lower.starts_with("jsons://")
}

fn normalize_webhook_url(url: &str) -> String {
    let trimmed = url.trim();
    if let Some(rest) = trimmed.strip_prefix("json://") {
        format!("http://{rest}")
    } else if let Some(rest) = trimmed.strip_prefix("jsons://") {
        format!("https://{rest}")
    } else {
        trimmed.to_string()
    }
}

/// Dispatch a notification rule across Discord webhooks, Generic JSON webhooks, and/or Apprise API.
pub async fn dispatch_notification_rule(
    settings: &NotificationSettings,
    rule: &NotificationRule,
    vars: &HashMap<String, String>,
) -> AppResult<()> {
    if rule.urls.is_empty() {
        return Err(AppError::BadRequest(
            "Notification rule has no target URLs".to_string(),
        ));
    }

    let title = render_template(&rule.title_template, vars);
    let body = render_template(&rule.body_template, vars);

    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(12))
        .user_agent("RustyShelf/0.1")
        .build()
        .map_err(|e| AppError::Internal(e.to_string()))?;

    let mut apprise_urls: Vec<String> = Vec::new();
    let mut errors: Vec<String> = Vec::new();

    for raw_url in &rule.urls {
        let u = raw_url.trim();
        if u.is_empty() {
            continue;
        }

        if is_discord_webhook_url(u) {
            let payload = if matches!(
                rule.event_name.as_str(),
                "onBookAdded" | "onBookStarted" | "onBookFinished"
            ) {
                build_book_embed(&BookNotificationEvent {
                    event_name: rule.event_name.clone(),
                    title: vars
                        .get("mediaTitle")
                        .cloned()
                        .unwrap_or_else(|| title.clone()),
                    author: vars
                        .get("mediaAuthor")
                        .cloned()
                        .unwrap_or_else(|| "Unknown Author".to_string()),
                    library_name: vars
                        .get("libraryName")
                        .cloned()
                        .unwrap_or_else(|| "Library".to_string()),
                    username: vars.get("username").cloned(),
                    item_url: vars.get("mediaUrl").cloned(),
                    cover_url: vars.get("coverUrl").cloned(),
                    accent_color: match rule.notification_type.as_str() {
                        "success" => 0x22c55e,
                        "warning" => 0xf59e0b,
                        "failure" => 0xef4444,
                        _ => 0x3b82f6,
                    },
                })
            } else {
                json!({
                    "username": "RustyShelf",
                    "embeds": [{
                        "title": title,
                        "description": body,
                        "color": 0x3b82f6,
                        "timestamp": chrono::Utc::now().to_rfc3339()
                    }]
                })
            };
            if let Err(e) = send_discord_embed(u, &payload).await {
                errors.push(e.to_string());
            }
        } else if is_generic_http_webhook(u) {
            let target = normalize_webhook_url(u);
            let payload = json!({
                "eventName": rule.event_name,
                "title": title,
                "body": body,
                "type": rule.notification_type,
                "timestamp": chrono::Utc::now().to_rfc3339(),
                "variables": vars,
            });
            match client.post(&target).json(&payload).send().await {
                Ok(resp) if resp.status().is_success() => {}
                Ok(resp) => {
                    errors.push(format!("Webhook {target} returned HTTP {}", resp.status()));
                }
                Err(e) => {
                    errors.push(format!("Webhook {target} failed: {e}"));
                }
            }
        } else {
            apprise_urls.push(u.to_string());
        }
    }

    if !apprise_urls.is_empty() {
        let Some(apprise_api) = settings
            .apprise_api_url
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            errors.push("Apprise API URL is not configured for non-HTTP notification URLs".into());
            return Err(AppError::BadRequest(errors.join("; ")));
        };

        let payload = json!({
            "urls": apprise_urls.join(","),
            "title": title,
            "body": body,
            "type": rule.notification_type,
        });
        match client.post(apprise_api).json(&payload).send().await {
            Ok(resp) if resp.status().is_success() => {}
            Ok(resp) => {
                errors.push(format!("Apprise API returned HTTP {}", resp.status()));
            }
            Err(e) => {
                errors.push(format!("Apprise API request failed: {e}"));
            }
        }
    }

    if !errors.is_empty() {
        return Err(AppError::BadRequest(errors.join("; ")));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renders_notification_templates_and_detects_channels() {
        let mut vars = HashMap::new();
        vars.insert("mediaTitle".into(), "Dune".into());
        vars.insert("mediaAuthor".into(), "Frank Herbert".into());
        vars.insert("username".into(), "kevin".into());

        let out = render_template(
            "{{username}} finished {{mediaTitle}} by {{mediaAuthor}}",
            &vars,
        );
        assert_eq!(out, "kevin finished Dune by Frank Herbert");

        assert!(is_discord_webhook_url(
            "https://discord.com/api/webhooks/123456/abcdef"
        ));
        assert!(is_generic_http_webhook("https://hooks.example.com/abs"));
        assert!(is_generic_http_webhook("jsons://hooks.example.com/abs"));
        assert!(!is_generic_http_webhook("ntfy://ntfy.sh/mytopic"));
    }
}
