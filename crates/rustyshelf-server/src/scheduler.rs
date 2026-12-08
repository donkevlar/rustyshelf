use crate::notifications::spawn_notification_event;
use crate::state::AppState;
use chrono::{DateTime, Timelike, Utc};
use cron::Schedule;
use rustyshelf_scanner::{create_backup, scan_book_library_folder_with_progress, BookScanOptions};
use std::collections::HashMap;
use std::path::Path;
use std::str::FromStr;
use std::time::Duration;
use tracing::{info, warn};

/// Parse a 5-field Unix cron expression (e.g. `30 1 * * *`) or 6/7-field expression into `Schedule`.
pub fn parse_cron_expression(expr: &str) -> Option<Schedule> {
    let trimmed = expr.trim();
    if trimmed.is_empty() {
        return None;
    }
    let fields: Vec<&str> = trimmed.split_whitespace().collect();
    let normalized = if fields.len() == 5 {
        format!("0 {trimmed}")
    } else {
        trimmed.to_string()
    };
    Schedule::from_str(&normalized).ok()
}

/// Returns `true` if `schedule` fires during the minute containing `now`.
pub fn matches_minute(schedule: &Schedule, now: DateTime<Utc>) -> bool {
    let minute_start = now
        .with_second(0)
        .and_then(|t| t.with_nanosecond(0))
        .unwrap_or(now);
    let check_from = minute_start - chrono::Duration::seconds(1);
    if let Some(next) = schedule.after(&check_from).next() {
        return next >= minute_start && next < minute_start + chrono::Duration::minutes(1);
    }
    false
}

/// Start the background cron scheduler for scheduled backups and library auto-scans.
pub fn start_cron_scheduler(state: AppState) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut last_tick_minute: i64 = -1;
        let mut interval = tokio::time::interval(Duration::from_secs(20));
        loop {
            interval.tick().await;
            let now = Utc::now();
            let current_minute = now.timestamp() / 60;
            if current_minute == last_tick_minute {
                continue;
            }
            last_tick_minute = current_minute;

            // 1. Check scheduled backup cron (`server-settings.backupSchedule`)
            if let Ok(Some(ss)) = state.db.get_setting_json("server-settings").await {
                if let Some(backup_cron) = ss
                    .get("backupSchedule")
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.trim().is_empty())
                {
                    if let Some(sched) = parse_cron_expression(backup_cron) {
                        if matches_minute(&sched, now) {
                            let max_keep = ss
                                .get("backupsToKeep")
                                .and_then(|v| v.as_u64())
                                .unwrap_or(2) as usize;
                            let backups_dir = state.config.metadata_path.join("backups");
                            let db_path = state.config.db_path();
                            info!(cron = %backup_cron, "Running scheduled RustyShelf backup");
                            match create_backup(&db_path, &backups_dir, max_keep) {
                                Ok(meta) => {
                                    let mut vars = HashMap::new();
                                    vars.insert("backupPath".into(), meta.path.clone());
                                    vars.insert("backupSize".into(), meta.size.to_string());
                                    spawn_notification_event(
                                        state.clone(),
                                        "onBackupCompleted",
                                        None,
                                        vars,
                                    );
                                }
                                Err(e) => {
                                    warn!(error = %e, "Scheduled backup failed");
                                }
                            }
                        }
                    }
                }
            }

            // 2. Check per-library auto-scan cron (`library.settings.autoScanCronExpression`)
            if let Ok(libs) = state.db.list_libraries().await {
                for lib in libs {
                    if lib.media_type != "book" {
                        continue;
                    }
                    let Some(expr) = lib
                        .settings
                        .get("autoScanCronExpression")
                        .and_then(|v| v.as_str())
                        .filter(|s| !s.trim().is_empty())
                    else {
                        continue;
                    };
                    if let Some(sched) = parse_cron_expression(expr) {
                        if matches_minute(&sched, now) {
                            info!(library = %lib.name, cron = %expr, "Running scheduled library scan");
                            for folder in &lib.folders {
                                let fp = Path::new(&folder.full_path);
                                if fp.exists() {
                                    let scan_opts = BookScanOptions {
                                        metadata_path: state.config.metadata_path.clone(),
                                        force: false,
                                    };
                                    let _ = scan_book_library_folder_with_progress(
                                        &state.db,
                                        &lib.id,
                                        &folder.id,
                                        fp,
                                        &scan_opts,
                                        |_| {},
                                    )
                                    .await;
                                }
                            }
                        }
                    }
                }
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    #[test]
    fn parses_five_field_unix_cron_and_matches_exact_minute() {
        let sched = parse_cron_expression("30 1 * * *").expect("valid 5-field cron");
        let hit = Utc.with_ymd_and_hms(2026, 12, 8, 1, 30, 15).unwrap();
        let miss = Utc.with_ymd_and_hms(2026, 12, 8, 1, 31, 0).unwrap();
        assert!(matches_minute(&sched, hit));
        assert!(!matches_minute(&sched, miss));
    }
}
