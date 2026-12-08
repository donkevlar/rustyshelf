use notify::{RecommendedWatcher, RecursiveMode};
use notify_debouncer_full::{new_debouncer, DebounceEventResult, Debouncer, RecommendedCache};
use rustyshelf_core::{AppError, AppResult};
use std::path::{Path, PathBuf};
use std::time::Duration;
use tokio::sync::mpsc;
use tracing::{info, warn};

/// Cross-platform debounced filesystem watcher for live library updates.
pub struct LibraryWatcher {
    debouncer: Debouncer<RecommendedWatcher, RecommendedCache>,
}

impl LibraryWatcher {
    pub fn start(debounce: Duration) -> AppResult<(Self, mpsc::UnboundedReceiver<Vec<PathBuf>>)> {
        let (tx, rx) = mpsc::unbounded_channel();
        let debouncer = new_debouncer(debounce, None, move |res: DebounceEventResult| match res {
            Ok(events) => {
                let paths: Vec<PathBuf> =
                    events.into_iter().flat_map(|ev| ev.event.paths).collect();
                if !paths.is_empty() {
                    let _ = tx.send(paths);
                }
            }
            Err(errors) => {
                for e in errors {
                    warn!(error = %e, "Filesystem watcher error");
                }
            }
        })
        .map_err(|e| AppError::Internal(format!("Failed to initialize file watcher: {e}")))?;

        Ok((Self { debouncer }, rx))
    }

    pub fn watch_folder(&mut self, folder: &Path) -> AppResult<()> {
        self.debouncer
            .watch(folder, RecursiveMode::Recursive)
            .map_err(|e| {
                AppError::Internal(format!("Failed to watch {}: {e}", folder.display()))
            })?;
        info!(path = %folder.display(), "Watching library folder");
        Ok(())
    }
}
