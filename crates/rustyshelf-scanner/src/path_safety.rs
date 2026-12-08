use rustyshelf_core::{AppError, AppResult};
use std::path::{Component, Path, PathBuf};

/// Normalize a path into a clean lexical PathBuf (resolving `.` and `..` without touching disk).
fn normalize_lexical(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// Convert a path to normalized POSIX forward slashes for consistent DB storage & comparison.
pub fn to_posix_string(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "/")
}

/// Check whether `child` is the same path as or strictly inside `parent`.
pub fn is_same_or_sub_path(parent: &Path, child: &Path) -> bool {
    let p = normalize_lexical(parent);
    let c = normalize_lexical(child);
    if cfg!(windows) {
        let p_str = p.to_string_lossy().to_ascii_lowercase();
        let c_str = c.to_string_lossy().to_ascii_lowercase();
        let p_trim = p_str.trim_end_matches(['\\', '/']);
        if c_str == p_trim {
            return true;
        }
        c_str.starts_with(&format!("{p_trim}\\")) || c_str.starts_with(&format!("{p_trim}/"))
    } else {
        c == p || c.starts_with(&p)
    }
}

/// Canonicalize both root and target on disk to prevent symlink-escape attacks.
pub fn verify_canonical_containment(root: &Path, target: &Path) -> AppResult<PathBuf> {
    let real_root = std::fs::canonicalize(root)
        .map_err(|_| AppError::BadRequest("Configured root folder does not exist".to_string()))?;
    let real_target = std::fs::canonicalize(target)
        .map_err(|_| AppError::NotFound("Target file does not exist".to_string()))?;
    if !is_same_or_sub_path(&real_root, &real_target) {
        return Err(AppError::Forbidden(
            "Path escapes configured library folder".to_string(),
        ));
    }
    Ok(real_target)
}

#[derive(Debug, Clone)]
pub struct UploadTargetCheck {
    pub destination_path: PathBuf,
    pub will_overwrite: bool,
}

/// Validate a file upload destination against upstream Audiobookshelf security invariants:
/// 1. Rejects path traversal escaping `folder_root`.
/// 2. Refuses overwriting existing files unless `overwrite == true && can_delete == true`.
/// 3. Refuses writing into an existing directory or nested inside an existing library item path.
pub fn validate_upload_target(
    folder_root: &Path,
    relative_segments: &[&str],
    existing_item_paths: &[PathBuf],
    overwrite: bool,
    can_delete: bool,
) -> AppResult<UploadTargetCheck> {
    if relative_segments.is_empty() {
        return Err(AppError::BadRequest(
            "Upload path cannot be empty".to_string(),
        ));
    }
    let mut candidate = folder_root.to_path_buf();
    for seg in relative_segments {
        let trimmed = seg.trim();
        if trimmed.is_empty()
            || trimmed == "."
            || trimmed == ".."
            || trimmed.contains('/')
            || trimmed.contains('\\')
        {
            return Err(AppError::BadRequest(format!(
                "Invalid upload path segment: \"{seg}\""
            )));
        }
        candidate.push(trimmed);
    }

    if !is_same_or_sub_path(folder_root, &candidate)
        || normalize_lexical(&candidate) == normalize_lexical(folder_root)
    {
        return Err(AppError::Forbidden(
            "Upload destination leaves library folder".to_string(),
        ));
    }

    // Refuse nesting inside an existing library item directory (including case-insensitive match)
    for item_path in existing_item_paths {
        if is_same_or_sub_path(item_path, &candidate) && !overwrite {
            return Err(AppError::Conflict(
                "Upload destination collides with an existing library item".to_string(),
            ));
        }
    }

    if candidate.is_dir() {
        return Err(AppError::Conflict(
            "Upload destination is an existing directory".to_string(),
        ));
    }

    let exists = candidate.exists();
    if exists && (!overwrite || !can_delete) {
        return Err(AppError::Forbidden(
            "Refusing to overwrite existing file without overwrite=true and delete permission"
                .to_string(),
        ));
    }

    Ok(UploadTargetCheck {
        destination_path: candidate,
        will_overwrite: exists,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn blocks_path_traversal_overwrite_without_delete_and_nested_collisions() {
        let dir = tempdir().unwrap();
        let root = dir.path();

        // Reject traversal segment
        assert!(validate_upload_target(root, &["..", "etc", "passwd"], &[], false, false).is_err());

        // Create existing file
        let existing_book_dir = root.join("Dune");
        std::fs::create_dir_all(&existing_book_dir).unwrap();
        let existing_file = existing_book_dir.join("dune.m4b");
        std::fs::write(&existing_file, b"audio").unwrap();

        // Refuse overwrite when overwrite=false
        assert!(validate_upload_target(root, &["Dune", "dune.m4b"], &[], false, true).is_err());
        // Refuse overwrite when overwrite=true but can_delete=false
        assert!(validate_upload_target(root, &["Dune", "dune.m4b"], &[], true, false).is_err());
        // Allow overwrite when overwrite=true AND can_delete=true
        let ok = validate_upload_target(root, &["Dune", "dune.m4b"], &[], true, true).unwrap();
        assert!(ok.will_overwrite);

        // Refuse nested upload inside existing library item
        assert!(validate_upload_target(
            root,
            &["Dune", "sub", "extra.mp3"],
            std::slice::from_ref(&existing_book_dir),
            false,
            false
        )
        .is_err());
    }
}
