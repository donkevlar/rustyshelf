use lettre::message::{Attachment, MultiPart, SinglePart};
use lettre::transport::smtp::authentication::Credentials;
use lettre::{AsyncSmtpTransport, AsyncTransport, Message, Tokio1Executor};
use rustyshelf_core::{AppError, AppResult};
use serde::{Deserialize, Serialize};
use std::path::Path;
use std::time::Duration;

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct EreaderDevice {
    pub name: String,
    pub email: String,
    #[serde(default = "default_availability")]
    pub availability_option: String, // "adminOrUp" | "userOrUp" | "guestOrUp" | "specificUsers"
    #[serde(default)]
    pub users: Vec<String>,
}

fn default_availability() -> String {
    "adminOrUp".to_string()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EmailSettings {
    #[serde(default = "default_email_settings_id")]
    pub id: String,
    #[serde(default)]
    pub host: Option<String>,
    #[serde(default = "default_port")]
    pub port: u16,
    #[serde(default)]
    pub secure: bool,
    #[serde(default = "default_true")]
    pub reject_unauthorized: bool,
    #[serde(default)]
    pub user: Option<String>,
    #[serde(default)]
    pub pass: Option<String>,
    #[serde(default)]
    pub test_address: Option<String>,
    #[serde(default)]
    pub from_address: Option<String>,
    #[serde(default)]
    pub ereader_devices: Vec<EreaderDevice>,
}

fn default_email_settings_id() -> String {
    "email-settings".to_string()
}
fn default_port() -> u16 {
    587
}
fn default_true() -> bool {
    true
}

impl Default for EmailSettings {
    fn default() -> Self {
        Self {
            id: default_email_settings_id(),
            host: None,
            port: default_port(),
            secure: false,
            reject_unauthorized: true,
            user: None,
            pass: None,
            test_address: None,
            from_address: None,
            ereader_devices: Vec::new(),
        }
    }
}

fn build_mailer(settings: &EmailSettings) -> AppResult<AsyncSmtpTransport<Tokio1Executor>> {
    let host = settings
        .host
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| AppError::BadRequest("SMTP host is not configured".to_string()))?;

    let mut builder = if settings.secure {
        AsyncSmtpTransport::<Tokio1Executor>::relay(host)
            .map_err(|e| AppError::BadRequest(format!("Invalid SMTP TLS host: {e}")))?
    } else {
        AsyncSmtpTransport::<Tokio1Executor>::starttls_relay(host)
            .map_err(|e| AppError::BadRequest(format!("Invalid SMTP STARTTLS host: {e}")))?
    };

    builder = builder
        .port(settings.port)
        .timeout(Some(Duration::from_secs(15)));

    if let (Some(u), Some(p)) = (
        settings.user.as_deref().filter(|s| !s.is_empty()),
        settings.pass.as_deref(),
    ) {
        builder = builder.credentials(Credentials::new(u.to_string(), p.to_string()));
    }

    Ok(builder.build())
}

/// Send a simple SMTP test email to `settings.test_address`.
pub async fn send_test_email(settings: &EmailSettings) -> AppResult<()> {
    let from = settings
        .from_address
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| AppError::BadRequest("SMTP fromAddress is not configured".to_string()))?;
    let to = settings
        .test_address
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| AppError::BadRequest("SMTP testAddress is not configured".to_string()))?;

    let email = Message::builder()
        .from(
            from.parse()
                .map_err(|e| AppError::BadRequest(format!("Invalid fromAddress: {e}")))?,
        )
        .to(to
            .parse()
            .map_err(|e| AppError::BadRequest(format!("Invalid testAddress: {e}")))?)
        .subject("RustyShelf Test Email")
        .body("This is a test email from your RustyShelf server.".to_string())
        .map_err(|e| AppError::Internal(format!("Failed to build test email: {e}")))?;

    let mailer = build_mailer(settings)?;
    mailer
        .send(email)
        .await
        .map_err(|e| AppError::BadRequest(format!("SMTP send failed: {e}")))?;
    Ok(())
}

/// Email an ebook file (e.g. `.epub`, `.mobi`, `.pdf`) to a configured Kindle / eReader device.
pub async fn send_ebook_to_ereader(
    settings: &EmailSettings,
    to_email: &str,
    book_title: &str,
    ebook_path: &Path,
) -> AppResult<()> {
    let from = settings
        .from_address
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| AppError::BadRequest("SMTP fromAddress is not configured".to_string()))?;

    let file_bytes = tokio::fs::read(ebook_path)
        .await
        .map_err(|e| AppError::NotFound(format!("Failed reading ebook file: {e}")))?;
    let filename = ebook_path
        .file_name()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_else(|| "ebook.epub".to_string());

    let content_type = match ebook_path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase()
        .as_str()
    {
        "epub" => "application/epub+zip",
        "pdf" => "application/pdf",
        "mobi" => "application/x-mobipocket-ebook",
        _ => "application/octet-stream",
    };

    let attachment = Attachment::new(filename).body(
        file_bytes,
        content_type
            .parse()
            .map_err(|e| AppError::Internal(format!("Invalid MIME type: {e}")))?,
    );

    let email = Message::builder()
        .from(
            from.parse()
                .map_err(|e| AppError::BadRequest(format!("Invalid fromAddress: {e}")))?,
        )
        .to(to_email
            .parse()
            .map_err(|e| AppError::BadRequest(format!("Invalid eReader email: {e}")))?)
        .subject(format!("RustyShelf Ebook: {book_title}"))
        .multipart(
            MultiPart::mixed()
                .singlepart(SinglePart::plain(format!(
                    "Attached is \"{book_title}\" sent from RustyShelf."
                )))
                .singlepart(attachment),
        )
        .map_err(|e| AppError::Internal(format!("Failed to build ebook email: {e}")))?;

    let mailer = build_mailer(settings)?;
    mailer
        .send(email)
        .await
        .map_err(|e| AppError::BadRequest(format!("SMTP send failed: {e}")))?;
    Ok(())
}
