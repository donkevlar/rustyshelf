use crate::state::{AdminUser, ApiError, AppState, AuthUser};
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::Json;
use chrono::Utc;
use rustyshelf_core::validation::{normalize_asin, sanitize_description};
use rustyshelf_core::AppError;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sqlx::Row;
use std::time::Duration;
use url::Url;

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct BookSearchResult {
    pub title: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub subtitle: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub author: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub narrator: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub publisher: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub published_year: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cover: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub isbn: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub asin: Option<String>,
    #[serde(default)]
    pub genres: Vec<String>,
    #[serde(default)]
    pub series: Vec<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub language: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub duration: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub abridged: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub explicit: Option<bool>,
}

#[derive(Deserialize, Default)]
pub struct SearchBooksQuery {
    pub provider: Option<String>,
    pub title: Option<String>,
    pub author: Option<String>,
    pub isbn: Option<String>,
    pub asin: Option<String>,
    pub fallback_title_only: Option<String>,
}

fn http_client() -> Result<reqwest::Client, AppError> {
    reqwest::Client::builder()
        .timeout(Duration::from_secs(12))
        .user_agent("RustyShelf/0.1")
        .build()
        .map_err(|e| AppError::Internal(e.to_string()))
}

fn audible_tld(provider: &str) -> &str {
    match provider.to_ascii_lowercase().as_str() {
        "audible.uk" => "co.uk",
        "audible.ca" => "ca",
        "audible.au" => "com.au",
        "audible.de" => "de",
        "audible.fr" => "fr",
        "audible.it" => "it",
        "audible.es" => "es",
        "audible.in" => "in",
        "audible.jp" => "co.jp",
        _ => "com",
    }
}

pub async fn search_provider_books(
    state: &AppState,
    provider: &str,
    title: &str,
    author: &str,
    isbn: &str,
    asin: &str,
) -> Result<Vec<BookSearchResult>, AppError> {
    let client = http_client()?;
    let prov = provider.trim().to_ascii_lowercase();

    if prov.starts_with("custom-") {
        return search_custom_provider(state, &client, &prov, title, author).await;
    }

    if prov.starts_with("audible") {
        let tld = audible_tld(&prov);
        return search_audible(&client, tld, title, author, asin).await;
    }

    match prov.as_str() {
        "google" => search_google_books(&client, title, author, isbn).await,
        "openlibrary" => search_openlibrary(&client, title, author, isbn).await,
        "itunes" => search_itunes_audiobooks(&client, title, author).await,
        _ => search_audible(&client, "com", title, author, asin).await,
    }
}

async fn search_audible(
    client: &reqwest::Client,
    tld: &str,
    title: &str,
    author: &str,
    asin: &str,
) -> Result<Vec<BookSearchResult>, AppError> {
    let mut url = if let Some(clean_asin) = normalize_asin(asin) {
        Url::parse(&format!(
            "https://api.audible.{tld}/1.0/catalog/products/{clean_asin}"
        ))
        .map_err(|e| AppError::Internal(e.to_string()))?
    } else {
        Url::parse(&format!("https://api.audible.{tld}/1.0/catalog/products"))
            .map_err(|e| AppError::Internal(e.to_string()))?
    };

    {
        let mut qp = url.query_pairs_mut();
        qp.append_pair(
            "response_groups",
            "contributors,product_desc,product_extended_attrs,media,series,category_ladders,rating",
        );
        if normalize_asin(asin).is_none() {
            qp.append_pair("num_results", "10");
            qp.append_pair("products_sort_by", "Relevance");
            if !title.trim().is_empty() {
                qp.append_pair("title", title.trim());
            }
            if !author.trim().is_empty() {
                qp.append_pair("author", author.trim());
            }
        }
    }

    let resp = client
        .get(url)
        .send()
        .await
        .map_err(|e| AppError::Internal(format!("Audible search failed: {e}")))?;
    if !resp.status().is_success() {
        return Ok(Vec::new());
    }
    let body: Value = resp.json().await.unwrap_or_else(|_| json!({}));

    let products: Vec<&Value> = if let Some(arr) = body.get("products").and_then(|v| v.as_array()) {
        arr.iter().collect()
    } else if let Some(p) = body.get("product") {
        vec![p]
    } else {
        Vec::new()
    };

    let mut out = Vec::new();
    for p in products {
        let Some(p_title) = p.get("title").and_then(|v| v.as_str()) else {
            continue;
        };
        let authors: Vec<&str> = p
            .get("authors")
            .and_then(|v| v.as_array())
            .map(|a| {
                a.iter()
                    .filter_map(|x| x.get("name").and_then(|n| n.as_str()))
                    .collect()
            })
            .unwrap_or_default();
        let narrators: Vec<&str> = p
            .get("narrators")
            .and_then(|v| v.as_array())
            .map(|a| {
                a.iter()
                    .filter_map(|x| x.get("name").and_then(|n| n.as_str()))
                    .collect()
            })
            .unwrap_or_default();
        let cover = p
            .pointer("/product_images/1024")
            .or_else(|| p.pointer("/product_images/500"))
            .and_then(|v| v.as_str())
            .map(str::to_string);
        let release_year = p
            .get("release_date")
            .and_then(|v| v.as_str())
            .and_then(|d| d.split('-').next())
            .map(str::to_string);
        let series: Vec<Value> = p
            .get("series")
            .and_then(|v| v.as_array())
            .map(|arr| {
                arr.iter()
                    .filter_map(|s| {
                        let name = s.get("title").and_then(|v| v.as_str())?;
                        Some(json!({
                            "series": name,
                            "sequence": s.get("sequence").and_then(|v| v.as_str()).unwrap_or("")
                        }))
                    })
                    .collect()
            })
            .unwrap_or_default();
        let genres: Vec<String> = p
            .get("category_ladders")
            .and_then(|v| v.as_array())
            .map(|ladders| {
                let mut g = Vec::new();
                for l in ladders {
                    if let Some(steps) = l.get("ladder").and_then(|v| v.as_array()) {
                        for step in steps {
                            if let Some(name) = step.get("name").and_then(|v| v.as_str()) {
                                if !g.iter().any(|x: &String| x.eq_ignore_ascii_case(name)) {
                                    g.push(name.to_string());
                                }
                            }
                        }
                    }
                }
                g
            })
            .unwrap_or_default();

        out.push(BookSearchResult {
            title: p_title.to_string(),
            subtitle: p
                .get("subtitle")
                .and_then(|v| v.as_str())
                .map(str::to_string),
            author: if authors.is_empty() {
                None
            } else {
                Some(authors.join(", "))
            },
            narrator: if narrators.is_empty() {
                None
            } else {
                Some(narrators.join(", "))
            },
            publisher: p
                .get("publisher_name")
                .and_then(|v| v.as_str())
                .map(str::to_string),
            published_year: release_year,
            description: p
                .get("publisher_summary")
                .and_then(|v| v.as_str())
                .map(str::to_string),
            cover,
            isbn: p.get("isbn").and_then(|v| v.as_str()).map(str::to_string),
            asin: p.get("asin").and_then(|v| v.as_str()).map(str::to_string),
            genres,
            series,
            language: p
                .get("language")
                .and_then(|v| v.as_str())
                .map(str::to_string),
            duration: p.get("runtime_length_min").and_then(|v| v.as_f64()),
            abridged: p
                .get("format_type")
                .and_then(|v| v.as_str())
                .map(|f| f.eq_ignore_ascii_case("abridged")),
            explicit: p.get("is_adult_product").and_then(|v| v.as_bool()),
        });
    }
    Ok(out)
}

async fn search_google_books(
    client: &reqwest::Client,
    title: &str,
    author: &str,
    isbn: &str,
) -> Result<Vec<BookSearchResult>, AppError> {
    let q = if !isbn.trim().is_empty() {
        format!("isbn:{}", isbn.trim())
    } else if !author.trim().is_empty() && !title.trim().is_empty() {
        format!("intitle:{}+inauthor:{}", title.trim(), author.trim())
    } else {
        title.trim().to_string()
    };
    if q.is_empty() {
        return Ok(Vec::new());
    }
    let mut url = Url::parse("https://www.googleapis.com/books/v1/volumes")
        .map_err(|e| AppError::Internal(e.to_string()))?;
    url.query_pairs_mut()
        .append_pair("q", &q)
        .append_pair("maxResults", "10");

    let resp = client
        .get(url)
        .send()
        .await
        .map_err(|e| AppError::Internal(format!("Google Books search failed: {e}")))?;
    if !resp.status().is_success() {
        return Ok(Vec::new());
    }
    let body: Value = resp.json().await.unwrap_or_else(|_| json!({}));
    let Some(items) = body.get("items").and_then(|v| v.as_array()) else {
        return Ok(Vec::new());
    };

    let mut out = Vec::new();
    for item in items {
        let Some(vi) = item.get("volumeInfo") else {
            continue;
        };
        let Some(t) = vi.get("title").and_then(|v| v.as_str()) else {
            continue;
        };
        let authors: Vec<&str> = vi
            .get("authors")
            .and_then(|v| v.as_array())
            .map(|a| a.iter().filter_map(|x| x.as_str()).collect())
            .unwrap_or_default();
        let cover = vi
            .pointer("/imageLinks/thumbnail")
            .or_else(|| vi.pointer("/imageLinks/smallThumbnail"))
            .and_then(|v| v.as_str())
            .map(|s| s.replace("http://", "https://"));
        let isbn_val = vi
            .get("industryIdentifiers")
            .and_then(|v| v.as_array())
            .and_then(|arr| {
                arr.iter()
                    .find(|x| x.get("type").and_then(|t| t.as_str()) == Some("ISBN_13"))
                    .or_else(|| arr.first())
                    .and_then(|x| x.get("identifier").and_then(|i| i.as_str()))
            })
            .map(str::to_string);
        let genres: Vec<String> = vi
            .get("categories")
            .and_then(|v| v.as_array())
            .map(|a| {
                a.iter()
                    .filter_map(|x| x.as_str().map(str::to_string))
                    .collect()
            })
            .unwrap_or_default();

        out.push(BookSearchResult {
            title: t.to_string(),
            subtitle: vi
                .get("subtitle")
                .and_then(|v| v.as_str())
                .map(str::to_string),
            author: if authors.is_empty() {
                None
            } else {
                Some(authors.join(", "))
            },
            publisher: vi
                .get("publisher")
                .and_then(|v| v.as_str())
                .map(str::to_string),
            published_year: vi
                .get("publishedDate")
                .and_then(|v| v.as_str())
                .and_then(|d| d.split('-').next())
                .map(str::to_string),
            description: vi
                .get("description")
                .and_then(|v| v.as_str())
                .map(str::to_string),
            cover,
            isbn: isbn_val,
            genres,
            language: vi
                .get("language")
                .and_then(|v| v.as_str())
                .map(str::to_string),
            ..Default::default()
        });
    }
    Ok(out)
}

async fn search_openlibrary(
    client: &reqwest::Client,
    title: &str,
    author: &str,
    isbn: &str,
) -> Result<Vec<BookSearchResult>, AppError> {
    let mut url = Url::parse("https://openlibrary.org/search.json")
        .map_err(|e| AppError::Internal(e.to_string()))?;
    {
        let mut qp = url.query_pairs_mut();
        qp.append_pair("limit", "10");
        if !isbn.trim().is_empty() {
            qp.append_pair("isbn", isbn.trim());
        } else {
            if !title.trim().is_empty() {
                qp.append_pair("title", title.trim());
            }
            if !author.trim().is_empty() {
                qp.append_pair("author", author.trim());
            }
        }
    }
    let resp = client
        .get(url)
        .send()
        .await
        .map_err(|e| AppError::Internal(format!("OpenLibrary search failed: {e}")))?;
    if !resp.status().is_success() {
        return Ok(Vec::new());
    }
    let body: Value = resp.json().await.unwrap_or_else(|_| json!({}));
    let Some(docs) = body.get("docs").and_then(|v| v.as_array()) else {
        return Ok(Vec::new());
    };
    let mut out = Vec::new();
    for doc in docs {
        let Some(t) = doc.get("title").and_then(|v| v.as_str()) else {
            continue;
        };
        let authors: Vec<&str> = doc
            .get("author_name")
            .and_then(|v| v.as_array())
            .map(|a| a.iter().filter_map(|x| x.as_str()).collect())
            .unwrap_or_default();
        let cover = doc
            .get("cover_i")
            .and_then(|v| v.as_i64())
            .map(|id| format!("https://covers.openlibrary.org/b/id/{id}-L.jpg"));
        let isbn_val = doc
            .get("isbn")
            .and_then(|v| v.as_array())
            .and_then(|a| a.first())
            .and_then(|v| v.as_str())
            .map(str::to_string);
        out.push(BookSearchResult {
            title: t.to_string(),
            author: if authors.is_empty() {
                None
            } else {
                Some(authors.join(", "))
            },
            publisher: doc
                .get("publisher")
                .and_then(|v| v.as_array())
                .and_then(|a| a.first())
                .and_then(|v| v.as_str())
                .map(str::to_string),
            published_year: doc
                .get("first_publish_year")
                .and_then(|v| v.as_i64())
                .map(|y| y.to_string()),
            cover,
            isbn: isbn_val,
            ..Default::default()
        });
    }
    Ok(out)
}

async fn search_itunes_audiobooks(
    client: &reqwest::Client,
    title: &str,
    author: &str,
) -> Result<Vec<BookSearchResult>, AppError> {
    let term = format!("{} {}", title.trim(), author.trim())
        .trim()
        .to_string();
    if term.is_empty() {
        return Ok(Vec::new());
    }
    let mut url = Url::parse("https://itunes.apple.com/search")
        .map_err(|e| AppError::Internal(e.to_string()))?;
    url.query_pairs_mut()
        .append_pair("media", "audiobook")
        .append_pair("limit", "10")
        .append_pair("term", &term);

    let resp = client
        .get(url)
        .send()
        .await
        .map_err(|e| AppError::Internal(format!("iTunes search failed: {e}")))?;
    if !resp.status().is_success() {
        return Ok(Vec::new());
    }
    let body: Value = resp.json().await.unwrap_or_else(|_| json!({}));
    let Some(results) = body.get("results").and_then(|v| v.as_array()) else {
        return Ok(Vec::new());
    };
    let mut out = Vec::new();
    for r in results {
        let Some(t) = r.get("collectionName").and_then(|v| v.as_str()) else {
            continue;
        };
        let cover = r
            .get("artworkUrl100")
            .and_then(|v| v.as_str())
            .map(|u| u.replace("100x100bb", "600x600bb"));
        let genres = r
            .get("primaryGenreName")
            .and_then(|v| v.as_str())
            .map(|g| vec![g.to_string()])
            .unwrap_or_default();
        out.push(BookSearchResult {
            title: t.to_string(),
            author: r
                .get("artistName")
                .and_then(|v| v.as_str())
                .map(str::to_string),
            description: r
                .get("description")
                .and_then(|v| v.as_str())
                .map(str::to_string),
            published_year: r
                .get("releaseDate")
                .and_then(|v| v.as_str())
                .and_then(|d| d.split('-').next())
                .map(str::to_string),
            cover,
            genres,
            ..Default::default()
        });
    }
    Ok(out)
}

async fn search_custom_provider(
    state: &AppState,
    client: &reqwest::Client,
    slug: &str,
    title: &str,
    author: &str,
) -> Result<Vec<BookSearchResult>, AppError> {
    let row = sqlx::query(
        "SELECT url, authHeaderValue FROM customMetadataProviders WHERE LOWER(slug) = LOWER(?) LIMIT 1",
    )
    .bind(slug)
    .fetch_optional(state.db.read_pool())
    .await
    .map_err(|e| AppError::Database(e.to_string()))?;

    let Some(row) = row else {
        return Ok(Vec::new());
    };
    let base_url: String = row.try_get("url").unwrap_or_default();
    let auth_header: Option<String> = row.try_get("authHeaderValue").ok().flatten();
    let mut url = Url::parse(&format!("{}/search", base_url.trim_end_matches('/')))
        .map_err(|_| AppError::BadRequest("Invalid custom provider URL".to_string()))?;
    url.query_pairs_mut().append_pair("query", title.trim());
    if !author.trim().is_empty() {
        url.query_pairs_mut().append_pair("author", author.trim());
    }

    let mut req = client.get(url);
    if let Some(auth) = auth_header.filter(|s| !s.trim().is_empty()) {
        req = req.header("Authorization", auth);
    }
    let resp = req
        .send()
        .await
        .map_err(|e| AppError::Internal(format!("Custom provider search failed: {e}")))?;
    if !resp.status().is_success() {
        return Ok(Vec::new());
    }
    let body: Value = resp.json().await.unwrap_or_else(|_| json!({}));
    let matches = body
        .get("matches")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();

    let mut out = Vec::new();
    for m in matches {
        if let Ok(parsed) = serde_json::from_value::<BookSearchResult>(m) {
            out.push(parsed);
        }
    }
    Ok(out)
}

/// `GET /api/search/books` — Search external or custom metadata providers for books.
pub async fn search_books_endpoint(
    State(state): State<AppState>,
    AuthUser(_): AuthUser,
    Query(query): Query<SearchBooksQuery>,
) -> Result<Json<Value>, ApiError> {
    let provider = query.provider.as_deref().unwrap_or("audible");
    let title = query.title.as_deref().unwrap_or("");
    let author = query.author.as_deref().unwrap_or("");
    let isbn = query.isbn.as_deref().unwrap_or("");
    let asin = query.asin.as_deref().unwrap_or("");

    let mut results = search_provider_books(&state, provider, title, author, isbn, asin).await?;
    if results.is_empty()
        && query.fallback_title_only.as_deref() == Some("1")
        && !title.is_empty()
        && !author.is_empty()
    {
        results = search_provider_books(&state, provider, title, "", "", "").await?;
    }
    Ok(Json(json!(results)))
}

/// `GET /api/search/covers` — Search cover URLs from metadata providers.
pub async fn search_covers_endpoint(
    State(state): State<AppState>,
    AuthUser(_): AuthUser,
    Query(query): Query<SearchBooksQuery>,
) -> Result<Json<Value>, ApiError> {
    let provider = query.provider.as_deref().unwrap_or("audible");
    let title = query.title.as_deref().unwrap_or("");
    let author = query.author.as_deref().unwrap_or("");
    let results = search_provider_books(&state, provider, title, author, "", "").await?;
    let covers: Vec<String> = results.into_iter().filter_map(|r| r.cover).collect();
    Ok(Json(json!({ "results": covers })))
}

#[derive(Deserialize, Default)]
pub struct SearchAuthorsQuery {
    pub q: Option<String>,
}

/// `GET /api/search/authors` — Search authors via Audnexus.
pub async fn search_authors_endpoint(
    AuthUser(_): AuthUser,
    Query(query): Query<SearchAuthorsQuery>,
) -> Result<Json<Value>, ApiError> {
    let q = query.q.as_deref().unwrap_or("").trim();
    if q.is_empty() {
        return Ok(Json(json!([])));
    }
    let client = http_client()?;
    let mut url = Url::parse("https://api.audnex.us/authors")
        .map_err(|e| ApiError(AppError::Internal(e.to_string())))?;
    url.query_pairs_mut().append_pair("name", q);
    let resp = client.get(url).send().await.map_err(|e| {
        ApiError(AppError::Internal(format!(
            "Audnexus author search failed: {e}"
        )))
    })?;
    if !resp.status().is_success() {
        return Ok(Json(json!([])));
    }
    let val: Value = resp.json().await.unwrap_or_else(|_| json!([]));
    Ok(Json(val))
}

#[derive(Deserialize, Default)]
pub struct SearchPodcastsQuery {
    pub term: Option<String>,
}

/// `GET /api/search/podcasts` — Search podcasts via iTunes Podcast Search API.
pub async fn search_podcasts_endpoint(
    AuthUser(_): AuthUser,
    Query(query): Query<SearchPodcastsQuery>,
) -> Result<Json<Value>, ApiError> {
    let term = query.term.as_deref().unwrap_or("").trim();
    if term.is_empty() {
        return Ok(Json(json!([])));
    }
    let client = http_client()?;
    let mut url = Url::parse("https://itunes.apple.com/search")
        .map_err(|e| ApiError(AppError::Internal(e.to_string())))?;
    url.query_pairs_mut()
        .append_pair("media", "podcast")
        .append_pair("term", term)
        .append_pair("limit", "15");
    let resp = client.get(url).send().await.map_err(|e| {
        ApiError(AppError::Internal(format!(
            "iTunes podcast search failed: {e}"
        )))
    })?;
    if !resp.status().is_success() {
        return Ok(Json(json!([])));
    }
    let body: Value = resp.json().await.unwrap_or_else(|_| json!({}));
    let results: Vec<Value> = body
        .get("results")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .map(|r| {
                    json!({
                        "id": r.get("collectionId").cloned().unwrap_or(json!(0)),
                        "artistId": r.get("artistId").cloned().unwrap_or(json!(0)),
                        "title": r.get("collectionName").cloned().unwrap_or(json!("")),
                        "artistName": r.get("artistName").cloned().unwrap_or(json!("")),
                        "description": "",
                        "descriptionPlain": "",
                        "releaseDate": r.get("releaseDate").cloned().unwrap_or(json!("")),
                        "genres": r.get("genres").cloned().unwrap_or(json!([])),
                        "cover": r.get("artworkUrl600").or_else(|| r.get("artworkUrl100")).cloned().unwrap_or(json!("")),
                        "trackCount": r.get("trackCount").cloned().unwrap_or(json!(0)),
                        "feedUrl": r.get("feedUrl").cloned().unwrap_or(json!("")),
                        "pageUrl": r.get("collectionViewUrl").cloned().unwrap_or(json!("")),
                        "explicit": r.get("collectionExplicitness").and_then(|v| v.as_str()) == Some("explicit"),
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    Ok(Json(json!(results)))
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct MatchItemPayload {
    pub provider: Option<String>,
    pub title: Option<String>,
    pub author: Option<String>,
    pub isbn: Option<String>,
    pub asin: Option<String>,
    #[serde(default)]
    pub override_defaults: bool,
    #[serde(default)]
    pub override_cover: bool,
}

/// `POST /api/items/{id}/match` — Quick-match a book library item against a metadata provider.
pub async fn match_item_endpoint(
    State(state): State<AppState>,
    AdminUser(_): AdminUser,
    Path(id): Path<String>,
    Json(payload): Json<MatchItemPayload>,
) -> Result<Json<Value>, ApiError> {
    let row = sqlx::query(
        r#"SELECT li.mediaId, li.title, li.authorNamesFirstLast, b.isbn, b.asin, b.coverPath
           FROM libraryItems li
           JOIN books b ON b.id = li.mediaId
           WHERE li.id = ? AND li.mediaType = 'book'"#,
    )
    .bind(&id)
    .fetch_optional(state.db.read_pool())
    .await
    .map_err(|e| ApiError(AppError::Database(e.to_string())))?
    .ok_or_else(|| {
        ApiError(AppError::NotFound(
            "Book library item not found".to_string(),
        ))
    })?;

    let book_id: String = row.try_get("mediaId").unwrap_or_default();
    let existing_title: String = row.try_get("title").unwrap_or_default();
    let existing_author: String = row.try_get("authorNamesFirstLast").unwrap_or_default();
    let existing_isbn: String = row
        .try_get::<Option<String>, _>("isbn")
        .ok()
        .flatten()
        .unwrap_or_default();
    let existing_asin: String = row
        .try_get::<Option<String>, _>("asin")
        .ok()
        .flatten()
        .unwrap_or_default();
    let existing_cover: Option<String> = row.try_get("coverPath").ok().flatten();

    let provider = payload.provider.as_deref().unwrap_or("audible");
    let q_title = payload.title.as_deref().unwrap_or(&existing_title);
    let q_author = payload.author.as_deref().unwrap_or(&existing_author);
    let q_isbn = payload.isbn.as_deref().unwrap_or(&existing_isbn);
    let q_asin = payload.asin.as_deref().unwrap_or(&existing_asin);

    let results =
        search_provider_books(&state, provider, q_title, q_author, q_isbn, q_asin).await?;
    let Some(best) = results.into_iter().next() else {
        return Ok(Json(json!({
            "updated": false,
            "warning": "No match found",
        })));
    };

    let clean_desc = sanitize_description(best.description.as_deref());
    let mut new_cover_path = existing_cover.clone();
    if let Some(cover_url) = best.cover.as_deref() {
        let should_dl = payload.override_cover
            || existing_cover
                .as_deref()
                .map(|s| s.is_empty())
                .unwrap_or(true);
        if should_dl {
            if let Ok(client) = http_client() {
                if let Ok(resp) = client.get(cover_url).send().await {
                    if resp.status().is_success() {
                        if let Ok(bytes) = resp.bytes().await {
                            if bytes.len() <= 10 * 1024 * 1024 {
                                let cover_dir = state.config.metadata_path.join("items").join(&id);
                                if std::fs::create_dir_all(&cover_dir).is_ok() {
                                    let dest = cover_dir.join("cover.jpg");
                                    if std::fs::write(&dest, &bytes).is_ok() {
                                        new_cover_path = Some(dest.to_string_lossy().to_string());
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    let now = Utc::now().to_rfc3339();
    let genres_json = serde_json::to_string(&best.genres).unwrap_or_else(|_| "[]".into());
    let narrators_vec: Vec<String> = best
        .narrator
        .as_deref()
        .map(|s| {
            s.split(',')
                .map(|p| p.trim().to_string())
                .filter(|p| !p.is_empty())
                .collect()
        })
        .unwrap_or_default();
    let narrators_json = serde_json::to_string(&narrators_vec).unwrap_or_else(|_| "[]".into());

    if payload.override_defaults {
        sqlx::query(
            r#"UPDATE books
               SET title = ?, subtitle = ?, publisher = ?, publishedYear = ?, description = ?,
                   isbn = ?, asin = ?, language = ?, genres = ?, narrators = ?, coverPath = ?, updatedAt = ?
               WHERE id = ?"#,
        )
        .bind(&best.title)
        .bind(&best.subtitle)
        .bind(&best.publisher)
        .bind(&best.published_year)
        .bind(&clean_desc)
        .bind(&best.isbn)
        .bind(&best.asin)
        .bind(&best.language)
        .bind(&genres_json)
        .bind(&narrators_json)
        .bind(&new_cover_path)
        .bind(&now)
        .bind(&book_id)
        .execute(state.db.write_pool())
        .await
        .map_err(|e| ApiError(AppError::Database(e.to_string())))?;
    } else {
        sqlx::query(
            r#"UPDATE books
               SET subtitle = COALESCE(NULLIF(subtitle, ''), ?),
                   publisher = COALESCE(NULLIF(publisher, ''), ?),
                   publishedYear = COALESCE(NULLIF(publishedYear, ''), ?),
                   description = COALESCE(NULLIF(description, ''), ?),
                   isbn = COALESCE(NULLIF(isbn, ''), ?),
                   asin = COALESCE(NULLIF(asin, ''), ?),
                   language = COALESCE(NULLIF(language, ''), ?),
                   coverPath = COALESCE(NULLIF(coverPath, ''), ?),
                   updatedAt = ?
               WHERE id = ?"#,
        )
        .bind(&best.subtitle)
        .bind(&best.publisher)
        .bind(&best.published_year)
        .bind(&clean_desc)
        .bind(&best.isbn)
        .bind(&best.asin)
        .bind(&best.language)
        .bind(&new_cover_path)
        .bind(&now)
        .bind(&book_id)
        .execute(state.db.write_pool())
        .await
        .map_err(|e| ApiError(AppError::Database(e.to_string())))?;
    }

    sqlx::query("UPDATE libraryItems SET updatedAt = ? WHERE id = ?")
        .bind(&now)
        .bind(&id)
        .execute(state.db.write_pool())
        .await
        .map_err(|e| ApiError(AppError::Database(e.to_string())))?;

    let updated_item = state
        .db
        .get_item_expanded_by_id(&id)
        .await?
        .unwrap_or_else(|| json!({}));
    state.socket.emitter("item_updated", &updated_item);

    Ok(Json(json!({
        "updated": true,
        "warning": null,
        "libraryItem": updated_item,
    })))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateCustomProviderPayload {
    pub name: String,
    #[serde(default = "default_media_type")]
    pub media_type: String,
    pub url: String,
    pub auth_header_value: Option<String>,
}

fn default_media_type() -> String {
    "book".to_string()
}

/// `GET /api/custom-metadata-providers` — List configured custom metadata providers.
pub async fn list_custom_providers(
    State(state): State<AppState>,
    AuthUser(_): AuthUser,
) -> Result<Json<Value>, ApiError> {
    let rows = sqlx::query(
        "SELECT id, name, mediaType, url, authHeaderValue, slug, createdAt, updatedAt FROM customMetadataProviders ORDER BY name ASC",
    )
    .fetch_all(state.db.read_pool())
    .await
    .map_err(|e| ApiError(AppError::Database(e.to_string())))?;

    let providers: Vec<Value> = rows
        .into_iter()
        .map(|r| {
            json!({
                "id": r.try_get::<String, _>("id").unwrap_or_default(),
                "name": r.try_get::<String, _>("name").unwrap_or_default(),
                "mediaType": r.try_get::<String, _>("mediaType").unwrap_or_else(|_| "book".into()),
                "url": r.try_get::<String, _>("url").unwrap_or_default(),
                "authHeaderValue": r.try_get::<Option<String>, _>("authHeaderValue").ok().flatten(),
                "slug": r.try_get::<String, _>("slug").unwrap_or_default(),
                "createdAt": r.try_get::<Option<String>, _>("createdAt").ok().flatten(),
                "updatedAt": r.try_get::<Option<String>, _>("updatedAt").ok().flatten(),
            })
        })
        .collect();
    Ok(Json(json!({ "providers": providers })))
}

/// `POST /api/custom-metadata-providers` — Create a custom metadata provider (admin).
pub async fn create_custom_provider(
    State(state): State<AppState>,
    AdminUser(_): AdminUser,
    Json(payload): Json<CreateCustomProviderPayload>,
) -> Result<Json<Value>, ApiError> {
    let name = payload.name.trim();
    if name.is_empty() {
        return Err(ApiError(AppError::BadRequest(
            "Provider name is required".to_string(),
        )));
    }
    let parsed_url = Url::parse(payload.url.trim())
        .map_err(|_| ApiError(AppError::BadRequest("Invalid provider URL".to_string())))?;
    if !matches!(parsed_url.scheme(), "http" | "https") {
        return Err(ApiError(AppError::BadRequest(
            "Provider URL must use http or https".to_string(),
        )));
    }

    let id = uuid::Uuid::new_v4().to_string();
    let slug_base: String = name
        .to_ascii_lowercase()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect();
    let slug = format!("custom-{}", slug_base.trim_matches('-'));
    let now = Utc::now().to_rfc3339();

    sqlx::query(
        r#"INSERT INTO customMetadataProviders (id, name, mediaType, url, authHeaderValue, slug, createdAt, updatedAt)
           VALUES (?, ?, ?, ?, ?, ?, ?, ?)"#,
    )
    .bind(&id)
    .bind(name)
    .bind(&payload.media_type)
    .bind(parsed_url.as_str())
    .bind(&payload.auth_header_value)
    .bind(&slug)
    .bind(&now)
    .bind(&now)
    .execute(state.db.write_pool())
    .await
    .map_err(|e| ApiError(AppError::Database(e.to_string())))?;

    Ok(Json(json!({
        "provider": {
            "id": id,
            "name": name,
            "mediaType": payload.media_type,
            "url": parsed_url.as_str(),
            "authHeaderValue": payload.auth_header_value,
            "slug": slug,
            "createdAt": now,
            "updatedAt": now,
        }
    })))
}

/// `DELETE /api/custom-metadata-providers/{id}` — Delete a custom metadata provider (admin).
pub async fn delete_custom_provider(
    State(state): State<AppState>,
    AdminUser(_): AdminUser,
    Path(id): Path<String>,
) -> Result<StatusCode, ApiError> {
    let res = sqlx::query("DELETE FROM customMetadataProviders WHERE id = ?")
        .bind(&id)
        .execute(state.db.write_pool())
        .await
        .map_err(|e| ApiError(AppError::Database(e.to_string())))?;
    if res.rows_affected() == 0 {
        return Err(ApiError(AppError::NotFound(
            "Custom metadata provider not found".to_string(),
        )));
    }
    Ok(StatusCode::OK)
}
