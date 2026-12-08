use rustyshelf_core::validation::validate_epub3_overlay_flags;
use rustyshelf_core::{AppError, AppResult};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{Read, Write};
use std::path::Path;
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipArchive, ZipWriter};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SmilCue {
    pub index: usize,
    pub text_href: String,
    pub fragment_id: Option<String>,
    pub audio_track_index: usize,
    pub clip_begin: f64,
    pub clip_end: f64,
    pub global_start: f64,
    pub global_end: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SmilAudioTrack {
    pub index: usize,
    pub href: String,
    pub exists_in_archive: bool,
    pub duration: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Epub3OverlayManifest {
    pub epub_version: String,
    pub is_epub3: bool,
    pub has_media_overlays: bool,
    pub has_embedded_audio: bool,
    pub is_valid_read_along: bool,
    pub validation_error: Option<String>,
    pub total_duration: f64,
    pub title: Option<String>,
    pub authors: Vec<String>,
    pub audio_tracks: Vec<SmilAudioTrack>,
    pub cues: Vec<SmilCue>,
}

/// Parse SMIL 3.0 clock values (`hh:mm:ss.fff`, `mm:ss`, timecount `h`/`min`/`s`/`ms`, or bare seconds).
pub fn parse_smil_clock_value(raw: &str) -> Option<f64> {
    let s = raw.trim();
    if s.is_empty() || s.starts_with('-') {
        return None;
    }

    if s.contains(':') {
        let parts: Vec<&str> = s.split(':').collect();
        if parts.len() != 2 && parts.len() != 3 {
            return None;
        }
        if parts.iter().any(|p| p.trim().is_empty()) {
            return None;
        }
        let nums: Option<Vec<f64>> = parts.iter().map(|p| p.trim().parse::<f64>().ok()).collect();
        let nums = nums?;
        if nums.iter().any(|&v| !v.is_finite() || v < 0.0) {
            return None;
        }
        return if nums.len() == 3 {
            Some(nums[0] * 3600.0 + nums[1] * 60.0 + nums[2])
        } else {
            Some(nums[0] * 60.0 + nums[1])
        };
    }

    if let Some(v) = s.strip_suffix("ms") {
        let n: f64 = v.trim().parse().ok()?;
        return (n.is_finite() && n >= 0.0).then_some(n / 1000.0);
    }
    if let Some(v) = s.strip_suffix("min") {
        let n: f64 = v.trim().parse().ok()?;
        return (n.is_finite() && n >= 0.0).then_some(n * 60.0);
    }
    if let Some(v) = s.strip_suffix('h') {
        let n: f64 = v.trim().parse().ok()?;
        return (n.is_finite() && n >= 0.0).then_some(n * 3600.0);
    }
    if let Some(v) = s.strip_suffix('s') {
        let n: f64 = v.trim().parse().ok()?;
        return (n.is_finite() && n >= 0.0).then_some(n);
    }

    let n: f64 = s.parse().ok()?;
    (n.is_finite() && n >= 0.0).then_some(n)
}

/// Safely resolve a relative path inside an EPUB ZIP archive (blocks `../` traversal & external URL schemes).
pub fn resolve_epub_path(base_dir: &str, rel_href: &str) -> Option<(String, Option<String>)> {
    let trimmed = rel_href.trim();
    if trimmed.is_empty() {
        return None;
    }
    let lower = trimmed.to_ascii_lowercase();
    if lower.starts_with("http://")
        || lower.starts_with("https://")
        || lower.starts_with("file:")
        || lower.starts_with("javascript:")
        || lower.starts_with("data:")
    {
        return None;
    }

    let (path_part, frag) = match trimmed.split_once('#') {
        Some((p, f)) => (p, Some(f.to_string()).filter(|s| !s.is_empty())),
        None => (trimmed, None),
    };

    let combined = if path_part.starts_with('/') {
        path_part.trim_start_matches('/').to_string()
    } else if base_dir.is_empty() {
        path_part.to_string()
    } else {
        format!("{base_dir}/{path_part}")
    };

    let mut stack: Vec<&str> = Vec::new();
    for seg in combined.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                stack.pop()?;
            }
            s => stack.push(s),
        }
    }
    if stack.is_empty() {
        return None;
    }
    Some((stack.join("/"), frag))
}

fn dir_of(posix_path: &str) -> &str {
    posix_path.rsplit_once('/').map(|(d, _)| d).unwrap_or("")
}

fn read_zip_string(archive: &mut ZipArchive<File>, entry_name: &str) -> Option<String> {
    let mut file = archive.by_name(entry_name).ok()?;
    let mut buf = String::new();
    file.read_to_string(&mut buf).ok()?;
    Some(buf)
}

/// Parse an EPUB archive's OPF + SMIL 3.0 Media Overlays and perform strict EPUB3+audio validation.
pub fn parse_epub3_media_overlays(epub_path: &Path) -> AppResult<Epub3OverlayManifest> {
    let file = File::open(epub_path)
        .map_err(|e| AppError::NotFound(format!("Failed to open EPUB: {e}")))?;
    let mut archive = ZipArchive::new(file).map_err(|_| {
        AppError::BadRequest("Selected file is not a valid EPUB archive".to_string())
    })?;

    let entry_names: HashSet<String> = (0..archive.len())
        .filter_map(|i| archive.by_index(i).ok().map(|f| f.name().to_string()))
        .collect();

    let container_xml = read_zip_string(&mut archive, "META-INF/container.xml")
        .ok_or_else(|| AppError::BadRequest("EPUB missing META-INF/container.xml".to_string()))?;
    let container_doc = roxmltree::Document::parse(&container_xml)
        .map_err(|_| AppError::BadRequest("Invalid container.xml".to_string()))?;

    let opf_path = container_doc
        .descendants()
        .find(|n| n.tag_name().name() == "rootfile")
        .and_then(|n| n.attribute("full-path"))
        .map(|s| s.replace('\\', "/"))
        .ok_or_else(|| AppError::BadRequest("EPUB container.xml missing rootfile".to_string()))?;

    let opf_xml = read_zip_string(&mut archive, &opf_path)
        .ok_or_else(|| AppError::BadRequest("EPUB missing OPF package document".to_string()))?;
    let opf_doc = roxmltree::Document::parse(&opf_xml)
        .map_err(|_| AppError::BadRequest("Invalid OPF XML".to_string()))?;

    let pkg_node = opf_doc
        .descendants()
        .find(|n| n.tag_name().name() == "package")
        .ok_or_else(|| AppError::BadRequest("OPF missing <package> element".to_string()))?;

    let epub_version = pkg_node
        .attribute("version")
        .unwrap_or("")
        .trim()
        .to_string();
    let is_epub3 = epub_version == "3" || epub_version.starts_with("3.");

    let title = opf_doc
        .descendants()
        .find(|n| n.tag_name().name() == "title")
        .and_then(|n| n.text())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());

    let authors: Vec<String> = opf_doc
        .descendants()
        .filter(|n| n.tag_name().name() == "creator")
        .filter_map(|n| n.text().map(|s| s.trim().to_string()))
        .filter(|s| !s.is_empty())
        .collect();

    let opf_dir = dir_of(&opf_path).to_string();

    // Map manifest item id -> (resolved_href, media_overlay_id)
    let mut manifest_hrefs: HashMap<String, String> = HashMap::new();
    let mut manifest_overlays: HashMap<String, String> = HashMap::new();
    for item in opf_doc
        .descendants()
        .filter(|n| n.tag_name().name() == "item")
    {
        if let (Some(id), Some(href)) = (item.attribute("id"), item.attribute("href")) {
            if let Some((resolved, _)) = resolve_epub_path(&opf_dir, href) {
                manifest_hrefs.insert(id.to_string(), resolved);
                if let Some(mo) = item.attribute("media-overlay") {
                    manifest_overlays.insert(id.to_string(), mo.to_string());
                }
            }
        }
    }

    // Walk spine in order and collect SMIL overlay hrefs
    let mut smil_paths: Vec<String> = Vec::new();
    let mut seen_smil: HashSet<String> = HashSet::new();
    for itemref in opf_doc
        .descendants()
        .filter(|n| n.tag_name().name() == "itemref")
    {
        if let Some(idref) = itemref.attribute("idref") {
            if let Some(mo_id) = manifest_overlays.get(idref) {
                if let Some(smil_href) = manifest_hrefs.get(mo_id) {
                    if seen_smil.insert(smil_href.clone()) {
                        smil_paths.push(smil_href.clone());
                    }
                }
            }
        }
    }

    let mut cues: Vec<SmilCue> = Vec::new();
    let mut track_idx_by_href: HashMap<String, usize> = HashMap::new();
    let mut audio_tracks: Vec<SmilAudioTrack> = Vec::new();
    let mut cumulative = 0.0_f64;

    for smil_path in smil_paths {
        let Some(smil_xml) = read_zip_string(&mut archive, &smil_path) else {
            continue;
        };
        let Ok(smil_doc) = roxmltree::Document::parse(&smil_xml) else {
            continue;
        };
        let smil_dir = dir_of(&smil_path);

        for par in smil_doc
            .descendants()
            .filter(|n| n.tag_name().name() == "par")
        {
            let text_node = par.children().find(|c| c.tag_name().name() == "text");
            let audio_node = par.children().find(|c| c.tag_name().name() == "audio");
            let (Some(tn), Some(an)) = (text_node, audio_node) else {
                continue;
            };
            let (Some(text_src), Some(audio_src)) = (tn.attribute("src"), an.attribute("src"))
            else {
                continue;
            };
            let Some((text_href, frag)) = resolve_epub_path(smil_dir, text_src) else {
                continue;
            };
            let Some((audio_href, _)) = resolve_epub_path(smil_dir, audio_src) else {
                continue;
            };

            let clip_begin = an
                .attribute("clipBegin")
                .and_then(parse_smil_clock_value)
                .unwrap_or(0.0);
            let Some(clip_end) = an.attribute("clipEnd").and_then(parse_smil_clock_value) else {
                continue;
            };
            if clip_end < clip_begin {
                continue;
            }

            let track_index = if let Some(&idx) = track_idx_by_href.get(&audio_href) {
                idx
            } else {
                let idx = audio_tracks.len();
                let exists = entry_names.contains(&audio_href);
                audio_tracks.push(SmilAudioTrack {
                    index: idx,
                    href: audio_href.clone(),
                    exists_in_archive: exists,
                    duration: 0.0,
                });
                track_idx_by_href.insert(audio_href, idx);
                idx
            };

            let dur = clip_end - clip_begin;
            if clip_end > audio_tracks[track_index].duration {
                audio_tracks[track_index].duration = clip_end;
            }
            let global_start = cumulative;
            let global_end = cumulative + dur;
            cumulative = global_end;

            cues.push(SmilCue {
                index: cues.len(),
                text_href,
                fragment_id: frag,
                audio_track_index: track_index,
                clip_begin,
                clip_end,
                global_start,
                global_end,
            });
        }
    }

    let has_media_overlays = !cues.is_empty();
    let has_embedded_audio =
        !audio_tracks.is_empty() && audio_tracks.iter().all(|t| t.exists_in_archive);
    let validation = validate_epub3_overlay_flags(
        is_epub3,
        Some(&epub_version),
        has_media_overlays,
        has_embedded_audio,
    );

    Ok(Epub3OverlayManifest {
        epub_version,
        is_epub3,
        has_media_overlays,
        has_embedded_audio,
        is_valid_read_along: validation.is_ok(),
        validation_error: validation.err(),
        total_duration: (cumulative * 1000.0).round() / 1000.0,
        title,
        authors,
        audio_tracks,
        cues,
    })
}

/// Create an audio-stripped lightweight EPUB (`?lite=1`) preserving `mimetype` (stored uncompressed),
/// OPF, XHTML, CSS, and images while stripping embedded audio files for fast web/mobile loading.
pub fn create_audio_stripped_epub(src_epub: &Path, dst_epub: &Path) -> AppResult<bool> {
    let file = File::open(src_epub)
        .map_err(|e| AppError::NotFound(format!("Source EPUB not found: {e}")))?;
    let mut src = ZipArchive::new(file)
        .map_err(|_| AppError::BadRequest("Invalid EPUB archive".to_string()))?;

    let audio_exts = [
        "mp3", "m4a", "m4b", "mp4", "ogg", "oga", "opus", "aac", "wav", "flac",
    ];
    let mut stripped_any = false;

    if let Some(parent) = dst_epub.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| AppError::Internal(format!("Failed to create cache dir: {e}")))?;
    }
    let out_file = File::create(dst_epub)
        .map_err(|e| AppError::Internal(format!("Failed to create lite EPUB: {e}")))?;
    let mut writer = ZipWriter::new(out_file);

    for i in 0..src.len() {
        let mut entry = src
            .by_index(i)
            .map_err(|e| AppError::Internal(format!("ZIP read error: {e}")))?;
        let name = entry.name().to_string();
        let is_audio = Path::new(&name)
            .extension()
            .and_then(|e| e.to_str())
            .map(|s| audio_exts.contains(&s.to_ascii_lowercase().as_str()))
            .unwrap_or(false);
        if is_audio {
            stripped_any = true;
            continue;
        }

        let method = if name == "mimetype" {
            CompressionMethod::Stored
        } else {
            CompressionMethod::Deflated
        };
        let opts = SimpleFileOptions::default().compression_method(method);
        writer
            .start_file(&name, opts)
            .map_err(|e| AppError::Internal(format!("ZIP write error: {e}")))?;
        let mut data = Vec::new();
        entry
            .read_to_end(&mut data)
            .map_err(|e| AppError::Internal(format!("ZIP read error: {e}")))?;
        writer
            .write_all(&data)
            .map_err(|e| AppError::Internal(format!("ZIP write error: {e}")))?;
    }

    writer
        .finish()
        .map_err(|e| AppError::Internal(format!("ZIP finish error: {e}")))?;
    Ok(stripped_any)
}

/// Extract an embedded SMIL audio track (by 0-based `track_index`) from an EPUB3 archive into
/// `cache_dir` (idempotent: reuses cached file if already extracted).
pub fn extract_audio_track_to_file(
    epub_path: &Path,
    track_index: usize,
    cache_dir: &Path,
) -> AppResult<std::path::PathBuf> {
    let manifest = parse_epub3_media_overlays(epub_path)?;
    let track = manifest
        .audio_tracks
        .get(track_index)
        .ok_or_else(|| AppError::NotFound(format!("Audio track {track_index} not found")))?;
    if !track.exists_in_archive {
        return Err(AppError::NotFound(format!(
            "Embedded audio entry \"{}\" is missing from archive",
            track.href
        )));
    }

    let ext = Path::new(&track.href)
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("mp3");
    std::fs::create_dir_all(cache_dir)
        .map_err(|e| AppError::Internal(format!("Failed to create audio cache dir: {e}")))?;
    let out_path = cache_dir.join(format!("track-{track_index}.{ext}"));
    if out_path.exists() {
        return Ok(out_path);
    }

    let file = File::open(epub_path)
        .map_err(|e| AppError::NotFound(format!("Failed to open EPUB: {e}")))?;
    let mut archive = ZipArchive::new(file)
        .map_err(|_| AppError::BadRequest("Invalid EPUB archive".to_string()))?;
    let mut entry = archive
        .by_name(&track.href)
        .map_err(|_| AppError::NotFound("Audio track entry missing".to_string()))?;

    let tmp_path = cache_dir.join(format!("track-{track_index}.{ext}.tmp"));
    let mut out = File::create(&tmp_path)
        .map_err(|e| AppError::Internal(format!("Failed to create temp audio file: {e}")))?;
    std::io::copy(&mut entry, &mut out)
        .map_err(|e| AppError::Internal(format!("Failed to extract audio track: {e}")))?;
    drop(out);
    std::fs::rename(&tmp_path, &out_path)
        .map_err(|e| AppError::Internal(format!("Failed to finalize extracted track: {e}")))?;

    Ok(out_path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    fn build_test_epub(path: &Path, version: &str, include_smil: bool, include_audio: bool) {
        let f = File::create(path).unwrap();
        let mut z = ZipWriter::new(f);
        let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);

        z.start_file("mimetype", opts).unwrap();
        z.write_all(b"application/epub+zip").unwrap();

        z.start_file("META-INF/container.xml", opts).unwrap();
        z.write_all(
            br#"<?xml version="1.0"?><container version="1.0" xmlns="urn:oasis:names:tc:opendocument:xmlns:container"><rootfiles><rootfile full-path="OEBPS/content.opf" media-type="application/oebps-package+xml"/></rootfiles></container>"#,
        )
        .unwrap();

        let smil_attr = if include_smil {
            r#" media-overlay="smil1""#
        } else {
            ""
        };
        let opf = format!(
            r#"<?xml version="1.0"?><opf:package xmlns:opf="http://www.idpf.org/2007/opf" version="{version}"><metadata xmlns:dc="http://purl.org/dc/elements/1.1/"><dc:title>Dune</dc:title><dc:creator>Frank Herbert</dc:creator></metadata><manifest><item id="ch1" href="ch1.xhtml" media-type="application/xhtml+xml"{smil_attr}/><item id="smil1" href="ch1.smil" media-type="application/smil+xml"/></manifest><spine><itemref idref="ch1"/></spine></opf:package>"#
        );
        z.start_file("OEBPS/content.opf", opts).unwrap();
        z.write_all(opf.as_bytes()).unwrap();

        z.start_file("OEBPS/ch1.xhtml", opts).unwrap();
        z.write_all(b"<html><body><p id='s1'>Fear is the mind-killer.</p></body></html>")
            .unwrap();

        if include_smil {
            z.start_file("OEBPS/ch1.smil", opts).unwrap();
            z.write_all(
                br#"<?xml version="1.0"?><smil xmlns="http://www.w3.org/ns/SMIL" version="3.0"><body><par><text src="ch1.xhtml#s1"/><audio src="ch1.mp3" clipBegin="0s" clipEnd="12.5s"/></par></body></smil>"#,
            )
            .unwrap();
        }
        if include_audio {
            z.start_file("OEBPS/ch1.mp3", opts).unwrap();
            z.write_all(b"FAKE_MP3_PAYLOAD").unwrap();
        }
        z.finish().unwrap();
    }

    #[test]
    fn parses_validates_and_strips_audio_for_lite_epub() {
        let dir = tempdir().unwrap();

        // 1. Valid EPUB3 with SMIL + audio
        let valid_path = dir.path().join("valid.epub");
        build_test_epub(&valid_path, "3.0", true, true);
        let m = parse_epub3_media_overlays(&valid_path).unwrap();
        assert!(m.is_valid_read_along);
        assert!(m.is_epub3 && m.has_media_overlays && m.has_embedded_audio);
        assert_eq!(m.cues.len(), 1);
        assert_eq!(m.total_duration, 12.5);

        // 2. Lite EPUB strips audio cleanly
        let lite_path = dir.path().join("valid.lite.epub");
        assert!(create_audio_stripped_epub(&valid_path, &lite_path).unwrap());
        let lite_m = parse_epub3_media_overlays(&lite_path).unwrap();
        assert!(!lite_m.has_embedded_audio);
        assert!(!lite_m.is_valid_read_along);

        // 3. EPUB2 rejected
        let epub2_path = dir.path().join("epub2.epub");
        build_test_epub(&epub2_path, "2.0", false, false);
        let m2 = parse_epub3_media_overlays(&epub2_path).unwrap();
        assert!(!m2.is_valid_read_along);
        assert!(m2.validation_error.unwrap().contains("EPUB 2.0"));

        // 4. EPUB3 missing audio rejected
        let no_audio_path = dir.path().join("no_audio.epub");
        build_test_epub(&no_audio_path, "3.0", true, false);
        let m3 = parse_epub3_media_overlays(&no_audio_path).unwrap();
        assert!(!m3.is_valid_read_along);
        assert!(m3.validation_error.unwrap().contains("embedded audio"));
    }

    #[test]
    fn blocks_path_traversal_and_parses_smil_clocks() {
        assert_eq!(parse_smil_clock_value("01:02:03.500"), Some(3723.5));
        assert_eq!(parse_smil_clock_value("02:30"), Some(150.0));
        assert_eq!(parse_smil_clock_value("500ms"), Some(0.5));
        assert_eq!(parse_smil_clock_value("-5s"), None);
        assert!(resolve_epub_path("OEBPS", "../../etc/passwd").is_none());
        assert!(resolve_epub_path("OEBPS", "https://evil.com/a.mp3").is_none());
        assert_eq!(
            resolve_epub_path("OEBPS/smil", "../text/ch1.xhtml#p1"),
            Some(("OEBPS/text/ch1.xhtml".to_string(), Some("p1".to_string())))
        );
    }
}
