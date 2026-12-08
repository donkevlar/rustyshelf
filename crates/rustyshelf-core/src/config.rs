use std::path::PathBuf;

/// SQLite tuning PRAGMAs (matching Audiobookshelf Plus `SQLITE_*` env vars).
#[derive(Debug, Clone)]
pub struct SqliteConfig {
    pub journal_mode: String,
    pub synchronous: String,
    pub busy_timeout_ms: u32,
    pub cache_size_kb: i64,
    pub temp_store: String,
    pub mmap_size_bytes: u64,
    pub max_read_connections: u32,
}

impl Default for SqliteConfig {
    fn default() -> Self {
        Self {
            journal_mode: "WAL".to_string(),
            synchronous: "NORMAL".to_string(),
            busy_timeout_ms: 10_000,
            cache_size_kb: -64_000, // 64 MB
            temp_store: "MEMORY".to_string(),
            mmap_size_bytes: 268_435_456, // 256 MB
            max_read_connections: 8,
        }
    }
}

/// Server runtime configuration loaded from environment variables.
#[derive(Debug, Clone)]
pub struct Config {
    pub host: String,
    pub port: u16,
    pub config_path: PathBuf,
    pub metadata_path: PathBuf,
    pub web_dist_path: Option<PathBuf>,
    pub router_base_path: String,
    pub allow_cors: bool,
    pub rate_limit_auth_max: u32,
    pub sqlite: SqliteConfig,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            host: "0.0.0.0".to_string(),
            port: 3333,
            config_path: PathBuf::from("./config"),
            metadata_path: PathBuf::from("./metadata"),
            web_dist_path: None,
            router_base_path: String::new(),
            allow_cors: false,
            rate_limit_auth_max: 20,
            sqlite: SqliteConfig::default(),
        }
    }
}

impl Config {
    /// Load configuration from environment variables with Audiobookshelf-compatible defaults.
    pub fn from_env() -> Self {
        let mut cfg = Self::default();

        if let Ok(v) = std::env::var("HOST") {
            if !v.trim().is_empty() {
                cfg.host = v;
            }
        }
        if let Ok(v) = std::env::var("PORT") {
            if let Ok(p) = v.parse::<u16>() {
                cfg.port = p;
            }
        }
        if let Ok(v) = std::env::var("CONFIG_PATH") {
            if !v.trim().is_empty() {
                cfg.config_path = PathBuf::from(v);
            }
        }
        if let Ok(v) = std::env::var("METADATA_PATH") {
            if !v.trim().is_empty() {
                cfg.metadata_path = PathBuf::from(v);
            }
        }
        if let Ok(v) = std::env::var("WEB_DIST_PATH") {
            if !v.trim().is_empty() {
                cfg.web_dist_path = Some(PathBuf::from(v));
            }
        }
        if let Ok(v) = std::env::var("ROUTER_BASE_PATH") {
            let trimmed = v.trim().trim_end_matches('/');
            if !trimmed.is_empty() && trimmed != "/" {
                cfg.router_base_path = if trimmed.starts_with('/') {
                    trimmed.to_string()
                } else {
                    format!("/{trimmed}")
                };
            }
        }
        if let Ok(v) = std::env::var("ALLOW_CORS") {
            cfg.allow_cors = v == "1" || v.eq_ignore_ascii_case("true");
        }
        if let Ok(v) = std::env::var("RATE_LIMIT_AUTH_MAX") {
            if let Ok(n) = v.parse::<u32>() {
                cfg.rate_limit_auth_max = n;
            }
        }

        // SQLite overrides
        if let Ok(v) = std::env::var("SQLITE_JOURNAL_MODE") {
            if !v.trim().is_empty() {
                cfg.sqlite.journal_mode = v.trim().to_uppercase();
            }
        }
        if let Ok(v) = std::env::var("SQLITE_SYNCHRONOUS") {
            if !v.trim().is_empty() {
                cfg.sqlite.synchronous = v.trim().to_uppercase();
            }
        }
        if let Ok(v) = std::env::var("SQLITE_BUSY_TIMEOUT") {
            if let Ok(ms) = v.parse::<u32>() {
                cfg.sqlite.busy_timeout_ms = ms;
            }
        }
        if let Ok(v) = std::env::var("SQLITE_CACHE_SIZE") {
            if let Ok(sz) = v.parse::<i64>() {
                cfg.sqlite.cache_size_kb = sz;
            }
        }
        if let Ok(v) = std::env::var("SQLITE_TEMP_STORE") {
            if !v.trim().is_empty() {
                cfg.sqlite.temp_store = v.trim().to_uppercase();
            }
        }
        if let Ok(v) = std::env::var("SQLITE_MMAP_SIZE") {
            if let Ok(sz) = v.parse::<u64>() {
                cfg.sqlite.mmap_size_bytes = sz;
            }
        }

        cfg
    }

    /// Path to `absdatabase.sqlite` inside `config_path`.
    pub fn db_path(&self) -> PathBuf {
        self.config_path.join("absdatabase.sqlite")
    }
}
