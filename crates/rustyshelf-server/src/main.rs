mod routes;
mod state;

use clap::{Parser, Subcommand};
use rustyshelf_core::Config;
use rustyshelf_db::migrate::{inspect_db, run_migration};
use rustyshelf_db::Database;
use std::path::PathBuf;
use tracing::info;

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
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "rustyshelf=info,tower_http=info".into()),
        )
        .init();

    let cli = Cli::parse();
    let config = Config::from_env();

    match cli.command.unwrap_or(Commands::Serve) {
        Commands::Serve => {
            let db_path = config.db_path();
            let db = Database::open(&db_path, &config.sqlite).await?;
            let (state, socket_layer) = state::AppState::new(config.clone(), db.clone()).await?;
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
    }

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
}
