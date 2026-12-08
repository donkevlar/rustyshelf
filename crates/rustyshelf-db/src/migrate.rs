use crate::schema::ALL_TABLES;
use crate::Database;
use chrono::Utc;
use rustyshelf_core::{AppError, AppResult, SqliteConfig};
use serde::Serialize;
use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};
use sqlx::Row;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct InspectionReport {
    pub db_path: String,
    pub integrity_ok: bool,
    pub upstream_version: Option<String>,
    pub existing_tables: usize,
    pub missing_tables: Vec<String>,
    pub table_row_counts: BTreeMap<String, i64>,
    pub invalid_extra_data_rows: i64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MigrationReport {
    pub dry_run: bool,
    pub backup_path: Option<String>,
    pub inspection: InspectionReport,
    pub indexes_ensured: usize,
    pub verified_users: usize,
    pub verified_libraries: usize,
}

/// Read-only inspection of an existing `absdatabase.sqlite`.
pub async fn inspect_db(db_path: &Path) -> AppResult<InspectionReport> {
    if !db_path.exists() {
        return Err(AppError::NotFound(format!(
            "Database file not found at {}",
            db_path.display()
        )));
    }

    let opts = SqliteConnectOptions::new()
        .filename(db_path)
        .read_only(true);
    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(opts)
        .await
        .map_err(|e| AppError::Database(format!("Failed to open db read-only: {e}")))?;

    let integrity: String = sqlx::query_scalar("PRAGMA integrity_check")
        .fetch_one(&pool)
        .await
        .map_err(|e| AppError::Database(format!("integrity_check failed: {e}")))?;

    let table_rows = sqlx::query("SELECT name FROM sqlite_master WHERE type = 'table'")
        .fetch_all(&pool)
        .await
        .map_err(|e| AppError::Database(e.to_string()))?;
    let present: std::collections::HashSet<String> = table_rows
        .into_iter()
        .filter_map(|r| r.try_get::<String, _>("name").ok())
        .collect();

    let upstream_version = if present.contains("migrationsMeta") {
        sqlx::query_scalar::<_, Option<String>>(
            "SELECT version FROM migrationsMeta ORDER BY id DESC LIMIT 1",
        )
        .fetch_optional(&pool)
        .await
        .ok()
        .flatten()
        .flatten()
    } else {
        None
    };

    let mut missing_tables = Vec::new();
    let mut table_row_counts = BTreeMap::new();
    for &table in ALL_TABLES {
        if present.contains(table) {
            let sql = format!("SELECT COUNT(*) FROM \"{table}\"");
            let count: i64 = sqlx::query_scalar(&sql).fetch_one(&pool).await.unwrap_or(0);
            table_row_counts.insert(table.to_string(), count);
        } else {
            missing_tables.push(table.to_string());
        }
    }

    let invalid_extra_data_rows = if present.contains("libraryItems") {
        sqlx::query_scalar::<_, i64>(
            "SELECT COUNT(*) FROM libraryItems WHERE extraData IS NOT NULL AND COALESCE(json_valid(extraData), 0) = 0",
        )
        .fetch_one(&pool)
        .await
        .unwrap_or(0)
    } else {
        0
    };

    pool.close().await;

    Ok(InspectionReport {
        db_path: db_path.display().to_string(),
        integrity_ok: integrity.eq_ignore_ascii_case("ok"),
        upstream_version,
        existing_tables: ALL_TABLES.len() - missing_tables.len(),
        missing_tables,
        table_row_counts,
        invalid_extra_data_rows,
    })
}

/// Safe, non-destructive migration & verification pass on an existing `absdatabase.sqlite`.
pub async fn run_migration(
    db_path: &Path,
    sqlite_cfg: &SqliteConfig,
    dry_run: bool,
) -> AppResult<MigrationReport> {
    let inspection = inspect_db(db_path).await?;
    if !inspection.integrity_ok {
        return Err(AppError::Database(
            "PRAGMA integrity_check failed; aborting migration".to_string(),
        ));
    }

    if dry_run {
        return Ok(MigrationReport {
            dry_run: true,
            backup_path: None,
            inspection,
            indexes_ensured: crate::schema::PERFORMANCE_INDEXES_DDL.len(),
            verified_users: 0,
            verified_libraries: 0,
        });
    }

    // Create timestamped backup before touching anything
    let ts = Utc::now().format("%Y%m%dT%H%M%SZ");
    let backup_path = PathBuf::from(format!("{}.pre-rustyshelf-{ts}.bak", db_path.display()));
    std::fs::copy(db_path, &backup_path)
        .map_err(|e| AppError::Database(format!("Failed to create DB backup: {e}")))?;

    let db = Database::open(db_path, sqlite_cfg).await?;
    sqlx::query("ANALYZE")
        .execute(db.write_pool())
        .await
        .map_err(|e| AppError::Database(format!("ANALYZE failed: {e}")))?;

    // Verify all users and libraries deserialize cleanly
    let users = db.list_users().await?;
    let libraries = db.list_libraries().await?;
    db.shutdown().await;

    let final_inspection = inspect_db(db_path).await?;

    Ok(MigrationReport {
        dry_run: false,
        backup_path: Some(backup_path.display().to_string()),
        inspection: final_inspection,
        indexes_ensured: crate::schema::PERFORMANCE_INDEXES_DDL.len(),
        verified_users: users.len(),
        verified_libraries: libraries.len(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[tokio::test]
    async fn opens_migrates_and_verifies_database_with_zero_data_loss() {
        let dir = tempdir().unwrap();
        let db_path = dir.path().join("absdatabase.sqlite");
        let cfg = SqliteConfig::default();

        let db = Database::open(&db_path, &cfg).await.unwrap();
        let user = db
            .create_user("root", Some("root@example.com"), "$2b$10$hash", "root")
            .await
            .unwrap();
        let lib = db
            .create_library("Audiobooks", "book", "audible")
            .await
            .unwrap();
        db.shutdown().await;

        let report = run_migration(&db_path, &cfg, false).await.unwrap();
        assert!(report.inspection.integrity_ok);
        assert_eq!(report.inspection.missing_tables.len(), 0);
        assert_eq!(report.verified_users, 1);
        assert_eq!(report.verified_libraries, 1);
        assert!(Path::new(report.backup_path.as_ref().unwrap()).exists());
        assert_eq!(user.username, "root");
        assert_eq!(lib.name, "Audiobooks");
    }
}
