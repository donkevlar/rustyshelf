use chrono::Utc;
use rustyshelf_core::validation::normalize_asin;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashMap;
use std::time::Duration;
use tracing::warn;

pub const AUDIBLE_CACHE_TTL_MS: i64 = 7 * 24 * 60 * 60 * 1000;
const BATCH_SIZE: usize = 50;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AudibleRating {
    pub asin: String,
    pub region: String,
    pub average_rating: f64,
    pub num_ratings: u64,
    pub num_reviews: u64,
    pub performance_rating: Option<f64>,
    pub story_rating: Option<f64>,
    pub audible_url: String,
    pub fetched_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AudibleReview {
    pub author: String,
    pub title: Option<String>,
    pub body: String,
    pub overall_rating: Option<f64>,
    pub submission_date: Option<String>,
    pub helpful_count: u64,
}

pub fn resolve_region_tld(provider: Option<&str>) -> (&'static str, &'static str) {
    let reg = provider.unwrap_or("us").trim().to_ascii_lowercase();
    let code = reg.strip_prefix("audible.").unwrap_or(reg.as_str());
    match code {
        "ca" => ("ca", ".ca"),
        "uk" => ("uk", ".co.uk"),
        "au" => ("au", ".com.au"),
        "fr" => ("fr", ".fr"),
        "de" => ("de", ".de"),
        "jp" => ("jp", ".co.jp"),
        "it" => ("it", ".it"),
        "in" => ("in", ".in"),
        "es" => ("es", ".es"),
        _ => ("us", ".com"),
    }
}

/// Decode HTML entities and strip HTML tags from Audible customer reviews into safe plain text.
pub fn decode_review_text(raw: &str) -> String {
    let decoded = raw
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&#39;", "'")
        .replace("&amp;", "&");
    let with_newlines = decoded
        .replace("<br>", "\n")
        .replace("<br/>", "\n")
        .replace("<br />", "\n");
    let mut out = String::with_capacity(with_newlines.len());
    let mut in_tag = false;
    for ch in with_newlines.chars() {
        match ch {
            '<' => in_tag = true,
            '>' => in_tag = false,
            _ if !in_tag => out.push(ch),
            _ => {}
        }
    }
    out.trim().to_string()
}

pub fn parse_product_rating(product: &Value, region: &str, tld: &str) -> Option<AudibleRating> {
    let rating = product.get("rating")?;
    let overall = rating.get("overall_distribution")?;
    let avg = overall.get("average_rating")?.as_f64()?;
    let num_ratings = overall.get("num_ratings")?.as_u64()?;
    if avg <= 0.0 || num_ratings == 0 {
        return None;
    }
    let asin = product
        .get("asin")
        .and_then(|v| v.as_str())
        .and_then(normalize_asin)?;

    let perf = rating
        .get("performance_distribution")
        .and_then(|d| d.get("average_rating"))
        .and_then(|v| v.as_f64())
        .filter(|&v| v > 0.0)
        .map(|v| (v * 100.0).round() / 100.0);
    let story = rating
        .get("story_distribution")
        .and_then(|d| d.get("average_rating"))
        .and_then(|v| v.as_f64())
        .filter(|&v| v > 0.0)
        .map(|v| (v * 100.0).round() / 100.0);

    Some(AudibleRating {
        audible_url: format!("https://www.audible{tld}/pd/{asin}"),
        asin,
        region: region.to_string(),
        average_rating: (avg * 100.0).round() / 100.0,
        num_ratings,
        num_reviews: rating
            .get("num_reviews")
            .and_then(|v| v.as_u64())
            .unwrap_or(0),
        performance_rating: perf,
        story_rating: story,
        fetched_at: Utc::now().timestamp_millis(),
    })
}

/// Keyless 50-ASIN batch rating lookup against Audible's public catalog API.
pub async fn fetch_audible_ratings_batch(
    asins: &[String],
    provider: Option<&str>,
) -> HashMap<String, AudibleRating> {
    let mut results = HashMap::new();
    let (region, tld) = resolve_region_tld(provider);
    let unique: Vec<String> = {
        let mut seen = std::collections::HashSet::new();
        asins
            .iter()
            .filter_map(|a| normalize_asin(a))
            .filter(|a| seen.insert(a.clone()))
            .collect()
    };
    if unique.is_empty() {
        return results;
    }

    let Ok(client) = reqwest::Client::builder()
        .timeout(Duration::from_secs(10))
        .build()
    else {
        return results;
    };

    for chunk in unique.chunks(BATCH_SIZE) {
        let joined = chunk.join(",");
        let url = format!(
            "https://api.audible{tld}/1.0/catalog/products?asins={joined}&response_groups=rating"
        );
        match client.get(&url).send().await {
            Ok(resp) if resp.status().is_success() => {
                if let Ok(json) = resp.json::<Value>().await {
                    if let Some(products) = json.get("products").and_then(|v| v.as_array()) {
                        for p in products {
                            if let Some(parsed) = parse_product_rating(p, region, tld) {
                                results.insert(parsed.asin.clone(), parsed);
                            }
                        }
                    }
                }
            }
            Ok(resp) => warn!(status = %resp.status(), "Audible batch rating request failed"),
            Err(e) => warn!(error = %e, "Audible batch rating request error"),
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    results
}

/// Fetch top helpful customer reviews on demand for an ASIN.
pub async fn fetch_audible_reviews(
    asin: &str,
    provider: Option<&str>,
    limit: usize,
) -> Vec<AudibleReview> {
    let Some(norm_asin) = normalize_asin(asin) else {
        return vec![];
    };
    let (_, tld) = resolve_region_tld(provider);
    let safe_limit = limit.clamp(1, 25);
    let url = format!(
        "https://api.audible{tld}/1.0/catalog/products/{norm_asin}/reviews?num_results={safe_limit}&sort_by=MostHelpful"
    );
    let Ok(client) = reqwest::Client::builder()
        .timeout(Duration::from_secs(10))
        .build()
    else {
        return vec![];
    };

    let Ok(resp) = client.get(&url).send().await else {
        return vec![];
    };
    if !resp.status().is_success() {
        return vec![];
    }
    let Ok(data) = resp.json::<Value>().await else {
        return vec![];
    };

    data.get("customer_reviews")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|r| {
                    let body = decode_review_text(r.get("body")?.as_str()?);
                    if body.is_empty() {
                        return None;
                    }
                    Some(AudibleReview {
                        author: r
                            .get("author_name")
                            .and_then(|v| v.as_str())
                            .map(decode_review_text)
                            .filter(|s| !s.is_empty())
                            .unwrap_or_else(|| "Audible Listener".to_string()),
                        title: r
                            .get("title")
                            .and_then(|v| v.as_str())
                            .map(decode_review_text)
                            .filter(|s| !s.is_empty()),
                        body,
                        overall_rating: r
                            .get("ratings")
                            .and_then(|rt| rt.get("overall_rating"))
                            .and_then(|v| v.as_f64()),
                        submission_date: r
                            .get("submission_date")
                            .and_then(|v| v.as_str())
                            .map(String::from),
                        helpful_count: r
                            .get("review_content_scores")
                            .and_then(|s| s.get("num_helpful_votes"))
                            .and_then(|v| v.as_u64())
                            .unwrap_or(0),
                    })
                })
                .collect()
        })
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn parses_audible_rating_and_decodes_reviews_safely() {
        let payload = json!({
            "asin": "B08G9PRS1K",
            "rating": {
                "num_reviews": 48000,
                "overall_distribution": { "average_rating": 4.874, "num_ratings": 318000 },
                "performance_distribution": { "average_rating": 4.92 },
                "story_distribution": { "average_rating": 4.85 }
            }
        });
        let parsed = parse_product_rating(&payload, "us", ".com").unwrap();
        assert_eq!(parsed.average_rating, 4.87);
        assert_eq!(parsed.num_ratings, 318000);
        assert_eq!(parsed.audible_url, "https://www.audible.com/pd/B08G9PRS1K");

        let clean = decode_review_text("Great &quot;book&quot;!<br/><b>Loved it</b> &amp; more.");
        assert_eq!(clean, "Great \"book\"!\nLoved it & more.");
    }
}
