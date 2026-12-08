use rustyshelf_core::{AppError, AppResult};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::time::Duration;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BookNotificationEvent {
    pub event_name: String, // onBookAdded | onBookStarted | onBookFinished
    pub title: String,
    pub author: String,
    pub library_name: String,
    pub username: Option<String>,
    pub item_url: Option<String>,
    pub cover_url: Option<String>,
    pub accent_color: u32,
}

/// Build a native Bookshelf-Traveler-style Discord Rich Embed payload.
pub fn build_book_embed(event: &BookNotificationEvent) -> Value {
    let header = match event.event_name.as_str() {
        "onBookFinished" => "Book Finished",
        "onBookStarted" => "Book Started",
        _ => "New Book Added",
    };

    let mut fields = vec![
        json!({ "name": "Author", "value": event.author, "inline": true }),
        json!({ "name": "Library", "value": event.library_name, "inline": true }),
    ];
    if let Some(u) = &event.username {
        fields.push(json!({ "name": "Listener", "value": u, "inline": true }));
    }

    let mut embed = json!({
        "title": format!("{header}: {}", event.title),
        "color": event.accent_color,
        "fields": fields,
        "timestamp": chrono::Utc::now().to_rfc3339()
    });
    if let Some(url) = &event.item_url {
        embed["url"] = json!(url);
    }
    if let Some(cover) = &event.cover_url {
        embed["thumbnail"] = json!({ "url": cover });
    }

    json!({
        "username": "RustyShelf",
        "embeds": [embed]
    })
}

/// Dispatch a Discord Rich Embed webhook payload.
pub async fn send_discord_embed(webhook_url: &str, payload: &Value) -> AppResult<()> {
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(10))
        .build()
        .map_err(|e| AppError::Internal(e.to_string()))?;

    let resp = client
        .post(webhook_url)
        .json(payload)
        .send()
        .await
        .map_err(|e| AppError::BadRequest(format!("Discord webhook failed: {e}")))?;

    if !resp.status().is_success() {
        return Err(AppError::BadRequest(format!(
            "Discord webhook returned HTTP {}",
            resp.status()
        )));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_rich_discord_embed_card() {
        let embed = build_book_embed(&BookNotificationEvent {
            event_name: "onBookFinished".into(),
            title: "Project Hail Mary".into(),
            author: "Andy Weir".into(),
            library_name: "Audiobooks".into(),
            username: Some("kevin".into()),
            item_url: Some("https://books.example.com/item/123".into()),
            cover_url: Some("https://books.example.com/api/items/123/cover".into()),
            accent_color: 0x3b82f6,
        });
        assert_eq!(
            embed["embeds"][0]["title"],
            "Book Finished: Project Hail Mary"
        );
        assert_eq!(embed["embeds"][0]["fields"].as_array().unwrap().len(), 3);
    }
}
