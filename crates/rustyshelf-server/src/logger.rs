use chrono::Utc;
use rustyshelf_realtime::SocketAuthority;
use serde::Serialize;
use serde_json::json;
use std::collections::VecDeque;
use std::fmt;
use std::sync::{Arc, OnceLock, RwLock};
use tracing::field::{Field, Visit};
use tracing::{Event, Level, Subscriber};
use tracing_subscriber::layer::Context;
use tracing_subscriber::Layer;

const MAX_LOG_ENTRIES: usize = 2000;

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LogEntry {
    pub timestamp: String,
    pub message: String,
    pub level_name: String,
    pub level: u8,
    pub source: String,
}

#[derive(Clone, Default)]
pub struct ServerLogStore {
    entries: Arc<RwLock<VecDeque<LogEntry>>>,
    socket: Arc<RwLock<Option<SocketAuthority>>>,
}

static GLOBAL_LOG_STORE: OnceLock<ServerLogStore> = OnceLock::new();

pub fn global_log_store() -> ServerLogStore {
    GLOBAL_LOG_STORE
        .get_or_init(ServerLogStore::default)
        .clone()
}

impl ServerLogStore {
    pub fn attach_socket(&self, socket: SocketAuthority) {
        if let Ok(mut guard) = self.socket.write() {
            *guard = Some(socket);
        }
    }

    pub fn push(&self, entry: LogEntry) {
        if let Ok(mut guard) = self.entries.write() {
            if guard.len() >= MAX_LOG_ENTRIES {
                guard.pop_front();
            }
            guard.push_back(entry.clone());
        }
        if let Ok(guard) = self.socket.read() {
            if let Some(sock) = guard.as_ref() {
                if let Ok(val) = serde_json::to_value(&entry) {
                    sock.log_emitter(&val);
                }
            }
        }
    }

    pub fn snapshot(&self) -> Vec<LogEntry> {
        self.entries
            .read()
            .map(|g| g.iter().cloned().collect())
            .unwrap_or_default()
    }
}

struct MessageVisitor {
    message: Option<String>,
    fields: Vec<String>,
}

impl Visit for MessageVisitor {
    fn record_debug(&mut self, field: &Field, value: &dyn fmt::Debug) {
        if field.name() == "message" {
            self.message = Some(format!("{value:?}"));
        } else {
            self.fields.push(format!("{}={:?}", field.name(), value));
        }
    }

    fn record_str(&mut self, field: &Field, value: &str) {
        if field.name() == "message" {
            self.message = Some(value.to_string());
        } else {
            self.fields.push(format!("{}={}", field.name(), value));
        }
    }
}

/// Tracing layer that captures logs into `ServerLogStore` for `/api/logger-data` and live Socket.IO `/config/logs`.
pub struct WebLogLayer {
    store: ServerLogStore,
}

impl WebLogLayer {
    pub fn new(store: ServerLogStore) -> Self {
        Self { store }
    }
}

impl<S: Subscriber> Layer<S> for WebLogLayer {
    fn on_event(&self, event: &Event<'_>, _ctx: Context<'_, S>) {
        let meta = event.metadata();
        let target = meta.target();
        // Keep logs clean: focus on rustyshelf crates + tower_http warnings/errors
        if !target.starts_with("rustyshelf") && *meta.level() > Level::WARN {
            return;
        }

        let (level_num, level_name) = match *meta.level() {
            Level::TRACE => (0u8, "TRACE"),
            Level::DEBUG => (1u8, "DEBUG"),
            Level::INFO => (2u8, "INFO"),
            Level::WARN => (3u8, "WARN"),
            Level::ERROR => (4u8, "ERROR"),
        };

        let mut visitor = MessageVisitor {
            message: None,
            fields: Vec::new(),
        };
        event.record(&mut visitor);

        let mut msg = visitor.message.unwrap_or_default();
        if !visitor.fields.is_empty() {
            if !msg.is_empty() {
                msg.push_str(" | ");
            }
            msg.push_str(&visitor.fields.join(" "));
        }
        let source = target
            .split("::")
            .next()
            .unwrap_or("rustyshelf")
            .to_string();

        self.store.push(LogEntry {
            timestamp: Utc::now().format("%Y-%m-%d %H:%M:%S%.3f").to_string(),
            message: format!("[{source}] {msg}"),
            level_name: level_name.to_string(),
            level: level_num,
            source,
        });
    }
}

/// `GET /api/logger-data` — Return recent daily logs for `/config/logs` (admin).
pub async fn get_logger_data(
    crate::state::AdminUser(_): crate::state::AdminUser,
) -> axum::Json<serde_json::Value> {
    let logs = global_log_store().snapshot();
    axum::Json(json!({
        "currentDailyLogs": logs,
        "dailyLogFiles": []
    }))
}
