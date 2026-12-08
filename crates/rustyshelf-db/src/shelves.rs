use crate::Database;
use base64::Engine;
use rustyshelf_core::models::{compute_has_epub3, User};
use rustyshelf_core::validation::{create_read_along_default_shelf, READ_ALONG_SHELF_ID};
use rustyshelf_core::{AppError, AppResult};
use serde_json::{json, Value};
use sqlx::{QueryBuilder, Row, Sqlite};

fn parse_json(raw: Option<String>, fallback: Value) -> Value {
    raw.and_then(|s| serde_json::from_str::<Value>(&s).ok())
        .unwrap_or(fallback)
}

fn decode_filter_value(encoded: &str) -> String {
    base64::engine::general_purpose::STANDARD
        .decode(encoded)
        .ok()
        .and_then(|b| String::from_utf8(b).ok())
        .unwrap_or_else(|| encoded.to_string())
}

const VALID_LINKED_EPUB3_SQL: &str = "(COALESCE(json_valid(li.extraData), 0) = 1 AND COALESCE(json_extract(li.extraData, '$.epub3File.isEpub3'), 0) = 1 AND COALESCE(json_extract(li.extraData, '$.epub3File.hasMediaOverlays'), 0) = 1 AND COALESCE(json_extract(li.extraData, '$.epub3File.hasEmbeddedAudio'), 0) = 1)";
const VALID_EBOOK_EPUB3_SQL: &str = "(COALESCE(json_valid(b.ebookFile), 0) = 1 AND COALESCE(json_extract(b.ebookFile, '$.hasMediaOverlays'), 0) = 1 AND COALESCE(json_extract(b.ebookFile, '$.hasEmbeddedAudio'), 0) = 1)";

fn parse_ts_ms_val(raw: Option<String>) -> i64 {
    let Some(s) = raw else {
        return 0;
    };
    if let Ok(ms) = s.parse::<i64>() {
        return ms;
    }
    chrono::DateTime::parse_from_rfc3339(&s)
        .map(|dt| dt.timestamp_millis())
        .or_else(|_| {
            chrono::NaiveDateTime::parse_from_str(&s, "%Y-%m-%d %H:%M:%S")
                .map(|ndt| ndt.and_utc().timestamp_millis())
        })
        .unwrap_or(0)
}

fn row_to_minified_book(r: &sqlx::sqlite::SqliteRow) -> Value {
    let extra = parse_json(r.try_get("extraData").ok(), json!({}));
    let ebook_file_raw: Option<String> = r.try_get("ebookFile").ok().flatten();
    let ebook_file = ebook_file_raw
        .and_then(|s| serde_json::from_str::<Value>(&s).ok())
        .filter(|v| !v.is_null());
    let has_epub3 = compute_has_epub3(&extra, ebook_file.as_ref());
    let is_standalone = extra
        .get("isEpub3Standalone")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let duration: f64 = if is_standalone {
        0.0
    } else {
        r.try_get("duration").unwrap_or(0.0)
    };
    let folder_id = r
        .try_get::<Option<String>, _>("libraryFolderId")
        .ok()
        .flatten()
        .or_else(|| {
            extra
                .get("epub3FolderId")
                .and_then(|v| v.as_str())
                .map(String::from)
        })
        .unwrap_or_default();

    let narrators = parse_json(r.try_get("narrators").ok(), json!([]));
    let narrator_name = narrators
        .as_array()
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        })
        .unwrap_or_default();

    json!({
        "id": r.try_get::<String, _>("id").unwrap_or_default(),
        "ino": r.try_get::<Option<String>, _>("ino").ok().flatten().unwrap_or_default(),
        "libraryId": r.try_get::<String, _>("libraryId").unwrap_or_default(),
        "folderId": folder_id,
        "path": r.try_get::<Option<String>, _>("path").ok().flatten().unwrap_or_default(),
        "relPath": r.try_get::<Option<String>, _>("relPath").ok().flatten().unwrap_or_default(),
        "isFile": r.try_get::<i64, _>("isFile").unwrap_or(0) != 0,
        "isMissing": r.try_get::<i64, _>("isMissing").unwrap_or(0) != 0,
        "isInvalid": r.try_get::<i64, _>("isInvalid").unwrap_or(0) != 0,
        "mediaType": "book",
        "addedAt": parse_ts_ms_val(r.try_get::<Option<String>, _>("createdAt").ok().flatten()),
        "updatedAt": parse_ts_ms_val(r.try_get::<Option<String>, _>("updatedAt").ok().flatten()),
        "numFiles": r.try_get::<i64, _>("numFiles").unwrap_or(0),
        "size": r.try_get::<i64, _>("size").unwrap_or(0),
        "hasEpub3": has_epub3,
        "audibleRating": extra.get("audibleRating").cloned().unwrap_or(Value::Null),
        "serverRating": extra.get("serverRating").cloned().unwrap_or(Value::Null),
        "media": {
            "id": r.try_get::<String, _>("bookId").unwrap_or_default(),
            "metadata": {
                "title": r.try_get::<Option<String>, _>("title").ok().flatten(),
                "titleIgnorePrefix": r.try_get::<Option<String>, _>("titleIgnorePrefix").ok().flatten(),
                "subtitle": r.try_get::<Option<String>, _>("subtitle").ok().flatten(),
                "authorName": r.try_get::<Option<String>, _>("authorNamesFirstLast").ok().flatten().unwrap_or_default(),
                "authorNameLF": r.try_get::<Option<String>, _>("authorNamesLastFirst").ok().flatten().unwrap_or_default(),
                "narratorName": narrator_name,
                "genres": parse_json(r.try_get("genres").ok(), json!([])),
                "publishedYear": r.try_get::<Option<String>, _>("publishedYear").ok().flatten(),
                "publisher": r.try_get::<Option<String>, _>("publisher").ok().flatten(),
                "description": r.try_get::<Option<String>, _>("description").ok().flatten(),
                "isbn": r.try_get::<Option<String>, _>("isbn").ok().flatten(),
                "asin": r.try_get::<Option<String>, _>("asin").ok().flatten(),
                "language": r.try_get::<Option<String>, _>("language").ok().flatten(),
                "explicit": r.try_get::<i64, _>("explicit").unwrap_or(0) != 0,
                "abridged": r.try_get::<i64, _>("abridged").unwrap_or(0) != 0
            },
            "coverPath": r.try_get::<Option<String>, _>("coverPath").ok().flatten(),
            "tags": parse_json(r.try_get("tags").ok(), json!([])),
            "numTracks": r.try_get::<i64, _>("numTracks").unwrap_or(0),
            "numAudioFiles": r.try_get::<i64, _>("numTracks").unwrap_or(0),
            "numChapters": r.try_get::<i64, _>("numChapters").unwrap_or(0),
            "duration": duration,
            "size": r.try_get::<i64, _>("size").unwrap_or(0),
            "ebookFormat": ebook_file.as_ref().and_then(|e| e.get("ebookFormat")).and_then(|v| v.as_str())
        }
    })
}

const BOOK_SELECT_COLS: &str = r#"
SELECT li.id, li.ino, li.libraryId, li.libraryFolderId, li.path, li.relPath,
       li.isFile, li.size, li.isMissing, li.isInvalid, li.mediaType,
       li.extraData, li.createdAt, li.updatedAt,
       li.authorNamesFirstLast, li.authorNamesLastFirst,
       b.id AS bookId, b.title, b.titleIgnorePrefix, b.subtitle,
       b.publishedYear, b.publisher, b.description, b.isbn, b.asin,
       b.language, b.explicit, b.abridged, b.coverPath, b.duration,
       b.narrators, b.tags, b.genres, b.ebookFile,
       CASE WHEN COALESCE(json_valid(b.audioFiles), 0) = 1 THEN json_array_length(b.audioFiles) ELSE 0 END AS numTracks,
       CASE WHEN COALESCE(json_valid(b.chapters), 0) = 1 THEN json_array_length(b.chapters) ELSE 0 END AS numChapters,
       CASE WHEN COALESCE(json_valid(li.libraryFiles), 0) = 1 THEN json_array_length(li.libraryFiles) ELSE 0 END AS numFiles
FROM libraryItems li
INNER JOIN books b ON b.id = li.mediaId
"#;

fn push_rbac_predicates(qb: &mut QueryBuilder<'_, Sqlite>, user: &User) {
    if !user.can_access_explicit_content() {
        qb.push(" AND COALESCE(b.explicit, 0) = 0");
    }
    if !user.is_admin_or_up() && !user.permissions.access_all_tags {
        let selected = &user.permissions.item_tags_selected;
        if user.permissions.selected_tags_not_accessible {
            if !selected.is_empty() {
                qb.push(" AND NOT (COALESCE(json_valid(b.tags), 0) = 1 AND EXISTS (SELECT 1 FROM json_each(b.tags) jt WHERE jt.value IN (");
                let mut sep = qb.separated(", ");
                for t in selected {
                    sep.push_bind(t.clone());
                }
                qb.push(")))");
            }
        } else if selected.is_empty() {
            qb.push(" AND 1 = 0");
        } else {
            qb.push(" AND (COALESCE(json_valid(b.tags), 0) = 1 AND EXISTS (SELECT 1 FROM json_each(b.tags) jt WHERE jt.value IN (");
            let mut sep = qb.separated(", ");
            for t in selected {
                sep.push_bind(t.clone());
            }
            qb.push(")))");
        }
    }
}

fn push_rule_predicate(qb: &mut QueryBuilder<'_, Sqlite>, field: &str, op: &str, val: &str) {
    let is_neg = op == "not_contains" || op == "not_equals";
    let is_eq = op == "equals" || op == "not_equals";
    let pattern = if is_eq {
        val.to_string()
    } else {
        format!("%{val}%")
    };

    match field {
        "genre" | "tag" | "narrator" => {
            let col = match field {
                "genre" => "b.genres",
                "tag" => "b.tags",
                _ => "b.narrators",
            };
            if is_neg {
                qb.push(format!(
                    "NOT (COALESCE(json_valid({col}), 0) = 1 AND EXISTS (SELECT 1 FROM json_each({col}) j WHERE "
                ));
            } else {
                qb.push(format!(
                    "(COALESCE(json_valid({col}), 0) = 1 AND EXISTS (SELECT 1 FROM json_each({col}) j WHERE "
                ));
            }
            if is_eq {
                qb.push("LOWER(TRIM(j.value)) = LOWER(");
            } else {
                qb.push("LOWER(j.value) LIKE LOWER(");
            }
            qb.push_bind(pattern);
            qb.push(")))");
        }
        "title" | "author" | "publisher" | "language" => {
            let col = match field {
                "title" => "COALESCE(b.title, '')",
                "author" => "COALESCE(li.authorNamesFirstLast, '')",
                "publisher" => "COALESCE(b.publisher, '')",
                _ => "COALESCE(b.language, '')",
            };
            if is_neg {
                qb.push("NOT (");
            } else {
                qb.push("(");
            }
            if is_eq {
                qb.push(format!("LOWER({col}) = LOWER("));
            } else {
                qb.push(format!("LOWER({col}) LIKE LOWER("));
            }
            qb.push_bind(pattern);
            qb.push("))");
        }
        _ => {
            qb.push("1 = 1");
        }
    }
}

impl Database {
    /// Evaluate a dynamic custom filtered Home shelf (`kind: 'filter'`) with full SQLite NULL-safety.
    pub async fn get_books_for_custom_shelf(
        &self,
        library_id: &str,
        user: &User,
        shelf: &Value,
    ) -> AppResult<Vec<Value>> {
        let limit = shelf
            .get("limit")
            .and_then(|v| v.as_i64())
            .unwrap_or(12)
            .clamp(1, 50);
        let filter = shelf.get("filter").cloned().unwrap_or_else(|| json!({}));

        let mut qb: QueryBuilder<'_, Sqlite> = QueryBuilder::new(BOOK_SELECT_COLS);
        qb.push(" WHERE li.libraryId = ");
        qb.push_bind(library_id.to_string());
        qb.push(" AND li.mediaType = 'book'");

        push_rbac_predicates(&mut qb, user);

        // Explicit filter
        if let Some(exp) = filter.get("explicit").and_then(|v| v.as_bool()) {
            qb.push(if exp {
                " AND COALESCE(b.explicit, 0) = 1"
            } else {
                " AND COALESCE(b.explicit, 0) = 0"
            });
        }

        // Has Ebook filter
        if let Some(has_eb) = filter.get("hasEbook").and_then(|v| v.as_bool()) {
            if has_eb {
                qb.push(" AND (b.ebookFile IS NOT NULL OR (COALESCE(json_valid(li.extraData), 0) = 1 AND json_extract(li.extraData, '$.epub3File') IS NOT NULL))");
            } else {
                qb.push(" AND (b.ebookFile IS NULL AND (li.extraData IS NULL OR COALESCE(json_valid(li.extraData), 0) = 0 OR json_extract(li.extraData, '$.epub3File') IS NULL))");
            }
        }

        // Strict Has EPUB3 Read-Along filter (NULL-safe)
        if let Some(has_e3) = filter.get("hasEpub3").and_then(|v| v.as_bool()) {
            if has_e3 {
                qb.push(format!(
                    " AND ({VALID_LINKED_EPUB3_SQL} OR {VALID_EBOOK_EPUB3_SQL})"
                ));
            } else {
                qb.push(format!(
                    " AND (NOT {VALID_LINKED_EPUB3_SQL} AND NOT {VALID_EBOOK_EPUB3_SQL})"
                ));
            }
        }

        // Progress filter
        if let Some(prog) = filter.get("progress").and_then(|v| v.as_str()) {
            match prog {
                "finished" => {
                    qb.push(" AND EXISTS (SELECT 1 FROM mediaProgresses mp WHERE mp.mediaItemId = b.id AND mp.userId = ");
                    qb.push_bind(user.id.clone());
                    qb.push(" AND COALESCE(mp.isFinished, 0) = 1)");
                }
                "not-finished" => {
                    qb.push(" AND NOT EXISTS (SELECT 1 FROM mediaProgresses mp WHERE mp.mediaItemId = b.id AND mp.userId = ");
                    qb.push_bind(user.id.clone());
                    qb.push(" AND COALESCE(mp.isFinished, 0) = 1)");
                }
                "in-progress" => {
                    qb.push(" AND EXISTS (SELECT 1 FROM mediaProgresses mp WHERE mp.mediaItemId = b.id AND mp.userId = ");
                    qb.push_bind(user.id.clone());
                    qb.push(
                        " AND COALESCE(mp.isFinished, 0) = 0 AND COALESCE(mp.currentTime, 0) > 0)",
                    );
                }
                "not-started" => {
                    qb.push(" AND NOT EXISTS (SELECT 1 FROM mediaProgresses mp WHERE mp.mediaItemId = b.id AND mp.userId = ");
                    qb.push_bind(user.id.clone());
                    qb.push(
                        " AND (COALESCE(mp.isFinished, 0) = 1 OR COALESCE(mp.currentTime, 0) > 0))",
                    );
                }
                _ => {}
            }
        }

        // Dynamic operator rules (AND / OR)
        if let Some(rules) = filter.get("rules").and_then(|v| v.as_array()) {
            let valid_rules: Vec<(&str, &str, &str)> = rules
                .iter()
                .filter_map(|r| {
                    let f = r.get("field")?.as_str()?;
                    let o = r.get("operator")?.as_str()?;
                    let v = r.get("value")?.as_str()?.trim();
                    (!v.is_empty()).then_some((f, o, v))
                })
                .collect();
            if !valid_rules.is_empty() {
                let joiner = if filter.get("rulesMatch").and_then(|v| v.as_str()) == Some("any") {
                    " OR "
                } else {
                    " AND "
                };
                qb.push(" AND (");
                for (i, (f, o, v)) in valid_rules.into_iter().enumerate() {
                    if i > 0 {
                        qb.push(joiner);
                    }
                    push_rule_predicate(&mut qb, f, o, v);
                }
                qb.push(")");
            }
        }

        // Order by
        let sort_by = shelf
            .get("sortBy")
            .and_then(|v| v.as_str())
            .unwrap_or("addedAt");
        let desc = shelf
            .get("sortDesc")
            .and_then(|v| v.as_bool())
            .unwrap_or(true);
        let dir = if desc { "DESC" } else { "ASC" };
        match sort_by {
            "title" => qb.push(format!(
                " ORDER BY COALESCE(b.titleIgnorePrefix, b.title) COLLATE NOCASE {dir}"
            )),
            "author" => qb.push(format!(
                " ORDER BY COALESCE(li.authorNamesFirstLast, '') COLLATE NOCASE {dir}"
            )),
            "duration" => qb.push(format!(" ORDER BY COALESCE(b.duration, 0) {dir}")),
            "publishedYear" => qb.push(format!(
                " ORDER BY CAST(b.publishedYear AS INTEGER) {dir} NULLS LAST"
            )),
            "audibleRating" => qb.push(format!(
                " ORDER BY CAST(CASE WHEN COALESCE(json_valid(li.extraData), 0) = 1 THEN json_extract(li.extraData, '$.audibleRating.averageRating') ELSE NULL END AS REAL) {dir} NULLS LAST"
            )),
            "serverRating" => qb.push(format!(
                " ORDER BY CAST(CASE WHEN COALESCE(json_valid(li.extraData), 0) = 1 THEN json_extract(li.extraData, '$.serverRating.averageRating') ELSE NULL END AS REAL) {dir} NULLS LAST"
            )),
            "random" => qb.push(" ORDER BY RANDOM()"),
            _ => qb.push(format!(" ORDER BY li.createdAt {dir}")),
        };

        qb.push(" LIMIT ");
        qb.push_bind(limit);

        let rows = qb
            .build()
            .fetch_all(self.read_pool())
            .await
            .map_err(|e| AppError::Database(e.to_string()))?;

        Ok(rows.iter().map(row_to_minified_book).collect())
    }

    /// Filtered & sorted paginated library book items supporting `audibleRating`, `personalRating`,
    /// `serverRating`, `genres`, `tags` filters and `audibleRating`/`serverRating`/`title`/`duration`/`addedAt` sorts.
    #[allow(clippy::too_many_arguments)]
    pub async fn get_library_book_items_filtered(
        &self,
        library_id: &str,
        user: &User,
        filter_by: Option<&str>,
        sort_by: Option<&str>,
        sort_desc: bool,
        limit: i64,
        offset: i64,
    ) -> AppResult<(Vec<Value>, i64)> {
        let mut qb: QueryBuilder<'_, Sqlite> = QueryBuilder::new(BOOK_SELECT_COLS);
        qb.push(" WHERE li.libraryId = ");
        qb.push_bind(library_id.to_string());
        qb.push(" AND li.mediaType = 'book'");

        push_rbac_predicates(&mut qb, user);

        if let Some(raw_filter) = filter_by.filter(|s| !s.trim().is_empty()) {
            if let Some((group, encoded_val)) = raw_filter.split_once('.') {
                let val = decode_filter_value(encoded_val);
                match group {
                    "audibleRating" => {
                        if val == "unrated" {
                            qb.push(" AND (li.extraData IS NULL OR COALESCE(json_valid(li.extraData), 0) = 0 OR json_extract(li.extraData, '$.audibleRating.averageRating') IS NULL)");
                        } else if let Ok(min_r) = val.parse::<f64>() {
                            qb.push(" AND (COALESCE(json_valid(li.extraData), 0) = 1 AND CAST(json_extract(li.extraData, '$.audibleRating.averageRating') AS REAL) >= ");
                            qb.push_bind(min_r);
                            qb.push(")");
                        }
                    }
                    "serverRating" => {
                        if val == "unrated" {
                            qb.push(" AND (li.extraData IS NULL OR COALESCE(json_valid(li.extraData), 0) = 0 OR json_extract(li.extraData, '$.serverRating.averageRating') IS NULL)");
                        } else if val == "rated" {
                            qb.push(" AND (COALESCE(json_valid(li.extraData), 0) = 1 AND json_extract(li.extraData, '$.serverRating.averageRating') IS NOT NULL)");
                        } else if let Ok(min_r) = val.parse::<f64>() {
                            qb.push(" AND (COALESCE(json_valid(li.extraData), 0) = 1 AND CAST(json_extract(li.extraData, '$.serverRating.averageRating') AS REAL) >= ");
                            qb.push_bind(min_r);
                            qb.push(")");
                        }
                    }
                    "personalRating" => {
                        let ratings = user.book_ratings();
                        if val == "unrated" {
                            if !ratings.is_empty() {
                                qb.push(" AND li.id NOT IN (");
                                let mut sep = qb.separated(", ");
                                for id in ratings.keys() {
                                    sep.push_bind(id.clone());
                                }
                                qb.push(")");
                            }
                        } else {
                            let matching: Vec<String> = ratings
                                .into_iter()
                                .filter(|(_, r)| match val.as_str() {
                                    "rated" => true,
                                    "4plus" => *r >= 4,
                                    "3plus" => *r >= 3,
                                    exact => exact.parse::<u8>().map(|n| *r == n).unwrap_or(false),
                                })
                                .map(|(id, _)| id)
                                .collect();
                            if matching.is_empty() {
                                return Ok((vec![], 0));
                            }
                            qb.push(" AND li.id IN (");
                            let mut sep = qb.separated(", ");
                            for id in matching {
                                sep.push_bind(id);
                            }
                            qb.push(")");
                        }
                    }
                    "genres" => {
                        qb.push(" AND (COALESCE(json_valid(b.genres), 0) = 1 AND EXISTS (SELECT 1 FROM json_each(b.genres) j WHERE LOWER(TRIM(j.value)) = LOWER(");
                        qb.push_bind(val);
                        qb.push(")))");
                    }
                    "tags" => {
                        qb.push(" AND (COALESCE(json_valid(b.tags), 0) = 1 AND EXISTS (SELECT 1 FROM json_each(b.tags) j WHERE LOWER(TRIM(j.value)) = LOWER(");
                        qb.push_bind(val);
                        qb.push(")))");
                    }
                    "authors" => {
                        qb.push(" AND EXISTS (SELECT 1 FROM bookAuthors ba WHERE ba.bookId = b.id AND ba.authorId = ");
                        qb.push_bind(val);
                        qb.push(")");
                    }
                    "series" => {
                        qb.push(" AND EXISTS (SELECT 1 FROM bookSeries bs WHERE bs.bookId = b.id AND bs.seriesId = ");
                        qb.push_bind(val);
                        qb.push(")");
                    }
                    "narrators" => {
                        qb.push(" AND (COALESCE(json_valid(b.narrators), 0) = 1 AND EXISTS (SELECT 1 FROM json_each(b.narrators) j WHERE LOWER(TRIM(j.value)) = LOWER(");
                        qb.push_bind(val);
                        qb.push(")))");
                    }
                    "languages" => {
                        qb.push(" AND LOWER(TRIM(COALESCE(b.language, ''))) = LOWER(");
                        qb.push_bind(val);
                        qb.push(")");
                    }
                    "publishers" => {
                        qb.push(" AND LOWER(TRIM(COALESCE(b.publisher, ''))) = LOWER(");
                        qb.push_bind(val);
                        qb.push(")");
                    }
                    "progress" => {
                        match val.as_str() {
                            "finished" => {
                                qb.push(" AND EXISTS (SELECT 1 FROM mediaProgresses mp WHERE mp.userId = ");
                                qb.push_bind(user.id.clone());
                                qb.push(" AND mp.mediaItemId = li.id AND mp.isFinished = 1)");
                            }
                            "in-progress" => {
                                qb.push(" AND EXISTS (SELECT 1 FROM mediaProgresses mp WHERE mp.userId = ");
                                qb.push_bind(user.id.clone());
                                qb.push(" AND mp.mediaItemId = li.id AND mp.isFinished = 0 AND mp.currentTime > 0)");
                            }
                            "not-started" => {
                                qb.push(" AND NOT EXISTS (SELECT 1 FROM mediaProgresses mp WHERE mp.userId = ");
                                qb.push_bind(user.id.clone());
                                qb.push(" AND mp.mediaItemId = li.id AND (mp.isFinished = 1 OR mp.currentTime > 0))");
                            }
                            "not-finished" => {
                                qb.push(" AND NOT EXISTS (SELECT 1 FROM mediaProgresses mp WHERE mp.userId = ");
                                qb.push_bind(user.id.clone());
                                qb.push(" AND mp.mediaItemId = li.id AND mp.isFinished = 1)");
                            }
                            _ => {}
                        }
                    }
                    _ => {}
                }
            }
        }

        let dir = if sort_desc { "DESC" } else { "ASC" };
        match sort_by.unwrap_or("media.metadata.title") {
            "audibleRating" => qb.push(format!(
                " ORDER BY CAST(CASE WHEN COALESCE(json_valid(li.extraData), 0) = 1 THEN json_extract(li.extraData, '$.audibleRating.averageRating') ELSE NULL END AS REAL) {dir} NULLS LAST"
            )),
            "serverRating" => qb.push(format!(
                " ORDER BY CAST(CASE WHEN COALESCE(json_valid(li.extraData), 0) = 1 THEN json_extract(li.extraData, '$.serverRating.averageRating') ELSE NULL END AS REAL) {dir} NULLS LAST"
            )),
            "addedAt" => qb.push(format!(" ORDER BY li.createdAt {dir}")),
            "media.duration" => qb.push(format!(" ORDER BY COALESCE(b.duration, 0) {dir}")),
            "size" => qb.push(format!(" ORDER BY COALESCE(li.size, 0) {dir}")),
            "media.metadata.authorName" => qb.push(format!(
                " ORDER BY COALESCE(li.authorNamesFirstLast, '') COLLATE NOCASE {dir}"
            )),
            "media.metadata.authorNameLF" => qb.push(format!(
                " ORDER BY COALESCE(li.authorNamesLastFirst, '') COLLATE NOCASE {dir}"
            )),
            "media.metadata.publishedYear" => qb.push(format!(
                " ORDER BY COALESCE(b.publishedYear, '') {dir}"
            )),
            _ => qb.push(format!(
                " ORDER BY COALESCE(b.titleIgnorePrefix, b.title) COLLATE NOCASE {dir}"
            )),
        };

        let all_rows = qb
            .build()
            .fetch_all(self.read_pool())
            .await
            .map_err(|e| AppError::Database(e.to_string()))?;
        let total = all_rows.len() as i64;
        let paged = all_rows
            .into_iter()
            .skip(offset as usize)
            .take(limit as usize)
            .map(|r| row_to_minified_book(&r))
            .collect();

        Ok((paged, total))
    }

    /// Auto-enable the default "Read-along Books" home shelf once when the first valid EPUB3 is added.
    pub async fn auto_enable_read_along_shelf(&self, library_id: &str) -> AppResult<bool> {
        let Some(lib) = self.find_library_by_id(library_id).await? else {
            return Ok(false);
        };
        if lib.media_type != "book" {
            return Ok(false);
        }
        let mut settings = if lib.settings.is_object() {
            lib.settings.clone()
        } else {
            json!({})
        };
        if settings
            .get("readAlongShelfAutoEnabled")
            .and_then(|v| v.as_bool())
            .unwrap_or(false)
        {
            return Ok(false);
        }

        let mut shelves = settings
            .get("homeShelves")
            .and_then(|v| v.as_array())
            .cloned()
            .unwrap_or_else(|| {
                vec![
                    json!({ "id": "continue-listening", "kind": "builtin", "enabled": true, "label": null, "limit": null }),
                    json!({ "id": "continue-series", "kind": "builtin", "enabled": true, "label": null, "limit": null }),
                    json!({ "id": "recently-added", "kind": "builtin", "enabled": true, "label": null, "limit": null }),
                    json!({ "id": "discover", "kind": "builtin", "enabled": true, "label": null, "limit": null }),
                ]
            });

        if let Some(existing) = shelves
            .iter_mut()
            .find(|s| s.get("id").and_then(|v| v.as_str()) == Some(READ_ALONG_SHELF_ID))
        {
            existing["enabled"] = json!(true);
        } else {
            let pos = shelves
                .iter()
                .position(|s| s.get("id").and_then(|v| v.as_str()) == Some("recently-added"))
                .map(|i| i + 1)
                .unwrap_or(shelves.len());
            shelves.insert(pos, create_read_along_default_shelf(true));
        }

        let obj = settings.as_object_mut().unwrap();
        obj.insert("homeShelves".to_string(), Value::Array(shelves));
        obj.insert("readAlongShelfAutoEnabled".to_string(), json!(true));

        let now = chrono::Utc::now().to_rfc3339();
        sqlx::query("UPDATE libraries SET settings = ?, updatedAt = ? WHERE id = ?")
            .bind(serde_json::to_string(&settings).unwrap())
            .bind(&now)
            .bind(library_id)
            .execute(self.write_pool())
            .await
            .map_err(|e| AppError::Database(e.to_string()))?;

        Ok(true)
    }

    /// Save per-user Home shelves override (`users.extraData.homeShelvesByLibrary[libraryId]`).
    pub async fn set_user_home_shelves(
        &self,
        user_id: &str,
        library_id: &str,
        home_shelves: Option<Value>,
    ) -> AppResult<User> {
        let mut user = self
            .find_user_by_id(user_id)
            .await?
            .ok_or_else(|| AppError::NotFound("User not found".to_string()))?;

        let mut extra = if user.extra_data.is_object() {
            user.extra_data.clone()
        } else {
            json!({})
        };
        let map = extra
            .as_object_mut()
            .unwrap()
            .entry("homeShelvesByLibrary")
            .or_insert_with(|| json!({}));
        if !map.is_object() {
            *map = json!({});
        }
        match home_shelves {
            Some(v) => {
                map.as_object_mut()
                    .unwrap()
                    .insert(library_id.to_string(), v);
            }
            None => {
                map.as_object_mut().unwrap().remove(library_id);
            }
        }

        let now = chrono::Utc::now().to_rfc3339();
        sqlx::query("UPDATE users SET extraData = ?, updatedAt = ? WHERE id = ?")
            .bind(serde_json::to_string(&extra).unwrap())
            .bind(&now)
            .bind(user_id)
            .execute(self.write_pool())
            .await
            .map_err(|e| AppError::Database(e.to_string()))?;
        user.extra_data = extra;
        Ok(user)
    }

    /// Update library name and/or settings JSON (e.g. `homeShelves`, `epub3Folders`, `audiobooksOnly`).
    pub async fn update_library_settings(
        &self,
        library_id: &str,
        name: Option<&str>,
        settings_patch: Option<&Value>,
    ) -> AppResult<Option<rustyshelf_core::models::LibraryDto>> {
        let Some(existing) = self.find_library_by_id(library_id).await? else {
            return Ok(None);
        };
        let next_name = name
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
            .unwrap_or(&existing.name);
        let mut next_settings = if existing.settings.is_object() {
            existing.settings.clone()
        } else {
            json!({})
        };
        if let Some(patch_obj) = settings_patch.and_then(|v| v.as_object()) {
            let target = next_settings.as_object_mut().unwrap();
            for (k, v) in patch_obj {
                target.insert(k.clone(), v.clone());
            }
        }

        let now = chrono::Utc::now().to_rfc3339();
        sqlx::query("UPDATE libraries SET name = ?, settings = ?, updatedAt = ? WHERE id = ?")
            .bind(next_name)
            .bind(serde_json::to_string(&next_settings).unwrap())
            .bind(&now)
            .bind(library_id)
            .execute(self.write_pool())
            .await
            .map_err(|e| AppError::Database(e.to_string()))?;

        self.find_library_by_id(library_id).await
    }

    /// Full personalized Home shelves resolver honoring:
    /// user override (`homeShelvesByLibrary`) -> library `settings.homeShelves` -> default shelves.
    pub async fn get_personalized_shelves_full(
        &self,
        library_id: &str,
        user: &User,
        include_collections: bool,
        default_limit: i64,
    ) -> AppResult<Vec<Value>> {
        let Some(lib) = self.find_library_by_id(library_id).await? else {
            return Ok(vec![]);
        };
        let allow_user_home = lib
            .settings
            .get("allowUserHomeShelves")
            .and_then(|v| v.as_bool())
            .unwrap_or(true);
        let user_shelves = if allow_user_home {
            user.extra_data
                .get("homeShelvesByLibrary")
                .and_then(|m| m.get(library_id))
                .and_then(|v| v.as_array())
                .cloned()
        } else {
            None
        };
        let lib_shelves = lib
            .settings
            .get("homeShelves")
            .and_then(|v| v.as_array())
            .cloned();

        let effective = user_shelves.or(lib_shelves).unwrap_or_else(|| {
            vec![
                json!({ "id": "continue-listening", "kind": "builtin", "enabled": true }),
                json!({ "id": "recently-added", "kind": "builtin", "enabled": true }),
                json!({ "id": "discover", "kind": "builtin", "enabled": true }),
                json!({ "id": "listen-again", "kind": "builtin", "enabled": true }),
                json!({ "id": "newest-authors", "kind": "builtin", "enabled": true }),
            ]
        });

        let mut out = Vec::new();
        for entry in effective {
            if entry.get("enabled").and_then(|v| v.as_bool()) == Some(false) {
                continue;
            }
            let kind = entry
                .get("kind")
                .and_then(|v| v.as_str())
                .unwrap_or("builtin");
            let id = entry.get("id").and_then(|v| v.as_str()).unwrap_or_default();
            let limit = entry
                .get("limit")
                .and_then(|v| v.as_i64())
                .unwrap_or(default_limit)
                .clamp(1, 50);

            match kind {
                "filter" => {
                    let label = entry
                        .get("label")
                        .and_then(|v| v.as_str())
                        .map(|s| s.trim())
                        .filter(|s| !s.is_empty())
                        .unwrap_or("Filtered Books");
                    let entities = self
                        .get_books_for_custom_shelf(library_id, user, &entry)
                        .await?;
                    if !entities.is_empty() {
                        out.push(json!({
                            "id": id,
                            "label": label,
                            "labelStringKey": Value::Null,
                            "type": "book",
                            "entities": entities
                        }));
                    }
                }
                "collections" => {
                    if include_collections {
                        let cols = self.list_collections(library_id).await?;
                        if !cols.is_empty() {
                            out.push(json!({
                                "id": id,
                                "label": entry.get("label").and_then(|v| v.as_str()).unwrap_or("Collections"),
                                "labelStringKey": "LabelCollections",
                                "type": "collections",
                                "entities": cols
                            }));
                        }
                    }
                }
                _ => {
                    // Built-in shelves
                    match id {
                        "continue-listening" => {
                            let entities = self
                                .get_books_for_custom_shelf(
                                    library_id,
                                    user,
                                    &json!({ "limit": limit, "filter": { "progress": "in-progress" }, "sortBy": "addedAt", "sortDesc": true }),
                                )
                                .await?;
                            if !entities.is_empty() {
                                out.push(json!({
                                    "id": "continue-listening",
                                    "label": "Continue Listening",
                                    "labelStringKey": "LabelContinueListening",
                                    "type": "book",
                                    "entities": entities
                                }));
                            }
                        }
                        "recently-added" => {
                            let entities = self
                                .get_books_for_custom_shelf(
                                    library_id,
                                    user,
                                    &json!({ "limit": limit, "sortBy": "addedAt", "sortDesc": true }),
                                )
                                .await?;
                            if !entities.is_empty() {
                                out.push(json!({
                                    "id": "recently-added",
                                    "label": "Recently Added",
                                    "labelStringKey": "LabelRecentlyAdded",
                                    "type": "book",
                                    "entities": entities
                                }));
                            }
                        }
                        "discover" => {
                            let entities = self
                                .get_books_for_custom_shelf(
                                    library_id,
                                    user,
                                    &json!({ "limit": limit, "filter": { "progress": "not-started" }, "sortBy": "random" }),
                                )
                                .await?;
                            if !entities.is_empty() {
                                out.push(json!({
                                    "id": "discover",
                                    "label": "Discover",
                                    "labelStringKey": "LabelDiscover",
                                    "type": "book",
                                    "entities": entities
                                }));
                            }
                        }
                        "listen-again" => {
                            let entities = self
                                .get_books_for_custom_shelf(
                                    library_id,
                                    user,
                                    &json!({ "limit": limit, "filter": { "progress": "finished" }, "sortBy": "addedAt", "sortDesc": true }),
                                )
                                .await?;
                            if !entities.is_empty() {
                                out.push(json!({
                                    "id": "listen-again",
                                    "label": "Listen Again",
                                    "labelStringKey": "LabelListenAgain",
                                    "type": "book",
                                    "entities": entities
                                }));
                            }
                        }
                        "newest-authors" => {
                            let (authors, _) = self
                                .get_library_authors_paginated(library_id, limit, 0)
                                .await?;
                            if !authors.is_empty() {
                                out.push(json!({
                                    "id": "newest-authors",
                                    "label": "Newest Authors",
                                    "labelStringKey": "LabelNewestAuthors",
                                    "type": "authors",
                                    "entities": authors
                                }));
                            }
                        }
                        _ => {}
                    }
                }
            }
        }

        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustyshelf_core::SqliteConfig;
    use tempfile::tempdir;
    use uuid::Uuid;

    #[tokio::test]
    async fn custom_shelf_handles_null_safe_epub3_and_multi_rule_and_or() {
        let dir = tempdir().unwrap();
        let db = Database::open(&dir.path().join("test.sqlite"), &SqliteConfig::default())
            .await
            .unwrap();
        let user = db
            .create_user("root", None, "$2b$10$hash", "root")
            .await
            .unwrap();
        let lib = db.create_library("Books", "book", "audible").await.unwrap();

        // Book 1: Audio-only Adventure with NULL ebookFile & NULL extraData
        let b1 = Uuid::new_v4().to_string();
        let li1 = Uuid::new_v4().to_string();
        sqlx::query("INSERT INTO books (id, title, genres, tags, narrators, explicit, ebookFile) VALUES (?, 'Audio Adventure', '[\"Adventure\"]', '[]', '[]', 0, NULL)")
            .bind(&b1)
            .execute(db.write_pool())
            .await
            .unwrap();
        sqlx::query("INSERT INTO libraryItems (id, mediaId, mediaType, libraryId, title, extraData) VALUES (?, ?, 'book', ?, 'Audio Adventure', NULL)")
            .bind(&li1)
            .bind(&b1)
            .bind(&lib.id)
            .execute(db.write_pool())
            .await
            .unwrap();

        // Book 2: Valid EPUB3 Adventure with Audible rating 4.9
        let b2 = Uuid::new_v4().to_string();
        let li2 = Uuid::new_v4().to_string();
        sqlx::query("INSERT INTO books (id, title, genres, tags, narrators, explicit) VALUES (?, 'EPUB3 Adventure', '[\"Adventure\",\"Sci-Fi\"]', '[\"favorites\"]', '[]', 0)")
            .bind(&b2)
            .execute(db.write_pool())
            .await
            .unwrap();
        let extra2 = json!({
            "epub3File": { "isEpub3": true, "hasMediaOverlays": true, "hasEmbeddedAudio": true },
            "audibleRating": { "averageRating": 4.9, "numRatings": 50000 }
        });
        sqlx::query("INSERT INTO libraryItems (id, mediaId, mediaType, libraryId, title, extraData) VALUES (?, ?, 'book', ?, 'EPUB3 Adventure', ?)")
            .bind(&li2)
            .bind(&b2)
            .bind(&lib.id)
            .bind(extra2.to_string())
            .execute(db.write_pool())
            .await
            .unwrap();

        // Read-along Books shelf (hasEpub3: true) returns only Book 2
        let read_along = db
            .get_books_for_custom_shelf(&lib.id, &user, &create_read_along_default_shelf(true))
            .await
            .unwrap();
        assert_eq!(read_along.len(), 1);
        assert_eq!(read_along[0]["id"], li2);

        // hasEpub3: false with NULL extraData returns Book 1 (proves NULL-safe!)
        let no_epub3 = db
            .get_books_for_custom_shelf(
                &lib.id,
                &user,
                &json!({ "limit": 12, "filter": { "hasEpub3": false } }),
            )
            .await
            .unwrap();
        assert_eq!(no_epub3.len(), 1);
        assert_eq!(no_epub3[0]["id"], li1);

        // Multi-rule AND filter (genre contains "adventure" AND genre not_contains "sci-fi") -> Book 1
        let rule_res = db
            .get_books_for_custom_shelf(
                &lib.id,
                &user,
                &json!({
                    "limit": 12,
                    "filter": {
                        "rulesMatch": "all",
                        "rules": [
                            { "field": "genre", "operator": "contains", "value": "adventure" },
                            { "field": "genre", "operator": "not_contains", "value": "sci-fi" }
                        ]
                    }
                }),
            )
            .await
            .unwrap();
        assert_eq!(rule_res.len(), 1);
        assert_eq!(rule_res[0]["id"], li1);

        // Audible rating filter >= 4.5 -> Book 2
        let enc = base64::engine::general_purpose::STANDARD.encode("4.5");
        let (rated, count) = db
            .get_library_book_items_filtered(
                &lib.id,
                &user,
                Some(&format!("audibleRating.{enc}")),
                Some("audibleRating"),
                true,
                20,
                0,
            )
            .await
            .unwrap();
        assert_eq!(count, 1);
        assert_eq!(rated[0]["id"], li2);
    }
}
