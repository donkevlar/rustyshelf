#![recursion_limit = "256"]

pub mod migrate;
pub mod queries;
pub mod repos;
pub mod schema;
pub mod shelves;

use rustyshelf_core::{AppError, AppResult, SqliteConfig};
use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions, SqliteSynchronous};
use sqlx::SqlitePool;
use std::path::Path;
use std::str::FromStr;
use std::time::Duration;
use tracing::{info, warn};

/// Dual-pool SQLite handle: concurrent WAL readers + single serialized writer.
#[derive(Clone)]
pub struct Database {
    read_pool: SqlitePool,
    write_pool: SqlitePool,
}

impl Database {
    /// Open (or create) `absdatabase.sqlite` with tuned PRAGMAs and ensure schema & 24 indexes.
    pub async fn open(db_path: &Path, cfg: &SqliteConfig) -> AppResult<Self> {
        if let Some(parent) = db_path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)
                    .map_err(|e| AppError::Database(format!("Failed to create db dir: {e}")))?;
            }
        }

        let journal_mode =
            SqliteJournalMode::from_str(&cfg.journal_mode).unwrap_or(SqliteJournalMode::Wal);
        let synchronous =
            SqliteSynchronous::from_str(&cfg.synchronous).unwrap_or(SqliteSynchronous::Normal);

        let base_opts = SqliteConnectOptions::new()
            .filename(db_path)
            .create_if_missing(true)
            .journal_mode(journal_mode)
            .synchronous(synchronous)
            .busy_timeout(Duration::from_millis(cfg.busy_timeout_ms as u64))
            .foreign_keys(true)
            .pragma("cache_size", cfg.cache_size_kb.to_string())
            .pragma("temp_store", cfg.temp_store.clone())
            .pragma("mmap_size", cfg.mmap_size_bytes.to_string());

        let write_pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(base_opts.clone())
            .await
            .map_err(|e| AppError::Database(format!("Failed to open write pool: {e}")))?;

        let read_pool = SqlitePoolOptions::new()
            .max_connections(cfg.max_read_connections.max(1))
            .connect_with(base_opts.read_only(true))
            .await
            .map_err(|e| AppError::Database(format!("Failed to open read pool: {e}")))?;

        let db = Self {
            read_pool,
            write_pool,
        };
        db.ensure_schema().await?;
        db.ensure_performance_indexes().await?;

        info!(path = %db_path.display(), "SQLite database initialized");
        Ok(db)
    }

    pub fn read_pool(&self) -> &SqlitePool {
        &self.read_pool
    }

    pub fn write_pool(&self) -> &SqlitePool {
        &self.write_pool
    }

    /// Create any missing upstream-compatible tables (no-op on existing `absdatabase.sqlite`).
    pub async fn ensure_schema(&self) -> AppResult<()> {
        for ddl in schema::BOOTSTRAP_TABLES_DDL {
            sqlx::query(ddl)
                .execute(&self.write_pool)
                .await
                .map_err(|e| AppError::Database(format!("DDL error: {e}")))?;
        }
        Ok(())
    }

    /// Create all 24 non-breaking `idx_absplus_*` performance indexes.
    pub async fn ensure_performance_indexes(&self) -> AppResult<()> {
        for idx_sql in schema::PERFORMANCE_INDEXES_DDL {
            if let Err(e) = sqlx::query(idx_sql).execute(&self.write_pool).await {
                warn!(sql = idx_sql, error = %e, "Skipping optional index creation");
            }
        }
        Ok(())
    }

    /// Run `PRAGMA optimize` and close pools cleanly.
    pub async fn shutdown(&self) {
        let _ = sqlx::query("PRAGMA optimize")
            .execute(&self.write_pool)
            .await;
        self.read_pool.close().await;
        self.write_pool.close().await;
    }
}
