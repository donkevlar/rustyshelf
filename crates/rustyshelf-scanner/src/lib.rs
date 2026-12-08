pub mod backup;
pub mod book_scanner;
pub mod epub3_scanner;
pub mod path_safety;
pub mod watcher;

pub use backup::{create_backup, list_backups, BackupInfo};
pub use book_scanner::{
    remove_non_audiobook_items, scan_book_library_folder, scan_book_library_folder_with_progress,
    BookScanOptions, FolderScanStats, ScanProgressUpdate,
};
pub use epub3_scanner::{scan_epub3_folders, Epub3ScanStats};
pub use path_safety::{is_same_or_sub_path, validate_upload_target, UploadTargetCheck};
pub use watcher::LibraryWatcher;
