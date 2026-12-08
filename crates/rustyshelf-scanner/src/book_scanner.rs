use crate::path_safety::to_posix_string;
use chrono::Utc;
use rustyshelf_core::validation::sanitize_description;
use rustyshelf_core::{AppError, AppResult};
use rustyshelf_db::Database;
use rustyshelf_media::{extract_embedded_cover, probe_audio_file};
use serde::Serialize;
use serde_json::{json, Value};
use sqlx::Row;
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use tracing::{debug, info, warn};
use uuid::Uuid;
use walkdir::WalkDir;

const AUDIO_EXTENSIONS: &[&str] = &[
    "mp3", "m4b", "m4a", "flac", "ogg", "opus", "wav", "aac", "wma",
];
const EBOOK_EXTENSIONS: &[&str] = &["epub", "pdf", "mobi", "azw3", "cbr", "cbz"];
const IMAGE_EXTENSIONS: &[&str] = &["jpg", "jpeg", "png", "webp", "gif"];

#[derive(Debug, Clone, Serialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct FolderScanStats {
    pub added: usize,
    pub updated: usize,
    pub skipped: usize,
    pub total_found: usize,
}

#[derive(Debug, Clone)]
pub struct ScanProgressUpdate {
    pub processed: usize,
    pub total: usize,
    pub current_title: String,
    pub item_id: Option<String>,
    pub was_added: bool,
}

#[derive(Debug, Clone)]
pub struct BookScanOptions {
    pub metadata_path: PathBuf,
    pub force: bool,
}

impl Default for BookScanOptions {
    fn default() -> Self {
        Self {
            metadata_path: PathBuf::from("/metadata"),
            force: false,
        }
    }
}

fn ext_lower(path: &Path) -> Option<String> {
    path.extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
}

fn is_audio_file(path: &Path) -> bool {
    ext_lower(path)
        .map(|e| AUDIO_EXTENSIONS.contains(&e.as_str()))
        .unwrap_or(false)
}

fn is_ebook_file(path: &Path) -> bool {
    ext_lower(path)
        .map(|e| EBOOK_EXTENSIONS.contains(&e.as_str()))
        .unwrap_or(false)
}

fn is_image_file(path: &Path) -> bool {
    ext_lower(path)
        .map(|e| IMAGE_EXTENSIONS.contains(&e.as_str()))
        .unwrap_or(false)
}

fn mime_for_audio(path: &Path) -> &'static str {
    match ext_lower(path).as_deref() {
        Some("m4b" | "m4a" | "aac") => "audio/mp4",
        Some("flac") => "audio/flac",
        Some("ogg") => "audio/ogg",
        Some("opus") => "audio/opus",
        Some("wav") => "audio/wav",
        _ => "audio/mpeg",
    }
}

/// Strip leading articles ("The ", "A ", "An ") for `titleIgnorePrefix` / `nameIgnorePrefix`.
fn ignore_prefix(title: &str) -> String {
    let trimmed = title.trim();
    for prefix in ["The ", "the ", "A ", "a ", "An ", "an "] {
        if let Some(rest) = trimmed.strip_prefix(prefix) {
            if !rest.is_empty() {
                return format!("{rest}, {}", prefix.trim());
            }
        }
    }
    trimmed.to_string()
}

/// Convert "First Last" to "Last, First" for `authors.lastFirst`.
fn to_last_first(name: &str) -> String {
    let parts: Vec<&str> = name.split_whitespace().collect();
    if parts.len() <= 1 {
        return name.trim().to_string();
    }
    let last = parts.last().copied().unwrap_or("");
    let rest = parts[..parts.len() - 1].join(" ");
    format!("{last}, {rest}")
}

/// Split comma/semicolon-separated author/narrator lists cleanly.
fn split_names(raw: &str) -> Vec<String> {
    raw.split([',', ';', '&'])
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect()
}

/// Pick the best cover image file inside a book directory (`cover.*`, `folder.*`, then first image).
fn find_folder_cover(images: &[PathBuf]) -> Option<PathBuf> {
    if images.is_empty() {
        return None;
    }
    for preferred in ["cover", "folder", "front", "album"] {
        if let Some(found) = images.iter().find(|p| {
            p.file_stem()
                .and_then(|s| s.to_str())
                .map(|s| s.eq_ignore_ascii_case(preferred))
                .unwrap_or(false)
        }) {
            return Some(found.clone());
        }
    }
    images.first().cloned()
}

/// Parse folder hierarchy relative to library root (e.g. `Author/Series/Title` or `Author/Title`).
fn parse_folder_hierarchy(rel_path: &str) -> (Option<String>, Option<String>, Option<String>) {
    let segments: Vec<&str> = rel_path
        .split('/')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    match segments.len() {
        0 => (None, None, None),
        1 => (None, None, Some(segments[0].to_string())),
        2 => (
            Some(segments[0].to_string()),
            None,
            Some(segments[1].to_string()),
        ),
        _ => (
            Some(segments[0].to_string()),
            Some(segments[1].to_string()),
            Some(segments.last().copied().unwrap_or("").to_string()),
        ),
    }
}

/// Parse series name and optional sequence from strings like `"Stormlight Archive #1"` or `"Dune, Book 2"`.
fn parse_series_entry(raw: &str) -> Option<(String, Option<String>)> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Some((name, seq)) = trimmed.split_once('#') {
        let n = name.trim();
        let s = seq.trim();
        if !n.is_empty() {
            return Some((
                n.to_string(),
                if s.is_empty() {
                    None
                } else {
                    Some(s.to_string())
                },
            ));
        }
    }
    Some((trimmed.to_string(), None))
}

#[derive(Default)]
struct DiscoveredBook {
    item_path: PathBuf,
    is_file: bool,
    audio_files: Vec<PathBuf>,
    ebook_files: Vec<PathBuf>,
    image_files: Vec<PathBuf>,
    metadata_json: Option<PathBuf>,
}

/// Backward-compatible wrapper used by watcher & upload handlers.
pub async fn scan_book_library_folder(
    db: &Database,
    library_id: &str,
    folder_id: &str,
    folder_path: &Path,
) -> AppResult<FolderScanStats> {
    scan_book_library_folder_with_progress(
        db,
        library_id,
        folder_id,
        folder_path,
        &BookScanOptions::default(),
        |_| {},
    )
    .await
}

/// Full-featured book library scanner with cover detection/extraction, `metadata.json` support,
/// `authors`/`bookAuthors` + `series`/`bookSeries` indexing, ebook detection, and progress callbacks.
pub async fn scan_book_library_folder_with_progress<F>(
    db: &Database,
    library_id: &str,
    folder_id: &str,
    folder_path: &Path,
    opts: &BookScanOptions,
    mut on_progress: F,
) -> AppResult<FolderScanStats>
where
    F: FnMut(ScanProgressUpdate),
{
    if !folder_path.exists() {
        return Err(AppError::NotFound(format!(
            "Library folder not found: {}",
            folder_path.display()
        )));
    }

    info!(
        library_id = %library_id,
        folder = %folder_path.display(),
        force = opts.force,
        "Starting book folder scan"
    );

    // 1. Discover books: files directly in `folder_path` are individual single-file books;
    //    files in subdirectories are grouped by their containing directory.
    let mut dir_groups: BTreeMap<PathBuf, DiscoveredBook> = BTreeMap::new();
    let mut single_files: Vec<DiscoveredBook> = Vec::new();

    for entry in WalkDir::new(folder_path)
        .follow_links(false)
        .into_iter()
        .flatten()
    {
        if !entry.file_type().is_file() {
            continue;
        }
        let path = entry.path();
        let parent = path.parent().unwrap_or(folder_path);

        if parent == folder_path {
            if is_audio_file(path) {
                single_files.push(DiscoveredBook {
                    item_path: path.to_path_buf(),
                    is_file: true,
                    audio_files: vec![path.to_path_buf()],
                    ..Default::default()
                });
            } else if is_ebook_file(path) {
                single_files.push(DiscoveredBook {
                    item_path: path.to_path_buf(),
                    is_file: true,
                    ebook_files: vec![path.to_path_buf()],
                    ..Default::default()
                });
            }
            continue;
        }

        let fname = path
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        let is_meta_json = fname == "metadata.json";

        if is_audio_file(path) || is_ebook_file(path) || is_image_file(path) || is_meta_json {
            let group = dir_groups
                .entry(parent.to_path_buf())
                .or_insert_with(|| DiscoveredBook {
                    item_path: parent.to_path_buf(),
                    is_file: false,
                    ..Default::default()
                });
            if is_audio_file(path) {
                group.audio_files.push(path.to_path_buf());
            } else if is_ebook_file(path) {
                group.ebook_files.push(path.to_path_buf());
            } else if is_image_file(path) {
                group.image_files.push(path.to_path_buf());
            } else if is_meta_json {
                group.metadata_json = Some(path.to_path_buf());
            }
        }
    }

    // Keep only directories that actually contain at least one audio or ebook file
    let mut books: Vec<DiscoveredBook> = dir_groups
        .into_values()
        .filter(|b| !b.audio_files.is_empty() || !b.ebook_files.is_empty())
        .collect();
    books.extend(single_files);

    let total_found = books.len();
    info!(
        library_id = %library_id,
        folder = %folder_path.display(),
        discovered = total_found,
        "Discovered book items in folder"
    );

    // Preload existing authors & series for this library for fast case-insensitive lookup
    let mut author_cache: HashMap<String, String> = HashMap::new();
    if let Ok(rows) = sqlx::query("SELECT id, name FROM authors WHERE libraryId = ?")
        .bind(library_id)
        .fetch_all(db.read_pool())
        .await
    {
        for r in rows {
            let id: String = r.try_get("id").unwrap_or_default();
            let name: String = r.try_get("name").unwrap_or_default();
            if !name.is_empty() {
                author_cache.insert(name.to_ascii_lowercase(), id);
            }
        }
    }

    let mut series_cache: HashMap<String, String> = HashMap::new();
    if let Ok(rows) = sqlx::query("SELECT id, name FROM series WHERE libraryId = ?")
        .bind(library_id)
        .fetch_all(db.read_pool())
        .await
    {
        for r in rows {
            let id: String = r.try_get("id").unwrap_or_default();
            let name: String = r.try_get("name").unwrap_or_default();
            if !name.is_empty() {
                series_cache.insert(name.to_ascii_lowercase(), id);
            }
        }
    }

    let mut stats = FolderScanStats {
        total_found,
        ..Default::default()
    };

    for (index, mut discovered) in books.into_iter().enumerate() {
        discovered.audio_files.sort();
        discovered.ebook_files.sort();
        discovered.image_files.sort();

        let item_posix = to_posix_string(&discovered.item_path);
        let rel_path = discovered
            .item_path
            .strip_prefix(folder_path)
            .map(to_posix_string)
            .unwrap_or_else(|_| {
                discovered
                    .item_path
                    .file_name()
                    .and_then(|s| s.to_str())
                    .unwrap_or("Untitled")
                    .to_string()
            });

        // Check if already in DB (and whether it needs backfilling covers/authors/rescan)
        let existing_row = sqlx::query(
            r#"SELECT li.id AS itemId, li.mediaId AS bookId, b.coverPath,
                      (SELECT COUNT(*) FROM bookAuthors ba WHERE ba.bookId = b.id) AS authorCount
               FROM libraryItems li
               JOIN books b ON b.id = li.mediaId
               WHERE li.libraryId = ? AND li.path = ?
               LIMIT 1"#,
        )
        .bind(library_id)
        .bind(&item_posix)
        .fetch_optional(db.read_pool())
        .await
        .map_err(|e| AppError::Database(e.to_string()))?;

        let existing_ids: Option<(String, String)> = if let Some(ref r) = existing_row {
            let item_id: String = r.try_get("itemId").unwrap_or_default();
            let book_id: String = r.try_get("bookId").unwrap_or_default();
            let cover_path: Option<String> = r.try_get("coverPath").ok().flatten();
            let author_count: i64 = r.try_get("authorCount").unwrap_or(0);
            let missing_cover = cover_path.as_deref().map(|s| s.is_empty()).unwrap_or(true);

            if !opts.force && !missing_cover && author_count > 0 {
                stats.skipped += 1;
                on_progress(ScanProgressUpdate {
                    processed: index + 1,
                    total: total_found,
                    current_title: rel_path.clone(),
                    item_id: Some(item_id),
                    was_added: false,
                });
                continue;
            }
            Some((item_id, book_id))
        } else {
            None
        };

        let (item_id, book_id, is_update) = match existing_ids {
            Some((iid, bid)) => (iid, bid, true),
            None => (
                Uuid::new_v4().to_string(),
                Uuid::new_v4().to_string(),
                false,
            ),
        };

        // Parse optional Audiobookshelf `metadata.json` sidecar if present
        let sidecar: Option<Value> = discovered
            .metadata_json
            .as_ref()
            .and_then(|p| std::fs::read_to_string(p).ok())
            .and_then(|s| serde_json::from_str(&s).ok());

        let (folder_author, folder_series, folder_title) = if discovered.is_file {
            let stem = discovered
                .item_path
                .file_stem()
                .and_then(|s| s.to_str())
                .map(str::to_string);
            (None, None, stem)
        } else {
            parse_folder_hierarchy(&rel_path)
        };

        // Probe audio files via native `lofty`
        let mut total_duration = 0.0_f64;
        let mut total_size = 0_i64;
        let mut audio_files_json = Vec::with_capacity(discovered.audio_files.len());
        let mut library_files_json = Vec::new();

        let mut tag_title: Option<String> = None;
        let mut tag_subtitle: Option<String> = None;
        let mut tag_authors: Vec<String> = Vec::new();
        let mut tag_narrators: Vec<String> = Vec::new();
        let mut tag_year: Option<String> = None;
        let mut tag_publisher: Option<String> = None;
        let mut tag_description: Option<String> = None;
        let mut tag_language: Option<String> = None;
        let mut tag_asin: Option<String> = None;
        let mut tag_isbn: Option<String> = None;
        let mut tag_genres: Vec<String> = Vec::new();
        let mut tag_series: Vec<(String, Option<String>)> = Vec::new();
        let mut embedded_cover_source: Option<PathBuf> = None;

        for (idx, file_path) in discovered.audio_files.iter().enumerate() {
            let size = std::fs::metadata(file_path)
                .map(|m| m.len() as i64)
                .unwrap_or(0);
            total_size += size;
            let probe = probe_audio_file(file_path);
            let dur = probe.as_ref().map(|p| p.duration).unwrap_or(0.0);
            let bit_rate = probe.as_ref().map(|p| p.bit_rate).unwrap_or(0);
            let channels = probe.as_ref().map(|p| p.channels).unwrap_or(2);
            total_duration += dur;

            if let Some(p) = &probe {
                if tag_title.is_none() {
                    tag_title = p.album.clone().or_else(|| p.title.clone());
                }
                if tag_subtitle.is_none() {
                    tag_subtitle = p.subtitle.clone();
                }
                if tag_authors.is_empty() {
                    if let Some(a) = p.album_artist.as_deref().or(p.artist.as_deref()) {
                        tag_authors = split_names(a);
                    }
                }
                if tag_narrators.is_empty() {
                    if let Some(n) = p.narrator.as_deref() {
                        tag_narrators = split_names(n);
                    }
                }
                if tag_year.is_none() {
                    tag_year = p.year.clone();
                }
                if tag_publisher.is_none() {
                    tag_publisher = p.publisher.clone();
                }
                if tag_description.is_none() {
                    tag_description = p.description.clone();
                }
                if tag_language.is_none() {
                    tag_language = p.language.clone();
                }
                if tag_asin.is_none() {
                    tag_asin = p.asin.clone();
                }
                if tag_isbn.is_none() {
                    tag_isbn = p.isbn.clone();
                }
                if let Some(g) = &p.genre {
                    for part in split_names(g) {
                        if !tag_genres.iter().any(|x| x.eq_ignore_ascii_case(&part)) {
                            tag_genres.push(part);
                        }
                    }
                }
                if tag_series.is_empty() {
                    if let Some(s) = &p.series {
                        tag_series.push((s.clone(), p.series_part.clone()));
                    }
                }
                if embedded_cover_source.is_none() && p.has_embedded_cover {
                    embedded_cover_source = Some(file_path.clone());
                }
            }

            let filename = file_path
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("track.mp3")
                .to_string();
            let ext = ext_lower(file_path)
                .map(|e| format!(".{e}"))
                .unwrap_or_default();
            let posix = to_posix_string(file_path);

            audio_files_json.push(json!({
                "index": idx + 1,
                "ino": format!("{item_id}-{idx}"),
                "metadata": {
                    "filename": filename,
                    "ext": ext,
                    "path": posix,
                    "relPath": filename,
                    "size": size
                },
                "duration": dur,
                "bitRate": bit_rate,
                "channels": channels,
                "mimeType": mime_for_audio(file_path),
                "exclude": false
            }));
            library_files_json.push(json!({
                "ino": format!("{item_id}-a{idx}"),
                "metadata": {
                    "filename": filename,
                    "ext": ext,
                    "path": posix,
                    "relPath": filename,
                    "size": size
                },
                "fileType": "audio"
            }));
        }

        // Detect ebook file (first ebook in folder/file)
        let mut ebook_file_json: Option<Value> = None;
        for (idx, ep) in discovered.ebook_files.iter().enumerate() {
            let size = std::fs::metadata(ep).map(|m| m.len() as i64).unwrap_or(0);
            total_size += size;
            let filename = ep
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("book.epub")
                .to_string();
            let ext_no_dot = ext_lower(ep).unwrap_or_else(|| "epub".into());
            let posix = to_posix_string(ep);
            if ebook_file_json.is_none() {
                ebook_file_json = Some(json!({
                    "ino": format!("{item_id}-e{idx}"),
                    "metadata": {
                        "filename": filename,
                        "ext": format!(".{ext_no_dot}"),
                        "path": posix,
                        "relPath": filename,
                        "size": size
                    },
                    "ebookFormat": ext_no_dot
                }));
            }
            library_files_json.push(json!({
                "ino": format!("{item_id}-e{idx}"),
                "metadata": {
                    "filename": filename,
                    "ext": format!(".{ext_no_dot}"),
                    "path": posix,
                    "relPath": filename,
                    "size": size
                },
                "fileType": "ebook"
            }));
        }

        // Detect cover image: folder image first, then embedded audio artwork extracted to metadata cache
        let cover_path: Option<String> =
            if let Some(folder_img) = find_folder_cover(&discovered.image_files) {
                Some(to_posix_string(&folder_img))
            } else {
                let source_audio = embedded_cover_source
                    .as_deref()
                    .or_else(|| discovered.audio_files.first().map(PathBuf::as_path));
                if let Some(audio_p) = source_audio {
                    let item_meta_dir = opts.metadata_path.join("items").join(&item_id);
                    extract_embedded_cover(audio_p, "cover", &item_meta_dir)
                        .map(|p| to_posix_string(&p))
                } else {
                    None
                }
            };

        for (idx, img) in discovered.image_files.iter().enumerate() {
            let size = std::fs::metadata(img).map(|m| m.len() as i64).unwrap_or(0);
            let filename = img
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("cover.jpg")
                .to_string();
            let ext = ext_lower(img).map(|e| format!(".{e}")).unwrap_or_default();
            library_files_json.push(json!({
                "ino": format!("{item_id}-i{idx}"),
                "metadata": {
                    "filename": filename,
                    "ext": ext,
                    "path": to_posix_string(img),
                    "relPath": filename,
                    "size": size
                },
                "fileType": "image"
            }));
        }

        // Merge sidecar `metadata.json` > audio tags > folder hierarchy
        let sc_str = |key: &str| -> Option<String> {
            sidecar
                .as_ref()
                .and_then(|v| v.get(key))
                .and_then(|v| v.as_str())
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
        };
        let sc_vec = |key: &str| -> Vec<String> {
            sidecar
                .as_ref()
                .and_then(|v| v.get(key))
                .and_then(|v| v.as_array())
                .map(|a| {
                    a.iter()
                        .filter_map(|x| x.as_str().map(|s| s.trim().to_string()))
                        .filter(|s| !s.is_empty())
                        .collect()
                })
                .unwrap_or_default()
        };

        let title = sc_str("title")
            .or(tag_title)
            .or(folder_title)
            .unwrap_or_else(|| "Untitled".to_string());
        let subtitle = sc_str("subtitle").or(tag_subtitle);
        let published_year = sc_str("publishedYear").or(tag_year);
        let publisher = sc_str("publisher").or(tag_publisher);
        let description =
            sanitize_description(sc_str("description").or(tag_description).as_deref());
        let language = sc_str("language").or(tag_language);
        let asin = sc_str("asin").or(tag_asin);
        let isbn = sc_str("isbn").or(tag_isbn);
        let explicit = sidecar
            .as_ref()
            .and_then(|v| v.get("explicit"))
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        let abridged = sidecar
            .as_ref()
            .and_then(|v| v.get("abridged"))
            .and_then(|v| v.as_bool())
            .unwrap_or(false);

        let authors: Vec<String> = {
            let from_sc = sc_vec("authors");
            if !from_sc.is_empty() {
                from_sc
            } else if !tag_authors.is_empty() {
                tag_authors
            } else if let Some(fa) = folder_author {
                split_names(&fa)
            } else {
                Vec::new()
            }
        };

        let narrators: Vec<String> = {
            let from_sc = sc_vec("narrators");
            if !from_sc.is_empty() {
                from_sc
            } else {
                tag_narrators
            }
        };

        let genres: Vec<String> = {
            let from_sc = sc_vec("genres");
            if !from_sc.is_empty() {
                from_sc
            } else {
                tag_genres
            }
        };

        let tags: Vec<String> = sc_vec("tags");

        let series_list: Vec<(String, Option<String>)> = {
            let from_sc: Vec<(String, Option<String>)> = sc_vec("series")
                .into_iter()
                .filter_map(|s| parse_series_entry(&s))
                .collect();
            if !from_sc.is_empty() {
                from_sc
            } else if !tag_series.is_empty() {
                tag_series
            } else if let Some(fs) = folder_series {
                parse_series_entry(&fs).into_iter().collect()
            } else {
                Vec::new()
            }
        };

        let chapters_json: Value = sidecar
            .as_ref()
            .and_then(|v| v.get("chapters"))
            .filter(|v| v.is_array())
            .cloned()
            .unwrap_or_else(|| json!([]));

        let author_names_first_last = authors.join(", ");
        let author_names_last_first = authors
            .iter()
            .map(|a| to_last_first(a))
            .collect::<Vec<_>>()
            .join(", ");
        let title_ignore_prefix = ignore_prefix(&title);
        let now = Utc::now().to_rfc3339();
        let ebook_str = ebook_file_json.as_ref().map(|v| v.to_string());

        let mut tx = db
            .write_pool()
            .begin()
            .await
            .map_err(|e| AppError::Database(e.to_string()))?;

        if is_update {
            sqlx::query(
                r#"UPDATE books
                   SET title = ?, titleIgnorePrefix = ?, subtitle = ?, publishedYear = ?,
                       publisher = ?, description = ?, isbn = ?, asin = ?, language = ?,
                       explicit = ?, abridged = ?, coverPath = COALESCE(?, coverPath),
                       duration = ?, narrators = ?, audioFiles = ?, ebookFile = ?,
                       chapters = ?, tags = ?, genres = ?, updatedAt = ?
                   WHERE id = ?"#,
            )
            .bind(&title)
            .bind(&title_ignore_prefix)
            .bind(&subtitle)
            .bind(&published_year)
            .bind(&publisher)
            .bind(&description)
            .bind(&isbn)
            .bind(&asin)
            .bind(&language)
            .bind(if explicit { 1i64 } else { 0i64 })
            .bind(if abridged { 1i64 } else { 0i64 })
            .bind(&cover_path)
            .bind(total_duration)
            .bind(serde_json::to_string(&narrators).unwrap_or_else(|_| "[]".into()))
            .bind(serde_json::to_string(&audio_files_json).unwrap_or_else(|_| "[]".into()))
            .bind(&ebook_str)
            .bind(chapters_json.to_string())
            .bind(serde_json::to_string(&tags).unwrap_or_else(|_| "[]".into()))
            .bind(serde_json::to_string(&genres).unwrap_or_else(|_| "[]".into()))
            .bind(&now)
            .bind(&book_id)
            .execute(&mut *tx)
            .await
            .map_err(|e| AppError::Database(e.to_string()))?;

            sqlx::query(
                r#"UPDATE libraryItems
                   SET size = ?, libraryFiles = ?, title = ?, titleIgnorePrefix = ?,
                       authorNamesFirstLast = ?, authorNamesLastFirst = ?, updatedAt = ?
                   WHERE id = ?"#,
            )
            .bind(total_size)
            .bind(serde_json::to_string(&library_files_json).unwrap_or_else(|_| "[]".into()))
            .bind(&title)
            .bind(&title_ignore_prefix)
            .bind(&author_names_first_last)
            .bind(&author_names_last_first)
            .bind(&now)
            .bind(&item_id)
            .execute(&mut *tx)
            .await
            .map_err(|e| AppError::Database(e.to_string()))?;

            sqlx::query("DELETE FROM bookAuthors WHERE bookId = ?")
                .bind(&book_id)
                .execute(&mut *tx)
                .await
                .map_err(|e| AppError::Database(e.to_string()))?;
            sqlx::query("DELETE FROM bookSeries WHERE bookId = ?")
                .bind(&book_id)
                .execute(&mut *tx)
                .await
                .map_err(|e| AppError::Database(e.to_string()))?;
        } else {
            sqlx::query(
                r#"INSERT INTO books
                   (id, title, titleIgnorePrefix, subtitle, publishedYear, publisher, description,
                    isbn, asin, language, explicit, abridged, coverPath, duration, narrators,
                    audioFiles, ebookFile, chapters, tags, genres, createdAt, updatedAt)
                   VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)"#,
            )
            .bind(&book_id)
            .bind(&title)
            .bind(&title_ignore_prefix)
            .bind(&subtitle)
            .bind(&published_year)
            .bind(&publisher)
            .bind(&description)
            .bind(&isbn)
            .bind(&asin)
            .bind(&language)
            .bind(if explicit { 1i64 } else { 0i64 })
            .bind(if abridged { 1i64 } else { 0i64 })
            .bind(&cover_path)
            .bind(total_duration)
            .bind(serde_json::to_string(&narrators).unwrap_or_else(|_| "[]".into()))
            .bind(serde_json::to_string(&audio_files_json).unwrap_or_else(|_| "[]".into()))
            .bind(&ebook_str)
            .bind(chapters_json.to_string())
            .bind(serde_json::to_string(&tags).unwrap_or_else(|_| "[]".into()))
            .bind(serde_json::to_string(&genres).unwrap_or_else(|_| "[]".into()))
            .bind(&now)
            .bind(&now)
            .execute(&mut *tx)
            .await
            .map_err(|e| AppError::Database(e.to_string()))?;

            sqlx::query(
                r#"INSERT INTO libraryItems
                   (id, ino, isFile, isMissing, isInvalid, size, path, relPath, mediaId, mediaType,
                    libraryId, libraryFolderId, libraryFiles, extraData, title, titleIgnorePrefix,
                    authorNamesFirstLast, authorNamesLastFirst, createdAt, updatedAt)
                   VALUES (?, ?, ?, 0, 0, ?, ?, ?, ?, 'book', ?, ?, ?, '{}', ?, ?, ?, ?, ?, ?)"#,
            )
            .bind(&item_id)
            .bind(&item_id)
            .bind(if discovered.is_file { 1i64 } else { 0i64 })
            .bind(total_size)
            .bind(&item_posix)
            .bind(&rel_path)
            .bind(&book_id)
            .bind(library_id)
            .bind(folder_id)
            .bind(serde_json::to_string(&library_files_json).unwrap_or_else(|_| "[]".into()))
            .bind(&title)
            .bind(&title_ignore_prefix)
            .bind(&author_names_first_last)
            .bind(&author_names_last_first)
            .bind(&now)
            .bind(&now)
            .execute(&mut *tx)
            .await
            .map_err(|e| AppError::Database(e.to_string()))?;
        }

        // Upsert authors + bookAuthors
        for author_name in &authors {
            let key = author_name.to_ascii_lowercase();
            let author_id = if let Some(existing_aid) = author_cache.get(&key) {
                existing_aid.clone()
            } else {
                let new_aid = Uuid::new_v4().to_string();
                sqlx::query(
                    "INSERT INTO authors (id, name, lastFirst, libraryId, createdAt, updatedAt) VALUES (?, ?, ?, ?, ?, ?)",
                )
                .bind(&new_aid)
                .bind(author_name)
                .bind(to_last_first(author_name))
                .bind(library_id)
                .bind(&now)
                .bind(&now)
                .execute(&mut *tx)
                .await
                .map_err(|e| AppError::Database(e.to_string()))?;
                author_cache.insert(key, new_aid.clone());
                new_aid
            };
            sqlx::query(
                "INSERT INTO bookAuthors (id, bookId, authorId, createdAt, updatedAt) VALUES (?, ?, ?, ?, ?)",
            )
            .bind(Uuid::new_v4().to_string())
            .bind(&book_id)
            .bind(&author_id)
            .bind(&now)
            .bind(&now)
            .execute(&mut *tx)
            .await
            .map_err(|e| AppError::Database(e.to_string()))?;
        }

        // Upsert series + bookSeries
        for (series_name, seq) in &series_list {
            let key = series_name.to_ascii_lowercase();
            let series_id = if let Some(existing_sid) = series_cache.get(&key) {
                existing_sid.clone()
            } else {
                let new_sid = Uuid::new_v4().to_string();
                sqlx::query(
                    "INSERT INTO series (id, name, nameIgnorePrefix, libraryId, createdAt, updatedAt) VALUES (?, ?, ?, ?, ?, ?)",
                )
                .bind(&new_sid)
                .bind(series_name)
                .bind(ignore_prefix(series_name))
                .bind(library_id)
                .bind(&now)
                .bind(&now)
                .execute(&mut *tx)
                .await
                .map_err(|e| AppError::Database(e.to_string()))?;
                series_cache.insert(key, new_sid.clone());
                new_sid
            };
            sqlx::query(
                "INSERT INTO bookSeries (id, sequence, bookId, seriesId, createdAt, updatedAt) VALUES (?, ?, ?, ?, ?, ?)",
            )
            .bind(Uuid::new_v4().to_string())
            .bind(seq)
            .bind(&book_id)
            .bind(&series_id)
            .bind(&now)
            .bind(&now)
            .execute(&mut *tx)
            .await
            .map_err(|e| AppError::Database(e.to_string()))?;
        }

        tx.commit()
            .await
            .map_err(|e| AppError::Database(e.to_string()))?;

        if is_update {
            stats.updated += 1;
            debug!(
                title = %title,
                authors = %author_names_first_last,
                has_cover = cover_path.is_some(),
                tracks = audio_files_json.len(),
                "Updated book during scan"
            );
        } else {
            stats.added += 1;
            debug!(
                title = %title,
                authors = %author_names_first_last,
                has_cover = cover_path.is_some(),
                tracks = audio_files_json.len(),
                "Added book during scan"
            );
        }

        if cover_path.is_none() {
            warn!(title = %title, path = %item_posix, "Book scanned without folder or embedded cover");
        }

        on_progress(ScanProgressUpdate {
            processed: index + 1,
            total: total_found,
            current_title: title,
            item_id: Some(item_id),
            was_added: !is_update,
        });
    }

    info!(
        library_id = %library_id,
        folder = %folder_path.display(),
        added = stats.added,
        updated = stats.updated,
        skipped = stats.skipped,
        total = stats.total_found,
        "Completed book folder scan"
    );

    Ok(stats)
}
