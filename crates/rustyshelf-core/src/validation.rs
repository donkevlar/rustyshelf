use serde_json::{json, Value};
use url::Url;

pub const READ_ALONG_SHELF_ID: &str = "read-along-books";

/// Sanitize user/metadata HTML descriptions (matching upstream `sanitizeHtml` behavior).
pub fn sanitize_description(raw: Option<&str>) -> Option<String> {
    let text = raw?.trim();
    if text.is_empty() {
        return None;
    }
    let cleaned = ammonia::clean(text);
    let trimmed = cleaned.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

/// Normalize and validate an Amazon/Audible 10-character alphanumeric ASIN.
pub fn normalize_asin(raw: &str) -> Option<String> {
    let cleaned: String = raw
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .map(|c| c.to_ascii_uppercase())
        .collect();
    if cleaned.len() == 10 {
        Some(cleaned)
    } else {
        None
    }
}

/// Strict same-origin callback URL validation matching `OidcAuthStrategy.isValidWebCallbackUrl`.
pub fn is_valid_web_callback_url(
    callback_url: &str,
    expected_origin: &str,
    router_base_path: &str,
) -> bool {
    let trimmed = callback_url.trim();
    if trimmed.is_empty() {
        return false;
    }

    // Reject backslash tricks, protocol-relative URLs, and encoded slashes
    let lower = trimmed.to_ascii_lowercase();
    if trimmed.starts_with("//")
        || trimmed.starts_with('\\')
        || trimmed.contains('\\')
        || lower.starts_with("/%2f")
        || lower.starts_with("/%5c")
    {
        return false;
    }

    let base_prefix = router_base_path.trim_end_matches('/');

    // Relative path
    if trimmed.starts_with('/') {
        if !base_prefix.is_empty() {
            let matches_base = trimmed == base_prefix
                || trimmed.starts_with(&format!("{base_prefix}/"))
                || trimmed.starts_with(&format!("{base_prefix}?"));
            if !matches_base {
                return false;
            }
        }
        return true;
    }

    // Absolute URL must match exact expected origin & base path
    let Ok(parsed) = Url::parse(trimmed) else {
        return false;
    };
    let Ok(expected) = Url::parse(expected_origin) else {
        return false;
    };

    if parsed.scheme() != expected.scheme()
        || parsed.host_str() != expected.host_str()
        || parsed.port_or_known_default() != expected.port_or_known_default()
    {
        return false;
    }

    if !base_prefix.is_empty() {
        let p = parsed.path();
        if p != base_prefix && !p.starts_with(&format!("{base_prefix}/")) {
            return false;
        }
    }

    true
}

/// Strict EPUB3 validation matching `Epub3Scanner.validateEpub3OverlayData`.
pub fn validate_epub3_overlay_flags(
    is_epub3: bool,
    epub_version: Option<&str>,
    has_media_overlays: bool,
    has_embedded_audio: bool,
) -> Result<(), String> {
    if !is_epub3 {
        let ver = epub_version
            .filter(|v| !v.trim().is_empty())
            .map(|v| format!("EPUB {v}"))
            .unwrap_or_else(|| "unknown EPUB version".to_string());
        return Err(format!("Not an EPUB3 file ({ver})"));
    }
    if !has_media_overlays {
        return Err(
            "Missing SMIL 3.0 media overlays (no synchronized read-along cues)".to_string(),
        );
    }
    if !has_embedded_audio {
        return Err("Missing embedded audio tracks inside the EPUB3 archive".to_string());
    }
    Ok(())
}

/// Build the default "Read-along Books" filtered home shelf (disabled by default until EPUB3 added).
pub fn create_read_along_default_shelf(enabled: bool) -> Value {
    json!({
        "id": READ_ALONG_SHELF_ID,
        "kind": "filter",
        "enabled": enabled,
        "label": "Read-along Books",
        "limit": 12,
        "filter": {
            "genres": [],
            "genresMatch": "any",
            "tags": [],
            "tagsMatch": "any",
            "authors": [],
            "authorsMatch": "any",
            "narrators": [],
            "narratorsMatch": "any",
            "series": [],
            "progress": null,
            "hasEbook": null,
            "hasEpub3": true,
            "explicit": null,
            "rulesMatch": "all",
            "rules": []
        },
        "sortBy": "addedAt",
        "sortDesc": true
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn oidc_callback_url_validation_matches_upstream_security_tests() {
        let origin = "https://books.example.com";
        assert!(is_valid_web_callback_url("/library/abc", origin, ""));
        assert!(is_valid_web_callback_url(
            "https://books.example.com/library/abc",
            origin,
            ""
        ));
        assert!(!is_valid_web_callback_url("//evil.com/path", origin, ""));
        assert!(!is_valid_web_callback_url("\\evil.com", origin, ""));
        assert!(!is_valid_web_callback_url(
            "https://evil.com/library",
            origin,
            ""
        ));
        assert!(!is_valid_web_callback_url("/%2f%2fevil.com", origin, ""));
        assert!(!is_valid_web_callback_url(
            "/other/path",
            origin,
            "/audiobookshelf"
        ));
        assert!(is_valid_web_callback_url(
            "/audiobookshelf/library/1",
            origin,
            "/audiobookshelf"
        ));
        assert!(!is_valid_web_callback_url("", origin, ""));
    }

    #[test]
    fn sanitizes_html_descriptions() {
        let cleaned = sanitize_description(Some("<p>Hello</p><script>alert(1)</script>")).unwrap();
        assert!(cleaned.contains("<p>Hello</p>"));
        assert!(!cleaned.contains("<script>"));
        assert_eq!(
            sanitize_description(Some("<script>alert(1)</script>")),
            None
        );
    }

    #[test]
    fn validates_epub3_overlay_flags() {
        assert!(validate_epub3_overlay_flags(true, Some("3.0"), true, true).is_ok());
        assert!(
            validate_epub3_overlay_flags(false, Some("2.0"), false, false)
                .unwrap_err()
                .contains("EPUB 2.0")
        );
        assert!(validate_epub3_overlay_flags(true, Some("3.0"), false, true)
            .unwrap_err()
            .contains("SMIL 3.0"));
        assert!(validate_epub3_overlay_flags(true, Some("3.0"), true, false)
            .unwrap_err()
            .contains("embedded audio"));
    }
}
