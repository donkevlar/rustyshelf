mod admin_api;
mod audio_tools;
mod feeds;
mod logger;
mod metadata_search;
mod notifications;
mod oidc;
mod podcasts;
mod routes;
mod scheduler;
mod shares;
mod state;
mod upload;

use clap::{Parser, Subcommand};
use rustyshelf_core::Config;
use rustyshelf_db::migrate::{inspect_db, run_migration};
use rustyshelf_db::Database;
use std::path::PathBuf;
use tracing::info;
use tracing_subscriber::layer::SubscriberExt;
use tracing_subscriber::util::SubscriberInitExt;

#[derive(Parser)]
#[command(
    name = "rustyshelf",
    version,
    about = "RustyShelf — Audiobookshelf Plus in Rust"
)]
struct Cli {
    #[command(subcommand)]
    command: Option<Commands>,
}

#[derive(Subcommand)]
enum Commands {
    /// Start the RustyShelf HTTP server (default)
    Serve,
    /// Inspect or migrate an existing Audiobookshelf absdatabase.sqlite
    Migrate {
        #[command(subcommand)]
        action: MigrateAction,
    },
    /// Run a synthetic SQLite performance benchmark (default: 2000 books)
    Benchmark {
        #[arg(long, default_value_t = 2000)]
        books: usize,
    },
}

#[derive(Subcommand)]
enum MigrateAction {
    /// Read-only inspection of an existing absdatabase.sqlite
    Inspect {
        #[arg(long)]
        db: PathBuf,
    },
    /// Backup, apply non-breaking indexes, and verify absdatabase.sqlite
    Run {
        #[arg(long)]
        db: PathBuf,
        #[arg(long, default_value_t = false)]
        dry_run: bool,
    },
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let env_filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| "rustyshelf=info,tower_http=info".into());
    tracing_subscriber::registry()
        .with(env_filter)
        .with(tracing_subscriber::fmt::layer())
        .with(logger::WebLogLayer::new(logger::global_log_store()))
        .init();

    let cli = Cli::parse();
    let config = Config::from_env();

    match cli.command.unwrap_or(Commands::Serve) {
        Commands::Serve => {
            let db_path = config.db_path();
            let db = Database::open(&db_path, &config.sqlite).await?;
            let (state, socket_layer) = state::AppState::new(config.clone(), db.clone()).await?;

            // Start debounced background LibraryWatcher across active book library folders
            let watcher_db = db.clone();
            let _watcher_handle =
                rustyshelf_scanner::LibraryWatcher::start(std::time::Duration::from_secs(2))
                    .ok()
                    .map(|(mut watcher, mut rx)| {
                        let libs_db = watcher_db.clone();
                        tokio::spawn(async move {
                            if let Ok(libs) = libs_db.list_libraries().await {
                                for lib in &libs {
                                    if lib.settings.get("disableWatcher").and_then(|v| v.as_bool())
                                        == Some(true)
                                    {
                                        continue;
                                    }
                                    for folder in &lib.folders {
                                        let p = std::path::Path::new(&folder.full_path);
                                        if p.exists() {
                                            let _ = watcher.watch_folder(p);
                                        }
                                    }
                                }
                            }
                            while let Some(changed_paths) = rx.recv().await {
                                info!(
                                    count = changed_paths.len(),
                                    "LibraryWatcher detected filesystem changes"
                                );
                                if let Ok(libs) = libs_db.list_libraries().await {
                                    for lib in libs {
                                        if lib.media_type != "book" {
                                            continue;
                                        }
                                        for folder in &lib.folders {
                                            let fp = std::path::Path::new(&folder.full_path);
                                            if changed_paths.iter().any(|p| p.starts_with(fp)) {
                                                let _ =
                                                    rustyshelf_scanner::scan_book_library_folder(
                                                        &libs_db, &lib.id, &folder.id, fp,
                                                    )
                                                    .await;
                                            }
                                        }
                                    }
                                }
                            }
                        })
                    });

            let _cron_handle = scheduler::start_cron_scheduler(state.clone());
            let app = routes::build_router(state, socket_layer);

            let addr = format!("{}:{}", config.host, config.port);
            let listener = tokio::net::TcpListener::bind(&addr).await?;
            info!(addr = %addr, "RustyShelf listening");

            axum::serve(listener, app)
                .with_graceful_shutdown(shutdown_signal())
                .await?;

            db.shutdown().await;
        }
        Commands::Migrate { action } => match action {
            MigrateAction::Inspect { db } => {
                let report = inspect_db(&db).await?;
                println!("{}", serde_json::to_string_pretty(&report)?);
            }
            MigrateAction::Run { db, dry_run } => {
                let report = run_migration(&db, &config.sqlite, dry_run).await?;
                println!("{}", serde_json::to_string_pretty(&report)?);
            }
        },
        Commands::Benchmark { books } => {
            run_benchmark(books).await?;
        }
    }

    Ok(())
}

async fn run_benchmark(num_books: usize) -> anyhow::Result<()> {
    let dir = std::env::temp_dir().join(format!("rustyshelf-bench-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir)?;
    let db_path = dir.join("bench.sqlite");
    let db = Database::open(&db_path, &rustyshelf_core::SqliteConfig::default()).await?;
    let user = db.create_user("bench", None, "$2b$10$hash", "root").await?;
    let lib = db
        .create_library("Bench Library", "book", "audible")
        .await?;

    let seed_start = std::time::Instant::now();
    let mut tx = db.write_pool().begin().await?;
    let mut author_ids = Vec::new();
    for a in 0..(num_books / 10).max(10) {
        let aid = uuid::Uuid::new_v4().to_string();
        sqlx::query("INSERT INTO authors (id, name, lastFirst, libraryId) VALUES (?, ?, ?, ?)")
            .bind(&aid)
            .bind(format!("Author {a:04}"))
            .bind(format!("{a:04}, Author"))
            .bind(&lib.id)
            .execute(&mut *tx)
            .await?;
        author_ids.push(aid);
    }
    for i in 0..num_books {
        let bid = uuid::Uuid::new_v4().to_string();
        let li_id = uuid::Uuid::new_v4().to_string();
        let aid = &author_ids[i % author_ids.len()];
        let genre = if i % 2 == 0 {
            "[\"Sci-Fi\",\"Adventure\"]"
        } else {
            "[\"Fantasy\"]"
        };
        let rating = 3.5 + ((i % 15) as f64) * 0.1;
        let extra = serde_json::json!({
            "audibleRating": { "averageRating": rating, "numRatings": 1000 + i }
        });
        sqlx::query("INSERT INTO books (id, title, titleIgnorePrefix, duration, explicit, genres, tags, narrators) VALUES (?, ?, ?, ?, 0, ?, '[]', '[\"Ray Porter\"]')")
            .bind(&bid)
            .bind(format!("Book Title {i:05}"))
            .bind(format!("Book Title {i:05}"))
            .bind(3600.0 + (i as f64) * 10.0)
            .bind(genre)
            .execute(&mut *tx)
            .await?;
        sqlx::query("INSERT INTO libraryItems (id, mediaId, mediaType, libraryId, title, authorNamesFirstLast, extraData) VALUES (?, ?, 'book', ?, ?, ?, ?)")
            .bind(&li_id)
            .bind(&bid)
            .bind(&lib.id)
            .bind(format!("Book Title {i:05}"))
            .bind(format!("Author {:04}", i % author_ids.len()))
            .bind(extra.to_string())
            .execute(&mut *tx)
            .await?;
        sqlx::query("INSERT INTO bookAuthors (id, bookId, authorId) VALUES (?, ?, ?)")
            .bind(uuid::Uuid::new_v4().to_string())
            .bind(&bid)
            .bind(aid)
            .execute(&mut *tx)
            .await?;
    }
    tx.commit().await?;
    sqlx::query("ANALYZE").execute(db.write_pool()).await?;
    println!(
        "Seeded {num_books} books in {:.1} ms",
        seed_start.elapsed().as_secs_f64() * 1000.0
    );

    let t = std::time::Instant::now();
    let _ = db.get_library_authors_paginated(&lib.id, 50, 0).await?;
    println!("Authors page: {:.2} ms", t.elapsed().as_secs_f64() * 1000.0);

    let t = std::time::Instant::now();
    let _ = db.get_library_narrators(&lib.id).await?;
    println!(
        "Narrators page: {:.2} ms",
        t.elapsed().as_secs_f64() * 1000.0
    );

    let t = std::time::Instant::now();
    let _ = db.get_library_filter_data(&lib.id).await?;
    println!(
        "FilterData (cold): {:.2} ms",
        t.elapsed().as_secs_f64() * 1000.0
    );

    let t = std::time::Instant::now();
    let _ = db.search_library(&lib.id, "Book Title 00", 12).await?;
    println!("Live search: {:.2} ms", t.elapsed().as_secs_f64() * 1000.0);

    let t = std::time::Instant::now();
    let _ = db
        .get_books_for_custom_shelf(
            &lib.id,
            &user,
            &serde_json::json!({
                "limit": 12,
                "sortBy": "audibleRating",
                "sortDesc": true,
                "filter": {
                    "rulesMatch": "all",
                    "rules": [{ "field": "genre", "operator": "contains", "value": "sci-fi" }]
                }
            }),
        )
        .await?;
    println!(
        "Custom filtered shelf: {:.2} ms",
        t.elapsed().as_secs_f64() * 1000.0
    );

    db.shutdown().await;
    let _ = std::fs::remove_dir_all(&dir);
    Ok(())
}

async fn shutdown_signal() {
    let _ = tokio::signal::ctrl_c().await;
    info!("Shutdown signal received, flushing SQLite...");
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use axum::http::{Request, StatusCode};
    use serde_json::{json, Value};
    use tempfile::tempdir;
    use tower::ServiceExt;

    async fn test_app() -> (axum::Router, Database, tempfile::TempDir) {
        let dir = tempdir().unwrap();
        let cfg = Config {
            config_path: dir.path().to_path_buf(),
            metadata_path: dir.path().join("metadata"),
            rate_limit_auth_max: 3,
            ..Default::default()
        };
        let db = Database::open(&cfg.db_path(), &cfg.sqlite).await.unwrap();
        let (st, socket_layer) = state::AppState::new(cfg, db.clone()).await.unwrap();
        (routes::build_router(st, socket_layer), db, dir)
    }

    async fn body_json(resp: axum::response::Response) -> Value {
        let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
            .await
            .unwrap();
        serde_json::from_slice(&bytes).unwrap()
    }

    #[tokio::test]
    async fn end_to_end_init_login_refresh_rbac_and_ratings() {
        let (app, db, _dir) = test_app().await;

        // 1. Status before init
        let res = app
            .clone()
            .oneshot(Request::get("/status").body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::OK);
        let status = body_json(res).await;
        assert_eq!(status["isInit"], false);

        // 2. Init root user
        let res = app
            .clone()
            .oneshot(
                Request::post("/init")
                    .header("content-type", "application/json")
                    .body(Body::from(
                        json!({ "newRoot": { "username": "root", "password": "secret" } })
                            .to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::OK);

        // 3. Login & obtain JWT + refresh token
        let res = app
            .clone()
            .oneshot(
                Request::post("/login")
                    .header("content-type", "application/json")
                    .body(Body::from(
                        json!({ "username": "root", "password": "secret" }).to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::OK);
        let login_json = body_json(res).await;
        let access_token = login_json["accessToken"].as_str().unwrap().to_string();
        let refresh_token = login_json["refreshToken"].as_str().unwrap().to_string();

        // 4. Refresh token rotation works and invalidates old token
        let res = app
            .clone()
            .oneshot(
                Request::post("/auth/refresh")
                    .header("content-type", "application/json")
                    .body(Body::from(
                        json!({ "refreshToken": refresh_token }).to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::OK);
        let refreshed = body_json(res).await;
        assert_ne!(refreshed["refreshToken"].as_str().unwrap(), refresh_token);

        // 5. Create library & book, then set personal rating -> computes serverRating
        let lib = db.create_library("Books", "book", "audible").await.unwrap();
        let book_id = uuid::Uuid::new_v4().to_string();
        let item_id = uuid::Uuid::new_v4().to_string();
        sqlx::query("INSERT INTO books (id, title, explicit, tags, genres, narrators) VALUES (?, 'Dune', 0, '[]', '[\"Sci-Fi\"]', '[\"Scott Brick\"]')")
            .bind(&book_id)
            .execute(db.write_pool())
            .await
            .unwrap();
        sqlx::query("INSERT INTO libraryItems (id, mediaId, mediaType, libraryId, title, extraData) VALUES (?, ?, 'book', ?, 'Dune', '{}')")
            .bind(&item_id)
            .bind(&book_id)
            .bind(&lib.id)
            .execute(db.write_pool())
            .await
            .unwrap();

        let res = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("PATCH")
                    .uri(format!("/api/me/item/{item_id}/rating"))
                    .header("authorization", format!("Bearer {access_token}"))
                    .header("content-type", "application/json")
                    .body(Body::from(json!({ "rating": 5 }).to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::OK);
        let rating_json = body_json(res).await;
        assert_eq!(rating_json["rating"], 5);
        assert_eq!(rating_json["serverRating"]["averageRating"], 5.0);
        assert_eq!(rating_json["serverRating"]["numRatings"], 1);

        // 6. Rate limiter triggers 429 after 3 failed logins
        for _ in 0..3 {
            let r = app
                .clone()
                .oneshot(
                    Request::post("/login")
                        .header("content-type", "application/json")
                        .body(Body::from(
                            json!({ "username": "root", "password": "wrong" }).to_string(),
                        ))
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(r.status(), StatusCode::UNAUTHORIZED);
        }
        let r429 = app
            .clone()
            .oneshot(
                Request::post("/login")
                    .header("content-type", "application/json")
                    .body(Body::from(
                        json!({ "username": "root", "password": "wrong" }).to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(r429.status(), StatusCode::TOO_MANY_REQUESTS);
    }

    #[tokio::test]
    async fn enforces_batch_rbac_expanded_superset_and_html_sanitization() {
        let (app, db, _dir) = test_app().await;

        // Seed admin & restricted non-admin user (no explicit content)
        let root_pash = rustyshelf_auth::hash_password("pass").unwrap();
        let root = db
            .create_user("root", None, &root_pash, "root")
            .await
            .unwrap();
        let limited = db
            .create_user("limited", None, &root_pash, "user")
            .await
            .unwrap();
        sqlx::query("UPDATE users SET permissions = ? WHERE id = ?")
            .bind(
                json!({
                    "accessAllLibraries": true,
                    "accessAllTags": true,
                    "accessExplicitContent": false
                })
                .to_string(),
            )
            .bind(&limited.id)
            .execute(db.write_pool())
            .await
            .unwrap();

        let jwt_secret = db.get_or_init_jwt_secret().await.unwrap();
        let tm = rustyshelf_auth::TokenManager::new(&jwt_secret);
        let root_tok = tm.generate_access_token(&root.id, &root.username).unwrap();
        let limited_tok = tm
            .generate_access_token(&limited.id, &limited.username)
            .unwrap();

        let lib = db.create_library("Books", "book", "audible").await.unwrap();
        let book_id = uuid::Uuid::new_v4().to_string();
        let item_id = uuid::Uuid::new_v4().to_string();
        let author_id = uuid::Uuid::new_v4().to_string();
        sqlx::query("INSERT INTO authors (id, name, libraryId) VALUES (?, 'Frank Herbert', ?)")
            .bind(&author_id)
            .bind(&lib.id)
            .execute(db.write_pool())
            .await
            .unwrap();
        sqlx::query("INSERT INTO books (id, title, explicit, tags, genres, narrators) VALUES (?, 'Explicit Book', 1, '[]', '[\"Sci-Fi\"]', '[\"Narrator\"]')")
            .bind(&book_id)
            .execute(db.write_pool())
            .await
            .unwrap();
        sqlx::query("INSERT INTO libraryItems (id, mediaId, mediaType, libraryId, title, extraData) VALUES (?, ?, 'book', ?, 'Explicit Book', '{}')")
            .bind(&item_id)
            .bind(&book_id)
            .bind(&lib.id)
            .execute(db.write_pool())
            .await
            .unwrap();

        // Batch get returns 403 for restricted user on explicit item
        let res403 = app
            .clone()
            .oneshot(
                Request::post("/api/items/batch/get")
                    .header("authorization", format!("Bearer {limited_tok}"))
                    .header("content-type", "application/json")
                    .body(Body::from(
                        json!({ "libraryItemIds": [item_id] }).to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res403.status(), StatusCode::FORBIDDEN);

        // Expanded item is a strict superset of minified item keys
        let min_res = app
            .clone()
            .oneshot(
                Request::get(format!("/api/libraries/{}/items", lib.id))
                    .header("authorization", format!("Bearer {root_tok}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        let min_json = body_json(min_res).await;
        let min_obj = min_json["results"][0].as_object().unwrap();

        let exp_res = app
            .clone()
            .oneshot(
                Request::get(format!("/api/items/{item_id}"))
                    .header("authorization", format!("Bearer {root_tok}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(exp_res.status(), StatusCode::OK);
        let exp_json = body_json(exp_res).await;
        let exp_obj = exp_json.as_object().unwrap();
        for key in min_obj.keys() {
            assert!(
                exp_obj.contains_key(key),
                "Expanded item missing minified key: {key}"
            );
        }

        // Author PATCH sanitizes XSS script tags
        let auth_res = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("PATCH")
                    .uri(format!("/api/authors/{author_id}"))
                    .header("authorization", format!("Bearer {root_tok}"))
                    .header("content-type", "application/json")
                    .body(Body::from(
                        json!({ "description": "<p>Legend</p><script>evil()</script>" })
                            .to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(auth_res.status(), StatusCode::OK);
        let auth_json = body_json(auth_res).await;
        let desc = auth_json["author"]["description"].as_str().unwrap();
        assert!(desc.contains("<p>Legend</p>"));
        assert!(!desc.contains("<script>"));

        // Personalized shelves, filterdata, search, stats all return 200
        for path in [
            format!("/api/libraries/{}/personalized", lib.id),
            format!("/api/libraries/{}/filterdata", lib.id),
            format!("/api/libraries/{}/search?q=Explicit", lib.id),
            format!("/api/libraries/{}/stats", lib.id),
            format!("/api/libraries/{}/series", lib.id),
        ] {
            let r = app
                .clone()
                .oneshot(
                    Request::get(&path)
                        .header("authorization", format!("Bearer {root_tok}"))
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(r.status(), StatusCode::OK, "Failed on {path}");
        }
    }

    #[tokio::test]
    async fn streams_direct_play_range_syncs_progress_and_creates_backup() {
        let (app, db, dir) = test_app().await;
        let root_pash = rustyshelf_auth::hash_password("pass").unwrap();
        let root = db
            .create_user("root", None, &root_pash, "root")
            .await
            .unwrap();
        let jwt_secret = db.get_or_init_jwt_secret().await.unwrap();
        let tm = rustyshelf_auth::TokenManager::new(&jwt_secret);
        let tok = tm.generate_access_token(&root.id, &root.username).unwrap();

        // Write a mock audio track file on disk
        let audio_file = dir.path().join("chapter1.mp3");
        std::fs::write(&audio_file, b"AUDIO_BYTES_0123456789").unwrap();

        let lib = db.create_library("Books", "book", "audible").await.unwrap();
        let book_id = uuid::Uuid::new_v4().to_string();
        let item_id = uuid::Uuid::new_v4().to_string();
        let audio_files = json!([{
            "index": 1,
            "duration": 120.0,
            "exclude": false,
            "metadata": {
                "filename": "chapter1.mp3",
                "path": audio_file.to_string_lossy()
            }
        }]);
        sqlx::query("INSERT INTO books (id, title, duration, explicit, tags, genres, narrators, audioFiles) VALUES (?, 'Stream Book', 120.0, 0, '[]', '[]', '[]', ?)")
            .bind(&book_id)
            .bind(audio_files.to_string())
            .execute(db.write_pool())
            .await
            .unwrap();
        sqlx::query("INSERT INTO libraryItems (id, mediaId, mediaType, libraryId, title, extraData) VALUES (?, ?, 'book', ?, 'Stream Book', '{}')")
            .bind(&item_id)
            .bind(&book_id)
            .bind(&lib.id)
            .execute(db.write_pool())
            .await
            .unwrap();

        // 1. Open playback session
        let play_res = app
            .clone()
            .oneshot(
                Request::post(format!("/api/items/{item_id}/play"))
                    .header("authorization", format!("Bearer {tok}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(play_res.status(), StatusCode::OK);
        let sess = body_json(play_res).await;
        let sid = sess["id"].as_str().unwrap();
        let track_url = sess["audioTracks"][0]["contentUrl"].as_str().unwrap();

        // 2. Zero-DB HTTP 206 Range stream
        let range_res = app
            .clone()
            .oneshot(
                Request::get(track_url)
                    .header("range", "bytes=6-10")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(range_res.status(), StatusCode::PARTIAL_CONTENT);
        let bytes = axum::body::to_bytes(range_res.into_body(), 1024)
            .await
            .unwrap();
        assert_eq!(&bytes[..], b"BYTES");

        // 3. Sync & close session
        let sync_res = app
            .clone()
            .oneshot(
                Request::post(format!("/api/session/{sid}/sync"))
                    .header("authorization", format!("Bearer {tok}"))
                    .header("content-type", "application/json")
                    .body(Body::from(
                        json!({ "currentTime": 45.0, "timeListened": 15.0 }).to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(sync_res.status(), StatusCode::OK);

        let close_res = app
            .clone()
            .oneshot(
                Request::post(format!("/api/session/{sid}/close"))
                    .header("authorization", format!("Bearer {tok}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(close_res.status(), StatusCode::OK);

        // 4. Create & list backup
        let bak_res = app
            .clone()
            .oneshot(
                Request::post("/api/backups")
                    .header("authorization", format!("Bearer {tok}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(bak_res.status(), StatusCode::OK);
    }

    #[tokio::test]
    async fn handles_multipart_upload_public_shares_oidc_and_custom_providers() {
        let (app, db, dir) = test_app().await;
        let root_pash = rustyshelf_auth::hash_password("pass").unwrap();
        let root = db
            .create_user("root", None, &root_pash, "root")
            .await
            .unwrap();
        let jwt_secret = db.get_or_init_jwt_secret().await.unwrap();
        let tm = rustyshelf_auth::TokenManager::new(&jwt_secret);
        let tok = tm.generate_access_token(&root.id, &root.username).unwrap();

        // 1. Multipart upload into a real library folder
        let books_dir = dir.path().join("audiobooks");
        std::fs::create_dir_all(&books_dir).unwrap();
        let lib = db.create_library("Books", "book", "audible").await.unwrap();
        let folder_id = uuid::Uuid::new_v4().to_string();
        sqlx::query("INSERT INTO libraryFolders (id, path, libraryId) VALUES (?, ?, ?)")
            .bind(&folder_id)
            .bind(books_dir.to_string_lossy().to_string())
            .bind(&lib.id)
            .execute(db.write_pool())
            .await
            .unwrap();

        let boundary = "----RustyShelfTestBoundary";
        let multipart_body = format!(
            "--{b}\r\nContent-Disposition: form-data; name=\"library\"\r\n\r\n{lib_id}\r\n\
             --{b}\r\nContent-Disposition: form-data; name=\"folder\"\r\n\r\n{folder_id}\r\n\
             --{b}\r\nContent-Disposition: form-data; name=\"title\"\r\n\r\nFoundation\r\n\
             --{b}\r\nContent-Disposition: form-data; name=\"author\"\r\n\r\nIsaac Asimov\r\n\
             --{b}\r\nContent-Disposition: form-data; name=\"0\"; filename=\"part1.mp3\"\r\nContent-Type: audio/mpeg\r\n\r\nFAKE_MP3_PAYLOAD_123456\r\n\
             --{b}--\r\n",
            b = boundary,
            lib_id = lib.id,
            folder_id = folder_id
        );
        let upload_res = app
            .clone()
            .oneshot(
                Request::post("/api/upload")
                    .header("authorization", format!("Bearer {tok}"))
                    .header(
                        "content-type",
                        format!("multipart/form-data; boundary={boundary}"),
                    )
                    .body(Body::from(multipart_body))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(upload_res.status(), StatusCode::OK);
        let upload_json = body_json(upload_res).await;
        assert_eq!(upload_json["success"], true);
        assert!(books_dir
            .join("Isaac Asimov")
            .join("Foundation")
            .join("part1.mp3")
            .exists());

        // 2. Public share with password + HTTP 206 track stream + download gating
        let audio_file = books_dir
            .join("Isaac Asimov")
            .join("Foundation")
            .join("part1.mp3");
        let book_id = uuid::Uuid::new_v4().to_string();
        let item_id = uuid::Uuid::new_v4().to_string();
        let audio_files = json!([{
            "index": 1,
            "duration": 60.0,
            "exclude": false,
            "metadata": {
                "filename": "part1.mp3",
                "path": audio_file.to_string_lossy()
            }
        }]);
        sqlx::query("INSERT INTO books (id, title, duration, explicit, tags, genres, narrators, audioFiles) VALUES (?, 'Foundation', 60.0, 0, '[]', '[]', '[]', ?)")
            .bind(&book_id)
            .bind(audio_files.to_string())
            .execute(db.write_pool())
            .await
            .unwrap();
        sqlx::query("INSERT INTO libraryItems (id, mediaId, mediaType, libraryId, title, extraData) VALUES (?, ?, 'book', ?, 'Foundation', '{}')")
            .bind(&item_id)
            .bind(&book_id)
            .bind(&lib.id)
            .execute(db.write_pool())
            .await
            .unwrap();

        let open_share_res = app
            .clone()
            .oneshot(
                Request::post("/api/share/open")
                    .header("authorization", format!("Bearer {tok}"))
                    .header("content-type", "application/json")
                    .body(Body::from(
                        json!({
                            "mediaItemId": book_id,
                            "slug": "foundation-preview",
                            "password": "seldon",
                            "isDownloadable": false
                        })
                        .to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(open_share_res.status(), StatusCode::OK);
        let share_created = body_json(open_share_res).await;
        let share_id = share_created["id"].as_str().unwrap().to_string();

        // Wrong/missing password -> 401
        let unauth_share = app
            .clone()
            .oneshot(
                Request::get("/public/share/foundation-preview")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(unauth_share.status(), StatusCode::UNAUTHORIZED);

        // Correct password -> 200
        let ok_share = app
            .clone()
            .oneshot(
                Request::get("/public/share/foundation-preview")
                    .header("x-share-password", "seldon")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(ok_share.status(), StatusCode::OK);

        // Range stream on shared track -> 206
        let track_res = app
            .clone()
            .oneshot(
                Request::get("/public/share/foundation-preview/track/1?password=seldon")
                    .header("range", "bytes=0-7")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(track_res.status(), StatusCode::PARTIAL_CONTENT);

        // Download disabled -> 403
        let dl_res = app
            .clone()
            .oneshot(
                Request::get("/public/share/foundation-preview/download?password=seldon")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(dl_res.status(), StatusCode::FORBIDDEN);

        // Delete share -> 200
        let del_share = app
            .clone()
            .oneshot(
                Request::delete(format!("/api/share/{share_id}"))
                    .header("authorization", format!("Bearer {tok}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(del_share.status(), StatusCode::OK);

        // 3. OIDC open-redirect protection + PKCE authorize redirect
        let oidc_settings = json!({
            "authActiveAuthMethods": ["local", "openid"],
            "authOpenIDAuthorizationURL": "https://idp.example.com/authorize",
            "authOpenIDTokenURL": "https://idp.example.com/token",
            "authOpenIDClientID": "rustyshelf-client",
            "authOpenIDMobileRedirectURIs": ["audiobookshelf://oauth"]
        });
        sqlx::query("INSERT OR REPLACE INTO settings (key, value) VALUES ('server-settings', ?)")
            .bind(oidc_settings.to_string())
            .execute(db.write_pool())
            .await
            .unwrap();

        // Cross-origin callback rejected (400)
        let bad_oidc = app
            .clone()
            .oneshot(
                Request::get("/auth/openid?callback=https://evil.attacker.com/steal")
                    .header("host", "books.local")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(bad_oidc.status(), StatusCode::BAD_REQUEST);

        // Same-origin callback accepted -> 307 redirect to IdP with PKCE S256
        let good_oidc = app
            .clone()
            .oneshot(
                Request::get("/auth/openid?callback=/library")
                    .header("host", "books.local")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(good_oidc.status(), StatusCode::TEMPORARY_REDIRECT);
        let loc = good_oidc
            .headers()
            .get("location")
            .unwrap()
            .to_str()
            .unwrap();
        assert!(loc.starts_with("https://idp.example.com/authorize?"));
        assert!(loc.contains("code_challenge_method=S256"));

        // Invalid OIDC callback state rejected (400)
        let bad_cb = app
            .clone()
            .oneshot(
                Request::get("/auth/openid/callback?code=abc&state=bogus")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(bad_cb.status(), StatusCode::BAD_REQUEST);

        // 4. Custom Metadata Provider CRUD
        let create_prov = app
            .clone()
            .oneshot(
                Request::post("/api/custom-metadata-providers")
                    .header("authorization", format!("Bearer {tok}"))
                    .header("content-type", "application/json")
                    .body(Body::from(
                        json!({
                            "name": "My Book Meta",
                            "url": "https://meta.example.com"
                        })
                        .to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(create_prov.status(), StatusCode::OK);
        let prov_json = body_json(create_prov).await;
        let prov_id = prov_json["provider"]["id"].as_str().unwrap().to_string();
        assert_eq!(prov_json["provider"]["slug"], "custom-my-book-meta");

        let del_prov = app
            .clone()
            .oneshot(
                Request::delete(format!("/api/custom-metadata-providers/{prov_id}"))
                    .header("authorization", format!("Bearer {tok}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(del_prov.status(), StatusCode::OK);

        // 5. Notifications & Email Settings CRUD
        let notif_get = app
            .clone()
            .oneshot(
                Request::get("/api/notifications")
                    .header("authorization", format!("Bearer {tok}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(notif_get.status(), StatusCode::OK);
        let notif_json = body_json(notif_get).await;
        assert!(!notif_json["data"]["events"].as_array().unwrap().is_empty());

        let create_rule = app
            .clone()
            .oneshot(
                Request::post("/api/notifications")
                    .header("authorization", format!("Bearer {tok}"))
                    .header("content-type", "application/json")
                    .body(Body::from(
                        json!({
                            "eventName": "onBookFinished",
                            "urls": ["https://discord.com/api/webhooks/123/abc"],
                            "titleTemplate": "{{username}} finished {{mediaTitle}}",
                            "bodyTemplate": "Done!"
                        })
                        .to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(create_rule.status(), StatusCode::OK);
        let rule_id = body_json(create_rule).await["notification"]["id"]
            .as_str()
            .unwrap()
            .to_string();

        let del_rule = app
            .clone()
            .oneshot(
                Request::delete(format!("/api/notifications/{rule_id}"))
                    .header("authorization", format!("Bearer {tok}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(del_rule.status(), StatusCode::OK);

        let patch_email = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("PATCH")
                    .uri("/api/emails/settings")
                    .header("authorization", format!("Bearer {tok}"))
                    .header("content-type", "application/json")
                    .body(Body::from(
                        json!({
                            "host": "smtp.example.com",
                            "port": 587,
                            "fromAddress": "books@example.com"
                        })
                        .to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(patch_email.status(), StatusCode::OK);
        let email_json = body_json(patch_email).await;
        assert_eq!(email_json["settings"]["host"], "smtp.example.com");

        // 6. Audio Tools tasks endpoint
        let tasks_res = app
            .clone()
            .oneshot(
                Request::get("/api/tasks")
                    .header("authorization", format!("Bearer {tok}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(tasks_res.status(), StatusCode::OK);
        let tasks_json = body_json(tasks_res).await;
        assert!(tasks_json["tasks"].is_array());

        // 7. Open RSS Feed -> Public RSS XML -> Close Feed
        let open_feed = app
            .clone()
            .oneshot(
                Request::post(format!("/api/feeds/item/{item_id}/open"))
                    .header("authorization", format!("Bearer {tok}"))
                    .header("content-type", "application/json")
                    .body(Body::from(
                        json!({
                            "serverAddress": "https://books.example.com",
                            "slug": "foundation-rss",
                            "metadataDetails": { "preventIndexing": true }
                        })
                        .to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(open_feed.status(), StatusCode::OK);
        let feed_json = body_json(open_feed).await;
        let feed_id = feed_json["feed"]["id"].as_str().unwrap().to_string();

        let rss_res = app
            .clone()
            .oneshot(
                Request::get("/feed/foundation-rss")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(rss_res.status(), StatusCode::OK);
        let rss_bytes = axum::body::to_bytes(rss_res.into_body(), 65536)
            .await
            .unwrap();
        let rss_xml = String::from_utf8(rss_bytes.to_vec()).unwrap();
        assert!(rss_xml.contains("<rss version=\"2.0\""));
        assert!(rss_xml.contains("<itunes:block>yes</itunes:block>"));
        assert!(rss_xml.contains("Foundation - Part 1"));

        let close_feed = app
            .clone()
            .oneshot(
                Request::post(format!("/api/feeds/{feed_id}/close"))
                    .header("authorization", format!("Bearer {tok}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(close_feed.status(), StatusCode::OK);
    }

    #[tokio::test]
    async fn socketio_intercepts_before_spa_fallback() {
        let dir = tempdir().unwrap();
        let web_dir = dir.path().join("web");
        std::fs::create_dir_all(&web_dir).unwrap();
        std::fs::write(web_dir.join("200.html"), "<html>SPA</html>").unwrap();

        let cfg = Config {
            config_path: dir.path().to_path_buf(),
            metadata_path: dir.path().join("metadata"),
            web_dist_path: Some(web_dir),
            ..Default::default()
        };
        let db = Database::open(&cfg.db_path(), &cfg.sqlite).await.unwrap();
        let (st, socket_layer) = state::AppState::new(cfg, db).await.unwrap();
        let app = routes::build_router(st, socket_layer);

        // Engine.IO v4 polling handshake must hit socketioxide, NOT ServeDir 200.html
        let res = app
            .clone()
            .oneshot(
                Request::get("/socket.io/?EIO=4&transport=polling")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::OK);
        let body = String::from_utf8(
            axum::body::to_bytes(res.into_body(), 4096)
                .await
                .unwrap()
                .to_vec(),
        )
        .unwrap();
        assert!(
            body.contains("\"sid\":"),
            "Expected Engine.IO handshake, got: {body}"
        );
        assert!(!body.contains("<html>SPA</html>"));
    }

    #[tokio::test]
    async fn scans_books_with_covers_authors_series_tasks_and_logger_data() {
        let (app, db, dir) = test_app().await;
        let root_pash = rustyshelf_auth::hash_password("pass").unwrap();
        let root = db
            .create_user("root", None, &root_pash, "root")
            .await
            .unwrap();
        let jwt_secret = db.get_or_init_jwt_secret().await.unwrap();
        let tm = rustyshelf_auth::TokenManager::new(&jwt_secret);
        let tok = tm.generate_access_token(&root.id, &root.username).unwrap();

        let lib_root = dir.path().join("audiobooks");
        let book_dir = lib_root
            .join("Brandon Sanderson")
            .join("Stormlight Archive")
            .join("The Way of Kings");
        std::fs::create_dir_all(&book_dir).unwrap();
        std::fs::write(book_dir.join("part1.mp3"), b"FAKE_MP3_BYTES").unwrap();
        std::fs::write(
            book_dir.join("cover.jpg"),
            b"\xFF\xD8\xFF\xE0FAKE_JPEG_COVER_BYTES",
        )
        .unwrap();
        std::fs::write(
            book_dir.join("metadata.json"),
            json!({
                "title": "The Way of Kings",
                "authors": ["Brandon Sanderson"],
                "narrators": ["Michael Kramer", "Kate Reading"],
                "series": ["Stormlight Archive #1"],
                "genres": ["Fantasy"],
                "publishedYear": "2010"
            })
            .to_string(),
        )
        .unwrap();

        let create_lib = app
            .clone()
            .oneshot(
                Request::post("/api/libraries")
                    .header("authorization", format!("Bearer {tok}"))
                    .header("content-type", "application/json")
                    .body(Body::from(
                        json!({
                            "name": "Audiobooks",
                            "mediaType": "book",
                            "provider": "audible",
                            "folders": [{ "fullPath": lib_root.to_string_lossy() }]
                        })
                        .to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(create_lib.status(), StatusCode::OK);
        let lib_json = body_json(create_lib).await;
        let lib_id = lib_json["id"].as_str().unwrap().to_string();
        assert_eq!(lib_json["folders"].as_array().unwrap().len(), 1);

        let scan_res = app
            .clone()
            .oneshot(
                Request::post(format!("/api/libraries/{lib_id}/scan"))
                    .header("authorization", format!("Bearer {tok}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(scan_res.status(), StatusCode::OK);

        let mut finished = false;
        for _ in 0..40 {
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
            let t_res = app
                .clone()
                .oneshot(
                    Request::get("/api/tasks")
                        .header("authorization", format!("Bearer {tok}"))
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            let t_json = body_json(t_res).await;
            if let Some(arr) = t_json["tasks"].as_array() {
                if arr
                    .iter()
                    .any(|t| t["action"] == "library-scan" && t["isFinished"] == true)
                {
                    finished = true;
                    break;
                }
            }
        }
        assert!(finished, "Expected library-scan task to complete");

        let items_res = app
            .clone()
            .oneshot(
                Request::get(format!("/api/libraries/{lib_id}/items?limit=0"))
                    .header("authorization", format!("Bearer {tok}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(items_res.status(), StatusCode::OK);
        let items_json = body_json(items_res).await;
        assert_eq!(items_json["total"], 1);
        let item = &items_json["results"][0];
        let item_id = item["id"].as_str().unwrap();
        assert!(item["media"]["coverPath"].as_str().is_some());
        assert!(item["updatedAt"].is_i64());

        let cover_res = app
            .clone()
            .oneshot(
                Request::get(format!("/api/items/{item_id}/cover"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(cover_res.status(), StatusCode::OK);

        let auth_res = app
            .clone()
            .oneshot(
                Request::get(format!("/api/libraries/{lib_id}/authors"))
                    .header("authorization", format!("Bearer {tok}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        let auth_json = body_json(auth_res).await;
        assert_eq!(auth_json["total"], 1);
        assert_eq!(auth_json["results"][0]["name"], "Brandon Sanderson");
        assert_eq!(auth_json["results"][0]["numBooks"], 1);

        let series_res = app
            .clone()
            .oneshot(
                Request::get(format!("/api/libraries/{lib_id}/series"))
                    .header("authorization", format!("Bearer {tok}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        let series_json = body_json(series_res).await;
        assert_eq!(series_json["total"], 1);
        assert_eq!(series_json["results"][0]["name"], "Stormlight Archive");

        let log_res = app
            .clone()
            .oneshot(
                Request::get("/api/logger-data")
                    .header("authorization", format!("Bearer {tok}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(log_res.status(), StatusCode::OK);
        let log_json = body_json(log_res).await;
        assert!(log_json["currentDailyLogs"].is_array());
    }
}
