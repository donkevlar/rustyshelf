use crate::state::{AdminUser, ApiError, AppState, AuthUser};
use axum::extract::{DefaultBodyLimit, Multipart, Path, Query, State};
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, patch, post};
use axum::{Json, Router};
use chrono::{DateTime, Duration, Utc};
use rustyshelf_auth::tokens::REFRESH_TOKEN_TTL_DAYS;
use rustyshelf_auth::{hash_password, verify_password, TokenManager};
use rustyshelf_core::models::{SERVER_VERSION, UPSTREAM_COMPAT_VERSION};
use rustyshelf_core::rbac::AccessCheckItem;
use rustyshelf_core::validation::normalize_asin;
use rustyshelf_core::AppError;
use rustyshelf_epub3::{
    create_audio_stripped_epub, extract_audio_track_to_file, parse_epub3_media_overlays,
};
use rustyshelf_media::range::mime_from_path;
use rustyshelf_media::{
    extract_embedded_cover, serve_file_range, ActivePlaybackSession, AudioToolTask, AudioTrackEntry,
};
use rustyshelf_notify::{fetch_audible_ratings_batch, fetch_audible_reviews};
use rustyshelf_realtime::SocketIoLayer;
use rustyshelf_scanner::path_safety::{to_posix_string, verify_canonical_containment};
use rustyshelf_scanner::{
    create_backup, list_backups, scan_book_library_folder_with_progress, scan_epub3_folders,
    BookScanOptions,
};
use serde::Deserialize;
use serde_json::{json, Value};
use sqlx::Row;
use std::path::PathBuf;
use tower_http::cors::{Any, CorsLayer};
use tower_http::services::{ServeDir, ServeFile};

pub fn build_router(state: AppState, socket_layer: SocketIoLayer) -> Router {
    let api_router = Router::new()
        .route("/authorize", post(authorize_user))
        .route("/me", get(get_me))
        .route("/me/password", patch(change_my_password))
        .route("/me/sessions", get(list_my_sessions))
        .route("/me/sessions/{id}", delete(delete_my_session))
        .route("/me/progress", get(get_my_progress))
        .route("/me/progress/{id}", patch(upsert_my_progress))
        .route("/me/item/{id}/rating", patch(update_my_book_rating))
        .route(
            "/me/libraries/{id}/home-shelves",
            patch(update_my_home_shelves),
        )
        .route("/me/branding", patch(crate::admin_api::update_my_branding))
        .route(
            "/me/listening-stats",
            get(crate::admin_api::get_my_listening_stats),
        )
        .route(
            "/stats/year/{year}",
            get(crate::admin_api::get_my_year_stats),
        )
        .route("/filesystem", get(crate::admin_api::browse_filesystem))
        .route("/tags", get(crate::admin_api::list_all_tags))
        .route("/settings", patch(crate::admin_api::update_server_settings))
        .route(
            "/settings/branding/icon",
            post(upload_branding_icon).delete(delete_branding_icon),
        )
        .route(
            "/auth-settings",
            get(crate::admin_api::get_auth_settings).patch(crate::admin_api::update_auth_settings),
        )
        .route("/users", get(list_users).post(create_user))
        .route(
            "/users/{id}",
            get(crate::admin_api::get_user_by_id)
                .patch(crate::admin_api::update_user_by_id)
                .delete(crate::admin_api::delete_user_by_id),
        )
        .route(
            "/users/{id}/openid-unlink",
            patch(crate::admin_api::unlink_user_openid),
        )
        .route(
            "/users/{id}/listening-sessions",
            get(crate::admin_api::get_user_listening_sessions),
        )
        .route("/sessions", get(crate::admin_api::list_all_sessions))
        .route("/sessions/open", get(crate::admin_api::list_open_sessions))
        .route("/libraries", get(list_libraries).post(create_library))
        .route(
            "/libraries/order",
            post(crate::admin_api::reorder_libraries),
        )
        .route(
            "/libraries/{id}",
            get(get_library)
                .patch(update_library)
                .delete(crate::admin_api::delete_library),
        )
        .route("/libraries/{id}/scan", post(scan_library))
        .route("/libraries/{id}/epub3/scan", post(scan_library_epub3))
        .route("/libraries/{id}/epub3/files", get(list_library_epub3_files))
        .route(
            "/libraries/{id}/audible-ratings/sync",
            post(sync_library_audible_ratings),
        )
        .route("/libraries/{id}/download", post(download_multiple_items))
        .route("/libraries/{id}/items", get(get_library_items))
        .route(
            "/libraries/{id}/personalized",
            get(get_library_personalized),
        )
        .route("/libraries/{id}/authors", get(get_library_authors))
        .route("/libraries/{id}/narrators", get(get_library_narrators))
        .route("/libraries/{id}/series", get(get_library_series))
        .route("/libraries/{id}/filterdata", get(get_library_filter_data))
        .route("/libraries/{id}/search", get(search_library))
        .route("/libraries/{id}/stats", get(get_library_stats))
        .route("/libraries/{id}/collections", get(get_library_collections))
        .route("/libraries/{id}/playlists", get(get_library_playlists))
        .route("/collections", post(create_collection))
        .route("/playlists", post(create_playlist))
        .route("/items/{id}", get(get_item).delete(delete_item))
        .route(
            "/items/{id}/media",
            patch(crate::admin_api::update_item_media),
        )
        .route(
            "/items/{id}/cover",
            get(get_item_cover).post(crate::admin_api::upload_item_cover),
        )
        .route(
            "/items/{id}/ebook",
            get(crate::admin_api::stream_item_ebook),
        )
        .route(
            "/items/{id}/ebook/{file_id}",
            get(crate::admin_api::stream_item_ebook_by_file_id),
        )
        .route("/items/{id}/download", get(download_item))
        .route("/items/{id}/play", post(play_item))
        .route("/items/{id}/epub3", get(stream_item_epub3))
        .route("/items/{id}/epub3/manifest", get(get_item_epub3_manifest))
        .route(
            "/items/{id}/epub3/audio/{track_index}",
            get(stream_item_epub3_audio),
        )
        .route(
            "/items/{id}/epub3/link",
            post(link_item_epub3).delete(unlink_item_epub3),
        )
        .route("/items/{id}/epub3/sync", patch(update_item_epub3_sync))
        .route("/items/{id}/audible-rating", get(get_item_audible_rating))
        .route("/items/{id}/audible-reviews", get(get_item_audible_reviews))
        .route("/items/batch/get", post(batch_get_items))
        .route("/authors/{id}/image", get(get_author_image))
        .route(
            "/branding/icon",
            post(upload_branding_icon).delete(delete_branding_icon),
        )
        .route("/session/{id}/sync", post(sync_playback_session))
        .route("/session/{id}/close", post(close_playback_session))
        .route("/session/{id}/track/{index}", get(stream_session_track))
        .route("/authors/{id}", get(get_author).patch(update_author))
        .route("/backups", get(get_backups).post(run_backup))
        .route(
            "/upload",
            post(crate::upload::handle_upload).layer(DefaultBodyLimit::disable()),
        )
        .route("/share/all", get(crate::shares::list_shares))
        .route("/share/open", post(crate::shares::open_share))
        .route("/share/{id}", delete(crate::shares::close_share))
        .route(
            "/search/books",
            get(crate::metadata_search::search_books_endpoint),
        )
        .route(
            "/search/providers",
            get(crate::admin_api::list_search_providers),
        )
        .route(
            "/search/covers",
            get(crate::metadata_search::search_covers_endpoint),
        )
        .route(
            "/search/authors",
            get(crate::metadata_search::search_authors_endpoint),
        )
        .route(
            "/search/podcasts",
            get(crate::metadata_search::search_podcasts_endpoint),
        )
        .route(
            "/items/{id}/match",
            post(crate::metadata_search::match_item_endpoint),
        )
        .route(
            "/custom-metadata-providers",
            get(crate::metadata_search::list_custom_providers)
                .post(crate::metadata_search::create_custom_provider),
        )
        .route(
            "/custom-metadata-providers/{id}",
            delete(crate::metadata_search::delete_custom_provider),
        )
        .route(
            "/notifications",
            get(crate::notifications::get_notifications)
                .patch(crate::notifications::update_notification_settings)
                .post(crate::notifications::create_notification),
        )
        .route(
            "/notificationdata",
            get(crate::notifications::get_notification_data),
        )
        .route(
            "/notifications/{id}",
            patch(crate::notifications::update_notification_rule)
                .delete(crate::notifications::delete_notification_rule),
        )
        .route(
            "/notifications/{id}/test",
            get(crate::notifications::test_notification_rule),
        )
        .route(
            "/emails/settings",
            get(crate::notifications::get_email_settings)
                .patch(crate::notifications::update_email_settings),
        )
        .route(
            "/emails/test",
            post(crate::notifications::test_email_endpoint),
        )
        .route(
            "/emails/ereader-devices",
            patch(crate::notifications::update_ereader_devices),
        )
        .route(
            "/emails/send-ebook-to-device",
            post(crate::notifications::send_ebook_to_device_endpoint),
        )
        .route(
            "/tools/item/{id}/encode-m4b",
            post(crate::audio_tools::start_encode_m4b)
                .delete(crate::audio_tools::cancel_encode_m4b),
        )
        .route(
            "/tools/item/{id}/embed-metadata",
            post(crate::audio_tools::start_embed_metadata),
        )
        .route("/tools/tasks", get(crate::audio_tools::list_tasks))
        .route("/tasks", get(crate::audio_tools::list_tasks))
        .route("/logger-data", get(crate::logger::get_logger_data))
        .route("/podcasts", post(crate::podcasts::create_podcast_endpoint))
        .route(
            "/podcasts/feed",
            post(crate::podcasts::fetch_podcast_feed_endpoint),
        )
        .route(
            "/podcasts/{id}/checknew",
            get(crate::podcasts::check_new_episodes_endpoint),
        )
        .route(
            "/podcasts/{id}/download-episodes",
            post(crate::podcasts::download_podcast_episodes_endpoint),
        )
        .route(
            "/podcasts/{id}/episode/{episode_id}",
            delete(crate::podcasts::delete_podcast_episode_endpoint),
        )
        .route("/feeds", get(crate::feeds::list_feeds))
        .route("/feeds/item/{id}/open", post(crate::feeds::open_item_feed))
        .route("/feeds/{id}/close", post(crate::feeds::close_feed));

    let mut app = Router::new()
        .route("/ping", get(ping))
        .route("/healthcheck", get(healthcheck))
        .route("/status", get(server_status))
        .route("/init", get(serve_spa_index).post(init_server))
        .route("/login", get(serve_spa_index).post(login))
        .route("/logout", get(serve_spa_index).post(logout))
        .route("/auth/refresh", post(refresh_token))
        .route("/auth/openid", get(crate::oidc::oidc_authorize))
        .route(
            "/auth/openid/config",
            get(crate::admin_api::fetch_oidc_discovery_config),
        )
        .route("/auth/openid/callback", get(crate::oidc::oidc_callback))
        .route(
            "/auth/openid/mobile-redirect",
            get(crate::oidc::oidc_mobile_redirect),
        )
        .route("/public/share/{slug}", get(crate::shares::get_public_share))
        .route(
            "/public/share/{slug}/track/{index}",
            get(crate::shares::stream_public_share_track),
        )
        .route(
            "/public/share/{slug}/cover",
            get(crate::shares::get_public_share_cover),
        )
        .route(
            "/public/share/{slug}/download",
            get(crate::shares::download_public_share),
        )
        .route("/feed/{slug}", get(crate::feeds::get_public_rss_feed))
        .route(
            "/feed/{slug}/item/{episode_id}/{filename}",
            get(crate::feeds::stream_feed_episode),
        )
        .route("/feed/{slug}/cover", get(crate::feeds::get_feed_cover))
        .route("/hls/{stream_id}/{filename}", get(serve_hls_file))
        .route("/public/branding/icon", get(serve_branding_icon))
        .nest("/api", api_router)
        .layer(axum::middleware::from_fn(http_request_logger))
        .layer(DefaultBodyLimit::max(10 * 1024 * 1024));

    if state.config.allow_cors {
        app = app.layer(
            CorsLayer::new()
                .allow_origin(Any)
                .allow_methods(Any)
                .allow_headers(Any),
        );
    }

    if let Some(web_dir) = &state.config.web_dist_path {
        if web_dir.exists() {
            let fallback = web_dir.join("200.html");
            let serve = ServeDir::new(web_dir).fallback(ServeFile::new(fallback));
            app = app.fallback_service(serve);
        }
    }

    // Apply Socket.IO layer AFTER fallback_service so /socket.io is always intercepted
    // before Axum routes or static SPA ServeDir fallback can swallow it.
    app.layer(socket_layer).with_state(state)
}

async fn ping() -> Json<Value> {
    Json(json!({ "success": true }))
}

async fn http_request_logger(
    req: axum::http::Request<axum::body::Body>,
    next: axum::middleware::Next,
) -> Response {
    let method = req.method().clone();
    let path = req.uri().path().to_string();
    let start = std::time::Instant::now();
    let resp = next.run(req).await;
    let status = resp.status().as_u16();
    let elapsed_ms = start.elapsed().as_secs_f64() * 1000.0;

    let is_static_asset = path.starts_with("/_nuxt/")
        || path.ends_with(".js")
        || path.ends_with(".css")
        || path.ends_with(".svg")
        || path.ends_with(".png")
        || path.ends_with(".ico")
        || path.ends_with(".woff2");

    if status >= 500 {
        tracing::error!(%method, %path, status, elapsed_ms = format!("{elapsed_ms:.1}"), "HTTP request failed");
    } else if status >= 400 && path != "/api/authorize" {
        tracing::warn!(%method, %path, status, elapsed_ms = format!("{elapsed_ms:.1}"), "HTTP client error");
    } else if !is_static_asset
        && path != "/ping"
        && path != "/healthcheck"
        && !path.ends_with("/cover")
    {
        tracing::info!(%method, %path, status, elapsed_ms = format!("{elapsed_ms:.1}"), "HTTP request");
    }
    resp
}

async fn serve_spa_index(State(state): State<AppState>) -> Result<Response, ApiError> {
    if let Some(web_dir) = &state.config.web_dist_path {
        let candidate = {
            let p200 = web_dir.join("200.html");
            if p200.exists() {
                p200
            } else {
                web_dir.join("index.html")
            }
        };
        if let Ok(html) = tokio::fs::read(&candidate).await {
            let mut resp = Response::new(axum::body::Body::from(html));
            resp.headers_mut().insert(
                header::CONTENT_TYPE,
                HeaderValue::from_static("text/html; charset=utf-8"),
            );
            return Ok(resp);
        }
    }
    Err(ApiError(AppError::NotFound(
        "Web UI not bundled".to_string(),
    )))
}

async fn default_server_settings_json(state: &AppState) -> Result<Value, AppError> {
    let mut ss = state
        .db
        .get_setting_json("server-settings")
        .await?
        .unwrap_or_else(|| json!({}));
    if let Some(obj) = ss.as_object_mut() {
        obj.entry("id").or_insert_with(|| json!("server-settings"));
        obj.entry("language").or_insert_with(|| json!("en-us"));
        obj.entry("dateFormat")
            .or_insert_with(|| json!("MM/dd/yyyy"));
        obj.entry("timeFormat").or_insert_with(|| json!("HH:mm"));
        obj.entry("chromecastEnabled")
            .or_insert_with(|| json!(false));
        obj.entry("sortingIgnorePrefix")
            .or_insert_with(|| json!(false));
        obj.entry("bookshelfView").or_insert_with(|| json!(1));
        obj.entry("showAudibleRatings")
            .or_insert_with(|| json!(true));
        obj.entry("logLevel").or_insert_with(|| json!(2));
    }
    Ok(ss)
}

async fn authorize_user(
    State(state): State<AppState>,
    AuthUser(user): AuthUser,
) -> Result<Json<Value>, ApiError> {
    let libs = state.db.list_libraries().await?;
    let default_lib_id = libs
        .into_iter()
        .find(|l| user.can_access_library(&l.id))
        .map(|l| l.id);
    let email_cfg = crate::notifications::load_email_settings(&state).await;
    let browser_user = user.to_browser_json(vec![]);
    Ok(Json(json!({
        "user": browser_user,
        "userDefaultLibraryId": default_lib_id,
        "serverSettings": default_server_settings_json(&state).await?,
        "ereaderDevices": email_cfg.ereader_devices,
        "Source": "rustyshelf",
    })))
}

async fn healthcheck() -> StatusCode {
    StatusCode::OK
}

async fn server_status(State(state): State<AppState>) -> Result<Json<Value>, ApiError> {
    let user_count = state.db.count_users().await?;
    let branding = state.db.get_branding().await?;
    let oidc_cfg = crate::oidc::load_oidc_settings(&state).await;
    let mut auth_methods = vec!["local"];
    if oidc_cfg.enabled {
        auth_methods.push("openid");
    }
    Ok(Json(json!({
        "app": "rustyshelf",
        "serverVersion": SERVER_VERSION,
        "upstreamCompatVersion": UPSTREAM_COMPAT_VERSION,
        "isInit": user_count > 0,
        "language": "en-us",
        "ConfigPath": state.config.config_path.display().to_string(),
        "MetadataPath": state.config.metadata_path.display().to_string(),
        "authMethods": auth_methods,
        "authFormData": {
            "authOpenIDButtonText": oidc_cfg.button_text,
            "authOpenIDAutoLaunch": oidc_cfg.auto_launch,
        },
        "branding": branding
    })))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct InitPayload {
    new_root: NewRootUser,
}

#[derive(Deserialize)]
struct NewRootUser {
    username: String,
    password: String,
}

async fn init_server(
    State(state): State<AppState>,
    Json(payload): Json<InitPayload>,
) -> Result<StatusCode, ApiError> {
    if state.db.count_users().await? > 0 {
        return Err(ApiError(AppError::BadRequest(
            "Server is already initialized".to_string(),
        )));
    }
    let username = payload.new_root.username.trim();
    if username.is_empty() {
        return Err(ApiError(AppError::BadRequest(
            "Root username is required".to_string(),
        )));
    }
    let pash = hash_password(&payload.new_root.password)?;
    state.db.create_user(username, None, &pash, "root").await?;
    Ok(StatusCode::OK)
}

#[derive(Deserialize)]
struct LoginPayload {
    username: String,
    password: String,
}

fn rate_limit_key(headers: &HeaderMap) -> String {
    // Share one bucket across spoofable IP headers unless behind trusted reverse proxy
    let host = headers
        .get("host")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("default");
    format!("auth:{host}")
}

async fn login(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(payload): Json<LoginPayload>,
) -> Result<Response, ApiError> {
    let bucket_key = rate_limit_key(&headers);
    if state.auth_limiter.is_limited(&bucket_key) {
        return Err(ApiError(AppError::TooManyRequests(
            "Too many failed login attempts. Please try again later.".to_string(),
        )));
    }

    let Some(user) = state
        .db
        .find_user_by_username(payload.username.trim())
        .await?
    else {
        state.auth_limiter.record_failure(&bucket_key);
        return Err(ApiError(AppError::Unauthorized(
            "Invalid username or password".to_string(),
        )));
    };

    if !user.is_active || user.is_locked {
        state.auth_limiter.record_failure(&bucket_key);
        return Err(ApiError(AppError::Unauthorized(
            "User account is inactive or locked".to_string(),
        )));
    }

    let valid = match user.pash.as_deref() {
        Some(hash) if !hash.is_empty() => verify_password(&payload.password, hash),
        _ => payload.password.is_empty(),
    };
    if !valid {
        state.auth_limiter.record_failure(&bucket_key);
        return Err(ApiError(AppError::Unauthorized(
            "Invalid username or password".to_string(),
        )));
    }

    let access_token = state
        .tokens
        .generate_access_token(&user.id, &user.username)?;
    let refresh_token = TokenManager::generate_refresh_token();
    let expires_at = Utc::now() + Duration::days(REFRESH_TOKEN_TTL_DAYS);
    let ua = headers
        .get("user-agent")
        .and_then(|v| v.to_str().ok())
        .map(String::from);

    let session_id = state
        .db
        .create_auth_session(&user.id, &refresh_token, None, ua.as_deref(), expires_at)
        .await?;

    let libs = state.db.list_libraries().await?;
    let default_lib_id = libs
        .into_iter()
        .find(|l| user.can_access_library(&l.id))
        .map(|l| l.id);

    let mut browser_user_val =
        serde_json::to_value(user.to_browser_json(vec![])).unwrap_or_else(|_| json!({}));
    if let Some(obj) = browser_user_val.as_object_mut() {
        obj.insert("token".to_string(), json!(access_token));
        obj.insert("accessToken".to_string(), json!(access_token));
        obj.insert("refreshToken".to_string(), json!(refresh_token));
    }
    let email_cfg = crate::notifications::load_email_settings(&state).await;

    let mut resp = Json(json!({
        "user": browser_user_val,
        "userDefaultLibraryId": default_lib_id,
        "serverSettings": default_server_settings_json(&state).await?,
        "ereaderDevices": email_cfg.ereader_devices,
        "Source": "rustyshelf",
        "accessToken": access_token,
        "refreshToken": refresh_token,
        "sessionId": session_id
    }))
    .into_response();
    if let Ok(cookie) = HeaderValue::from_str(&format!(
        "refresh_token={refresh_token}; Path=/; HttpOnly; SameSite=Lax; Max-Age={}",
        REFRESH_TOKEN_TTL_DAYS * 86400
    )) {
        resp.headers_mut().append(header::SET_COOKIE, cookie);
    }
    Ok(resp)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RefreshPayload {
    refresh_token: String,
}

fn extract_refresh_cookie(headers: &HeaderMap) -> Option<String> {
    let raw = headers.get(header::COOKIE)?.to_str().ok()?;
    for part in raw.split(';') {
        let trimmed = part.trim();
        if let Some(val) = trimmed.strip_prefix("refresh_token=") {
            if !val.is_empty() {
                return Some(val.to_string());
            }
        }
    }
    None
}

async fn refresh_token(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Option<Json<RefreshPayload>>,
) -> Result<Response, ApiError> {
    let bucket_key = rate_limit_key(&headers);
    if state.auth_limiter.is_limited(&bucket_key) {
        return Err(ApiError(AppError::TooManyRequests(
            "Too many authentication attempts. Please try again later.".to_string(),
        )));
    }
    let supplied_token = body
        .map(|Json(p)| p.refresh_token)
        .filter(|s| !s.trim().is_empty())
        .or_else(|| extract_refresh_cookie(&headers))
        .ok_or_else(|| ApiError(AppError::Unauthorized("Missing refresh token".to_string())))?;

    let Some((session_id, user_id, expires_str)) = state
        .db
        .find_session_by_refresh_token(&supplied_token)
        .await?
    else {
        state.auth_limiter.record_failure(&bucket_key);
        return Err(ApiError(AppError::Unauthorized(
            "Invalid refresh token".to_string(),
        )));
    };

    if let Ok(exp) = DateTime::parse_from_rfc3339(&expires_str) {
        if exp < Utc::now() {
            let _ = state
                .db
                .delete_session_for_user(&session_id, &user_id)
                .await;
            return Err(ApiError(AppError::Unauthorized(
                "Refresh token expired".to_string(),
            )));
        }
    }

    let user = state
        .db
        .find_user_by_id(&user_id)
        .await?
        .ok_or_else(|| ApiError(AppError::Unauthorized("User not found".to_string())))?;
    if !user.is_active || user.is_locked {
        return Err(ApiError(AppError::Unauthorized(
            "User account is inactive or locked".to_string(),
        )));
    }

    let new_access = state
        .tokens
        .generate_access_token(&user.id, &user.username)?;
    let new_refresh = TokenManager::generate_refresh_token();
    let new_exp = Utc::now() + Duration::days(REFRESH_TOKEN_TTL_DAYS);

    state
        .db
        .rotate_session_refresh_token(&session_id, &supplied_token, &new_refresh, new_exp)
        .await?;

    let mut browser_user_val =
        serde_json::to_value(user.to_browser_json(vec![])).unwrap_or_else(|_| json!({}));
    if let Some(obj) = browser_user_val.as_object_mut() {
        obj.insert("token".to_string(), json!(new_access));
        obj.insert("accessToken".to_string(), json!(new_access));
        obj.insert("refreshToken".to_string(), json!(new_refresh));
    }

    let mut resp = Json(json!({
        "user": browser_user_val,
        "accessToken": new_access,
        "refreshToken": new_refresh
    }))
    .into_response();
    if let Ok(cookie) = HeaderValue::from_str(&format!(
        "refresh_token={new_refresh}; Path=/; HttpOnly; SameSite=Lax; Max-Age={}",
        REFRESH_TOKEN_TTL_DAYS * 86400
    )) {
        resp.headers_mut().append(header::SET_COOKIE, cookie);
    }
    Ok(resp)
}

async fn logout(
    State(state): State<AppState>,
    AuthUser(user): AuthUser,
    body: Option<Json<RefreshPayload>>,
) -> Result<StatusCode, ApiError> {
    if let Some(Json(payload)) = body {
        if let Some((session_id, _, _)) = state
            .db
            .find_session_by_refresh_token(&payload.refresh_token)
            .await?
        {
            let _ = state
                .db
                .delete_session_for_user(&session_id, &user.id)
                .await;
        }
    }
    Ok(StatusCode::OK)
}

async fn get_me(AuthUser(user): AuthUser) -> Json<Value> {
    Json(serde_json::to_value(user.to_browser_json(vec![])).unwrap_or_else(|_| json!({})))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ChangePasswordPayload {
    password: String,
    new_password: String,
    session_id: Option<String>,
}

async fn change_my_password(
    State(state): State<AppState>,
    AuthUser(user): AuthUser,
    Json(payload): Json<ChangePasswordPayload>,
) -> Result<Json<Value>, ApiError> {
    if state.password_limiter.is_limited(&user.id) {
        return Err(ApiError(AppError::TooManyRequests(
            "Too many failed password attempts".to_string(),
        )));
    }
    if user.is_guest() {
        return Err(ApiError(AppError::Forbidden(
            "Guest users cannot change password".to_string(),
        )));
    }
    let current_ok = match user.pash.as_deref() {
        Some(h) if !h.is_empty() => verify_password(&payload.password, h),
        _ => payload.password.is_empty(),
    };
    if !current_ok {
        state.password_limiter.record_failure(&user.id);
        return Err(ApiError(AppError::Unauthorized(
            "Current password is incorrect".to_string(),
        )));
    }

    let new_pash = hash_password(&payload.new_password)?;
    state.db.update_user_password(&user.id, &new_pash).await?;
    // Keep current session (if provided), invalidate all other sessions
    state
        .db
        .delete_other_sessions_for_user(&user.id, payload.session_id.as_deref())
        .await?;

    Ok(Json(json!({ "success": true })))
}

#[derive(Deserialize)]
struct UpdateRatingPayload {
    rating: Option<Value>,
}

async fn update_my_book_rating(
    State(state): State<AppState>,
    AuthUser(user): AuthUser,
    Path(item_id): Path<String>,
    Json(payload): Json<UpdateRatingPayload>,
) -> Result<Json<Value>, ApiError> {
    let Some((lib_id, explicit, tags)) = state.db.get_library_item_access_info(&item_id).await?
    else {
        return Err(ApiError(AppError::NotFound(
            "Library item not found".to_string(),
        )));
    };
    if !user.can_access_library_item(&AccessCheckItem {
        library_id: &lib_id,
        explicit,
        tags: &tags,
    }) {
        return Err(ApiError(AppError::Forbidden("Forbidden".to_string())));
    }

    let normalized: Option<u8> = match payload.rating {
        None | Some(Value::Null) => None,
        Some(Value::Number(n)) => {
            let v = n.as_u64().ok_or_else(|| {
                ApiError(AppError::BadRequest(
                    "Invalid rating. Must be an integer between 1 and 5, or null to clear."
                        .to_string(),
                ))
            })?;
            if v == 0 {
                None
            } else if (1..=5).contains(&v) {
                Some(v as u8)
            } else {
                return Err(ApiError(AppError::BadRequest(
                    "Invalid rating. Must be an integer between 1 and 5, or null to clear."
                        .to_string(),
                )));
            }
        }
        _ => {
            return Err(ApiError(AppError::BadRequest(
                "Invalid rating. Must be an integer between 1 and 5, or null to clear.".to_string(),
            )))
        }
    };

    let (updated_user, server_rating) = state
        .db
        .set_user_book_rating(&user.id, &item_id, normalized)
        .await?;

    let browser_user =
        serde_json::to_value(updated_user.to_browser_json(vec![])).unwrap_or_else(|_| json!({}));
    state
        .socket
        .client_emitter(&user.id, "user_updated", &browser_user);
    if let Ok(Some(expanded_item)) = state.db.get_item_expanded_by_id(&item_id).await {
        state.socket.emitter("item_updated", &expanded_item);
    }

    Ok(Json(json!({
        "libraryItemId": item_id,
        "rating": normalized,
        "bookRatings": updated_user.book_ratings(),
        "serverRating": server_rating
    })))
}

async fn list_users(
    State(state): State<AppState>,
    AdminUser(_): AdminUser,
) -> Result<Json<Value>, ApiError> {
    let users = state.db.list_users().await?;
    let dtos: Vec<Value> = users
        .iter()
        .map(|u| serde_json::to_value(u.to_browser_json(vec![])).unwrap_or_else(|_| json!({})))
        .collect();
    Ok(Json(json!({ "users": dtos })))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CreateUserPayload {
    username: String,
    password: String,
    #[serde(rename = "type")]
    user_type: Option<String>,
    email: Option<String>,
    is_active: Option<bool>,
    is_locked: Option<bool>,
    permissions: Option<Value>,
    libraries_accessible: Option<Value>,
    item_tags_selected: Option<Value>,
}

async fn create_user(
    State(state): State<AppState>,
    AdminUser(_): AdminUser,
    Json(payload): Json<CreateUserPayload>,
) -> Result<Json<Value>, ApiError> {
    let username = payload.username.trim();
    if username.is_empty() {
        return Err(ApiError(AppError::BadRequest(
            "Username is required".to_string(),
        )));
    }
    let role = payload.user_type.as_deref().unwrap_or("user");
    let pash = hash_password(&payload.password)?;
    let created = state
        .db
        .create_user(username, payload.email.as_deref(), &pash, role)
        .await?;

    if payload.permissions.is_some()
        || payload.libraries_accessible.is_some()
        || payload.item_tags_selected.is_some()
        || payload.is_active.is_some()
        || payload.is_locked.is_some()
    {
        let mut perms_val =
            serde_json::to_value(&created.permissions).unwrap_or_else(|_| json!({}));
        if let (Some(p_obj), Some(in_p)) = (
            perms_val.as_object_mut(),
            payload.permissions.as_ref().and_then(|v| v.as_object()),
        ) {
            for (k, v) in in_p {
                p_obj.insert(k.clone(), v.clone());
            }
        }
        if let Some(libs) = &payload.libraries_accessible {
            if let Some(p_obj) = perms_val.as_object_mut() {
                p_obj.insert("librariesAccessible".to_string(), libs.clone());
            }
        }
        if let Some(tags) = &payload.item_tags_selected {
            if let Some(p_obj) = perms_val.as_object_mut() {
                p_obj.insert("itemTagsSelected".to_string(), tags.clone());
            }
        }
        let is_active = payload.is_active.unwrap_or(true);
        let is_locked = payload.is_locked.unwrap_or(false);
        sqlx::query("UPDATE users SET permissions = ?, isActive = ?, isLocked = ? WHERE id = ?")
            .bind(serde_json::to_string(&perms_val).unwrap_or_else(|_| "{}".into()))
            .bind(if is_active { 1i64 } else { 0i64 })
            .bind(if is_locked { 1i64 } else { 0i64 })
            .bind(&created.id)
            .execute(state.db.write_pool())
            .await
            .map_err(|e| ApiError(AppError::Database(e.to_string())))?;
    }

    let final_user = state
        .db
        .find_user_by_id(&created.id)
        .await?
        .unwrap_or(created);
    let browser_val =
        serde_json::to_value(final_user.to_browser_json(vec![])).unwrap_or_else(|_| json!({}));
    state.socket.admin_emitter("user_added", &browser_val);
    Ok(Json(json!({ "user": browser_val })))
}

async fn list_libraries(
    State(state): State<AppState>,
    AuthUser(user): AuthUser,
) -> Result<Json<Value>, ApiError> {
    let libs: Vec<_> = state
        .db
        .list_libraries()
        .await?
        .into_iter()
        .filter(|l| user.can_access_library(&l.id))
        .collect();
    Ok(Json(json!({ "libraries": libs })))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct LibraryFolderInput {
    id: Option<String>,
    full_path: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CreateLibraryPayload {
    name: String,
    media_type: Option<String>,
    provider: Option<String>,
    icon: Option<String>,
    folders: Option<Vec<LibraryFolderInput>>,
    settings: Option<Value>,
}

async fn create_library(
    State(state): State<AppState>,
    AdminUser(_): AdminUser,
    Json(payload): Json<CreateLibraryPayload>,
) -> Result<Json<Value>, ApiError> {
    let lib = state
        .db
        .create_library(
            payload.name.trim(),
            payload.media_type.as_deref().unwrap_or("book"),
            payload.provider.as_deref().unwrap_or("audible"),
        )
        .await?;

    let now = Utc::now().to_rfc3339();
    if let Some(icon) = payload.icon.as_deref().filter(|s| !s.trim().is_empty()) {
        sqlx::query("UPDATE libraries SET icon = ?, updatedAt = ? WHERE id = ?")
            .bind(icon)
            .bind(&now)
            .bind(&lib.id)
            .execute(state.db.write_pool())
            .await
            .map_err(|e| ApiError(AppError::Database(e.to_string())))?;
    }
    if let Some(settings) = &payload.settings {
        let _ = state
            .db
            .update_library_settings(&lib.id, None, Some(settings))
            .await?;
    }
    if let Some(folders) = &payload.folders {
        for f in folders {
            let fp = f.full_path.trim();
            if fp.is_empty() {
                continue;
            }
            let fid =
                f.id.clone()
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
            sqlx::query(
                "INSERT INTO libraryFolders (id, path, libraryId, createdAt, updatedAt) VALUES (?, ?, ?, ?, ?)",
            )
            .bind(&fid)
            .bind(fp)
            .bind(&lib.id)
            .bind(&now)
            .bind(&now)
            .execute(state.db.write_pool())
            .await
            .map_err(|e| ApiError(AppError::Database(e.to_string())))?;
        }
    }

    let full_lib = state.db.find_library_by_id(&lib.id).await?.unwrap_or(lib);
    let val = serde_json::to_value(&full_lib).unwrap_or_else(|_| json!({}));
    state.socket.emitter("library_added", &val);
    Ok(Json(val))
}

#[derive(Deserialize, Default)]
struct GetLibraryQuery {
    include: Option<String>,
}

async fn get_library(
    State(state): State<AppState>,
    AuthUser(user): AuthUser,
    Path(id): Path<String>,
    Query(query): Query<GetLibraryQuery>,
) -> Result<Json<Value>, ApiError> {
    if !user.can_access_library(&id) {
        return Err(ApiError(AppError::Forbidden("Forbidden".to_string())));
    }
    let lib = state
        .db
        .find_library_by_id(&id)
        .await?
        .ok_or_else(|| ApiError(AppError::NotFound("Library not found".to_string())))?;

    let wants_filterdata = query
        .include
        .as_deref()
        .map(|s| s.split(',').any(|p| p.trim() == "filterdata"))
        .unwrap_or(false);

    if wants_filterdata {
        let filterdata = state.db.get_library_filter_data(&id).await?;
        let issues: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM libraryItems WHERE libraryId = ? AND (isMissing = 1 OR isInvalid = 1)",
        )
        .bind(&id)
        .fetch_one(state.db.read_pool())
        .await
        .unwrap_or(0);
        let num_user_playlists: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM playlists WHERE libraryId = ? AND userId = ?")
                .bind(&id)
                .bind(&user.id)
                .fetch_one(state.db.read_pool())
                .await
                .unwrap_or(0);

        return Ok(Json(json!({
            "library": lib,
            "filterdata": filterdata,
            "issues": issues,
            "numUserPlaylists": num_user_playlists,
        })));
    }

    Ok(Json(
        serde_json::to_value(lib).unwrap_or_else(|_| json!({})),
    ))
}

#[derive(Deserialize)]
struct PageQuery {
    limit: Option<i64>,
    page: Option<i64>,
    filter: Option<String>,
    sort: Option<String>,
    desc: Option<String>,
}

async fn get_library_items(
    State(state): State<AppState>,
    AuthUser(user): AuthUser,
    Path(id): Path<String>,
    Query(q): Query<PageQuery>,
) -> Result<Json<Value>, ApiError> {
    if !user.can_access_library(&id) {
        return Err(ApiError(AppError::Forbidden("Forbidden".to_string())));
    }
    let limit = match q.limit {
        Some(0) => 10_000,
        Some(n) => n.clamp(1, 500),
        None => 50,
    };
    let page = q.page.unwrap_or(0).max(0);
    let offset = page * limit;
    let sort_desc = q
        .desc
        .as_deref()
        .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
        .unwrap_or(false);

    let (results, total) = state
        .db
        .get_library_book_items_filtered(
            &id,
            &user,
            q.filter.as_deref(),
            q.sort.as_deref(),
            sort_desc,
            limit,
            offset,
        )
        .await?;

    Ok(Json(json!({
        "results": results,
        "total": total,
        "limit": limit,
        "page": page
    })))
}

async fn get_library_authors(
    State(state): State<AppState>,
    AuthUser(user): AuthUser,
    Path(id): Path<String>,
    Query(q): Query<PageQuery>,
) -> Result<Json<Value>, ApiError> {
    if !user.can_access_library(&id) {
        return Err(ApiError(AppError::Forbidden("Forbidden".to_string())));
    }
    let limit = match q.limit {
        Some(0) => 10_000,
        Some(n) => n.clamp(1, 500),
        None => 50,
    };
    let page = q.page.unwrap_or(0).max(0);
    let offset = page * limit;

    let (results, total) = state
        .db
        .get_library_authors_paginated(&id, limit, offset)
        .await?;

    Ok(Json(json!({
        "results": results,
        "total": total,
        "limit": limit,
        "page": page
    })))
}

async fn get_library_narrators(
    State(state): State<AppState>,
    AuthUser(user): AuthUser,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    if !user.can_access_library(&id) {
        return Err(ApiError(AppError::Forbidden("Forbidden".to_string())));
    }
    let narrators = state.db.get_library_narrators(&id).await?;
    Ok(Json(json!({ "narrators": narrators })))
}

async fn list_my_sessions(
    State(state): State<AppState>,
    AuthUser(user): AuthUser,
) -> Result<Json<Value>, ApiError> {
    let sessions = state.db.list_active_sessions_for_user(&user.id).await?;
    Ok(Json(json!({
        "total": sessions.len(),
        "sessions": sessions
    })))
}

async fn delete_my_session(
    State(state): State<AppState>,
    AuthUser(user): AuthUser,
    Path(session_id): Path<String>,
) -> Result<StatusCode, ApiError> {
    if user.is_guest() {
        return Err(ApiError(AppError::Forbidden("Forbidden".to_string())));
    }
    let deleted = state
        .db
        .delete_session_for_user(&session_id, &user.id)
        .await?;
    if deleted == 0 {
        return Err(ApiError(AppError::NotFound(
            "Session not found".to_string(),
        )));
    }
    Ok(StatusCode::OK)
}

async fn get_my_progress(
    State(state): State<AppState>,
    AuthUser(user): AuthUser,
) -> Result<Json<Value>, ApiError> {
    let media_progress = state.db.get_user_media_progress(&user.id).await?;
    Ok(Json(json!({ "mediaProgress": media_progress })))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct UpsertProgressPayload {
    duration: Option<f64>,
    current_time: Option<f64>,
    is_finished: Option<bool>,
}

async fn upsert_my_progress(
    State(state): State<AppState>,
    AuthUser(user): AuthUser,
    Path(item_id): Path<String>,
    Json(payload): Json<UpsertProgressPayload>,
) -> Result<StatusCode, ApiError> {
    state
        .db
        .upsert_media_progress(
            &user.id,
            &item_id,
            payload.duration.unwrap_or(0.0),
            payload.current_time.unwrap_or(0.0),
            payload.is_finished.unwrap_or(false),
        )
        .await?;
    Ok(StatusCode::OK)
}

#[derive(Deserialize)]
struct PersonalizedQuery {
    include: Option<String>,
    limit: Option<i64>,
}

async fn get_library_personalized(
    State(state): State<AppState>,
    AuthUser(user): AuthUser,
    Path(id): Path<String>,
    Query(q): Query<PersonalizedQuery>,
) -> Result<Json<Value>, ApiError> {
    if !user.can_access_library(&id) {
        return Err(ApiError(AppError::Forbidden("Forbidden".to_string())));
    }
    let include_collections = q
        .include
        .as_deref()
        .map(|s| s.split(',').any(|p| p.trim() == "collections"))
        .unwrap_or(false);
    let limit = q.limit.unwrap_or(10).clamp(1, 50);
    let shelves = state
        .db
        .get_personalized_shelves_full(&id, &user, include_collections, limit)
        .await?;
    Ok(Json(Value::Array(shelves)))
}

async fn get_library_series(
    State(state): State<AppState>,
    AuthUser(user): AuthUser,
    Path(id): Path<String>,
    Query(q): Query<PageQuery>,
) -> Result<Json<Value>, ApiError> {
    if !user.can_access_library(&id) {
        return Err(ApiError(AppError::Forbidden("Forbidden".to_string())));
    }
    let limit = match q.limit {
        Some(0) => 10_000,
        Some(n) => n.clamp(1, 500),
        None => 50,
    };
    let page = q.page.unwrap_or(0).max(0);
    let (results, total) = state
        .db
        .get_library_series_paginated(&id, limit, page * limit)
        .await?;
    Ok(Json(json!({
        "results": results,
        "total": total,
        "limit": limit,
        "page": page
    })))
}

async fn get_library_filter_data(
    State(state): State<AppState>,
    AuthUser(user): AuthUser,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    if !user.can_access_library(&id) {
        return Err(ApiError(AppError::Forbidden("Forbidden".to_string())));
    }
    Ok(Json(state.db.get_library_filter_data(&id).await?))
}

#[derive(Deserialize)]
struct SearchQuery {
    q: Option<String>,
    limit: Option<i64>,
}

async fn search_library(
    State(state): State<AppState>,
    AuthUser(user): AuthUser,
    Path(id): Path<String>,
    Query(q): Query<SearchQuery>,
) -> Result<Json<Value>, ApiError> {
    if !user.can_access_library(&id) {
        return Err(ApiError(AppError::Forbidden("Forbidden".to_string())));
    }
    let query = q.q.unwrap_or_default();
    let limit = q.limit.unwrap_or(12).clamp(1, 100);
    Ok(Json(state.db.search_library(&id, &query, limit).await?))
}

async fn get_library_stats(
    State(state): State<AppState>,
    AuthUser(user): AuthUser,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    if !user.can_access_library(&id) {
        return Err(ApiError(AppError::Forbidden("Forbidden".to_string())));
    }
    Ok(Json(state.db.get_library_stats(&id).await?))
}

async fn get_library_collections(
    State(state): State<AppState>,
    AuthUser(user): AuthUser,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    if !user.can_access_library(&id) {
        return Err(ApiError(AppError::Forbidden("Forbidden".to_string())));
    }
    let results = state.db.list_collections(&id).await?;
    Ok(Json(json!({ "results": results, "total": results.len() })))
}

async fn get_library_playlists(
    State(state): State<AppState>,
    AuthUser(user): AuthUser,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    if !user.can_access_library(&id) {
        return Err(ApiError(AppError::Forbidden("Forbidden".to_string())));
    }
    let results = state.db.list_playlists(&id, &user.id).await?;
    Ok(Json(json!({ "results": results, "total": results.len() })))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CreateCollectionPayload {
    library_id: String,
    name: String,
    description: Option<String>,
}

async fn create_collection(
    State(state): State<AppState>,
    AdminUser(_): AdminUser,
    Json(payload): Json<CreateCollectionPayload>,
) -> Result<Json<Value>, ApiError> {
    let col = state
        .db
        .create_collection(
            &payload.library_id,
            payload.name.trim(),
            payload.description.as_deref(),
        )
        .await?;
    Ok(Json(col))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CreatePlaylistPayload {
    library_id: String,
    name: String,
    description: Option<String>,
}

async fn create_playlist(
    State(state): State<AppState>,
    AuthUser(user): AuthUser,
    Json(payload): Json<CreatePlaylistPayload>,
) -> Result<Json<Value>, ApiError> {
    if !user.can_access_library(&payload.library_id) {
        return Err(ApiError(AppError::Forbidden("Forbidden".to_string())));
    }
    let pl = state
        .db
        .create_playlist(
            &payload.library_id,
            &user.id,
            payload.name.trim(),
            payload.description.as_deref(),
        )
        .await?;
    Ok(Json(pl))
}

async fn get_item(
    State(state): State<AppState>,
    AuthUser(user): AuthUser,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    let Some((lib_id, explicit, tags)) = state.db.get_library_item_access_info(&id).await? else {
        return Err(ApiError(AppError::NotFound("Item not found".to_string())));
    };
    if !user.can_access_library_item(&AccessCheckItem {
        library_id: &lib_id,
        explicit,
        tags: &tags,
    }) {
        return Err(ApiError(AppError::Forbidden("Forbidden".to_string())));
    }
    let item = state
        .db
        .get_item_expanded_by_id(&id)
        .await?
        .ok_or_else(|| ApiError(AppError::NotFound("Item not found".to_string())))?;
    Ok(Json(item))
}

async fn delete_item(
    State(state): State<AppState>,
    AuthUser(user): AuthUser,
    Path(id): Path<String>,
) -> Result<StatusCode, ApiError> {
    if !user.can_delete() {
        return Err(ApiError(AppError::Forbidden("Forbidden".to_string())));
    }
    let Some((lib_id, explicit, tags)) = state.db.get_library_item_access_info(&id).await? else {
        return Err(ApiError(AppError::NotFound("Item not found".to_string())));
    };
    if !user.can_access_library_item(&AccessCheckItem {
        library_id: &lib_id,
        explicit,
        tags: &tags,
    }) {
        return Err(ApiError(AppError::Forbidden("Forbidden".to_string())));
    }
    state.db.delete_library_item_by_id(&id).await?;
    Ok(StatusCode::OK)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct BatchIdsPayload {
    library_item_ids: Vec<String>,
}

async fn batch_get_items(
    State(state): State<AppState>,
    AuthUser(user): AuthUser,
    Json(payload): Json<BatchIdsPayload>,
) -> Result<Json<Value>, ApiError> {
    let items = state
        .db
        .batch_get_items_for_user(&user, &payload.library_item_ids)
        .await?;
    Ok(Json(json!({ "libraryItems": items })))
}

async fn get_author(
    State(state): State<AppState>,
    AuthUser(_): AuthUser,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    let author = state
        .db
        .get_author_by_id(&id)
        .await?
        .ok_or_else(|| ApiError(AppError::NotFound("Author not found".to_string())))?;
    Ok(Json(author))
}

#[derive(Deserialize)]
struct UpdateAuthorPayload {
    name: Option<String>,
    description: Option<String>,
}

async fn update_author(
    State(state): State<AppState>,
    AuthUser(user): AuthUser,
    Path(id): Path<String>,
    Json(payload): Json<UpdateAuthorPayload>,
) -> Result<Json<Value>, ApiError> {
    if !user.can_update() {
        return Err(ApiError(AppError::Forbidden("Forbidden".to_string())));
    }
    let author = state
        .db
        .update_author_description(&id, payload.name.as_deref(), payload.description.as_deref())
        .await?
        .ok_or_else(|| ApiError(AppError::NotFound("Author not found".to_string())))?;
    Ok(Json(json!({ "author": author, "updated": true })))
}

// ========================
// Phase 2: Playback Sessions, Direct Play Range, HLS, Scanner & Backups
// ========================

async fn play_item(
    State(state): State<AppState>,
    AuthUser(user): AuthUser,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    let Some((lib_id, explicit, tags)) = state.db.get_library_item_access_info(&id).await? else {
        return Err(ApiError(AppError::NotFound("Item not found".to_string())));
    };
    if !user.can_access_library_item(&AccessCheckItem {
        library_id: &lib_id,
        explicit,
        tags: &tags,
    }) {
        return Err(ApiError(AppError::Forbidden("Forbidden".to_string())));
    }

    let item = state
        .db
        .get_item_expanded_by_id(&id)
        .await?
        .ok_or_else(|| ApiError(AppError::NotFound("Item not found".to_string())))?;

    let mut tracks = Vec::new();
    let mut offset = 0.0_f64;
    if let Some(arr) = item["media"]["audioFiles"].as_array() {
        for (i, af) in arr.iter().enumerate() {
            if af["exclude"].as_bool().unwrap_or(false) {
                continue;
            }
            let Some(path_str) = af["metadata"]["path"].as_str() else {
                continue;
            };
            let path = PathBuf::from(path_str);
            let dur = af["duration"].as_f64().unwrap_or(0.0);
            let title = af["metadata"]["filename"]
                .as_str()
                .unwrap_or("track")
                .to_string();
            tracks.push(AudioTrackEntry {
                index: i + 1,
                start_offset: offset,
                duration: dur,
                title,
                content_url: String::new(),
                mime_type: mime_from_path(&path).to_string(),
                file_path: path,
            });
            offset += dur;
        }
    }

    let session = state.playback_sessions.open_session(ActivePlaybackSession {
        id: String::new(),
        user_id: user.id.clone(),
        library_id: lib_id,
        library_item_id: id.clone(),
        media_item_id: item["media"]["id"].as_str().unwrap_or_default().to_string(),
        display_title: item["media"]["metadata"]["title"]
            .as_str()
            .unwrap_or("Untitled")
            .to_string(),
        display_author: item["media"]["metadata"]["authorName"]
            .as_str()
            .unwrap_or_default()
            .to_string(),
        duration: item["media"]["duration"].as_f64().unwrap_or(offset),
        start_time: 0.0,
        current_time: 0.0,
        time_listening: 0.0,
        play_method: 0, // DirectPlay
        audio_tracks: tracks,
        updated_at: Utc::now().timestamp_millis(),
    });

    Ok(Json(session.to_client_json()))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SessionSyncPayload {
    current_time: f64,
    time_listened: Option<f64>,
    duration: Option<f64>,
}

async fn sync_playback_session(
    State(state): State<AppState>,
    AuthUser(user): AuthUser,
    Path(session_id): Path<String>,
    Json(payload): Json<SessionSyncPayload>,
) -> Result<StatusCode, ApiError> {
    let Some(sess) = state.playback_sessions.sync_progress(
        &session_id,
        &user.id,
        payload.current_time,
        payload.time_listened.unwrap_or(0.0),
    ) else {
        return Err(ApiError(AppError::NotFound(
            "Playback session not found".to_string(),
        )));
    };
    let dur = payload.duration.unwrap_or(sess.duration);
    let is_finished = dur > 0.0 && (dur - sess.current_time) <= 10.0;
    let progress_ratio = if dur > 0.0 {
        (sess.current_time / dur).clamp(0.0, 1.0)
    } else {
        0.0
    };
    state
        .db
        .upsert_media_progress(
            &user.id,
            &sess.library_item_id,
            dur,
            sess.current_time,
            is_finished,
        )
        .await?;
    state.socket.client_emitter(
        &user.id,
        "user_item_progress_updated",
        &json!({
            "id": sess.library_item_id,
            "data": {
                "id": sess.library_item_id,
                "libraryItemId": sess.library_item_id,
                "currentTime": sess.current_time,
                "duration": dur,
                "progress": progress_ratio,
                "isFinished": is_finished
            }
        }),
    );
    Ok(StatusCode::OK)
}

async fn close_playback_session(
    State(state): State<AppState>,
    AuthUser(user): AuthUser,
    Path(session_id): Path<String>,
    body: Option<Json<SessionSyncPayload>>,
) -> Result<StatusCode, ApiError> {
    if let Some(Json(payload)) = body {
        let _ = state.playback_sessions.sync_progress(
            &session_id,
            &user.id,
            payload.current_time,
            payload.time_listened.unwrap_or(0.0),
        );
    }
    if let Some(sess) = state.playback_sessions.close_session(&session_id, &user.id) {
        let is_finished = sess.duration > 0.0 && (sess.duration - sess.current_time) <= 10.0;
        let _ = state
            .db
            .upsert_media_progress(
                &user.id,
                &sess.media_item_id,
                sess.duration,
                sess.current_time,
                is_finished,
            )
            .await;
    }
    Ok(StatusCode::OK)
}

/// Zero-DB Direct-Play HTTP 206 Range streaming hot path.
async fn stream_session_track(
    State(state): State<AppState>,
    Path((session_id, index)): Path<(String, usize)>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    let path = state
        .playback_sessions
        .get_track_path(&session_id, index)
        .ok_or_else(|| ApiError(AppError::NotFound("Track not found".to_string())))?;
    serve_file_range(&path, &headers).await.map_err(ApiError)
}

async fn serve_hls_file(
    State(state): State<AppState>,
    Path((stream_id, filename)): Path<(String, String)>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    let path = state
        .hls
        .resolve_segment_path(&stream_id, &filename)
        .ok_or_else(|| ApiError(AppError::NotFound("HLS file not found".to_string())))?;
    serve_file_range(&path, &headers).await.map_err(ApiError)
}

#[derive(Deserialize, Default)]
struct ScanLibraryQuery {
    force: Option<String>,
}

async fn scan_library(
    State(state): State<AppState>,
    AdminUser(_): AdminUser,
    Path(id): Path<String>,
    Query(query): Query<ScanLibraryQuery>,
) -> Result<StatusCode, ApiError> {
    let lib = state
        .db
        .find_library_by_id(&id)
        .await?
        .ok_or_else(|| ApiError(AppError::NotFound("Library not found".to_string())))?;

    let force = query
        .force
        .as_deref()
        .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
        .unwrap_or(false);

    let task_key = format!("library-scan:{id}");
    let task = AudioToolTask {
        id: uuid::Uuid::new_v4().to_string(),
        action: "library-scan".to_string(),
        title: format!("Scanning \"{}\"", lib.name),
        description: format!("Scanning folders for library \"{}\"...", lib.name),
        error: None,
        show_success: true,
        library_item_id: task_key.clone(),
        data: json!({
            "libraryId": lib.id,
            "libraryName": lib.name,
        }),
        is_finished: false,
        is_failed: false,
        failed_message: None,
        started_at: Utc::now().timestamp_millis(),
        finished_at: None,
    };

    state.audio_tasks.start_task(task.clone())?;
    state.socket.admin_emitter("task_started", &json!(task));
    tracing::info!(
        library_id = %lib.id,
        library_name = %lib.name,
        folders = lib.folders.len(),
        force,
        "Started background library scan task"
    );

    let bg_state = state.clone();
    tokio::spawn(async move {
        let started = std::time::Instant::now();
        let mut total_added = 0usize;
        let mut total_updated = 0usize;
        let mut total_removed = 0usize;
        let mut total_skipped = 0usize;
        let mut scan_error: Option<String> = None;

        let opts = BookScanOptions {
            metadata_path: bg_state.config.metadata_path.clone(),
            force,
        };

        for folder in &lib.folders {
            let fp = std::path::Path::new(&folder.full_path);
            if !fp.exists() {
                tracing::warn!(
                    library = %lib.name,
                    folder = %folder.full_path,
                    "Skipping non-existent library folder during scan"
                );
                continue;
            }
            let lib_name = lib.name.clone();
            let tk = task_key.clone();
            let prog_state = bg_state.clone();
            match scan_book_library_folder_with_progress(
                &bg_state.db,
                &lib.id,
                &folder.id,
                fp,
                &opts,
                |update| {
                    if update.processed == 1
                        || update.processed == update.total
                        || update.processed % 5 == 0
                    {
                        let desc = format!(
                            "Scanning \"{}\" ({}/{}) — {}",
                            lib_name, update.processed, update.total, update.current_title
                        );
                        if let Some(updated_task) =
                            prog_state.audio_tasks.update_description(&tk, desc)
                        {
                            prog_state
                                .socket
                                .admin_emitter("task_started", &json!(updated_task));
                        }
                    }
                },
            )
            .await
            {
                Ok(st) => {
                    total_added += st.added;
                    total_updated += st.updated;
                    total_removed += st.removed;
                    total_skipped += st.skipped;
                }
                Err(e) => {
                    tracing::error!(
                        library = %lib.name,
                        folder = %folder.full_path,
                        error = %e,
                        "Folder scan failed"
                    );
                    scan_error = Some(e.to_string());
                }
            }
        }

        let epub3_folders: Vec<String> = lib
            .settings
            .get("epub3Folders")
            .and_then(|v| v.as_array())
            .map(|arr| {
                arr.iter()
                    .filter_map(|x| {
                        x.as_str()
                            .or_else(|| x.get("fullPath").and_then(|p| p.as_str()))
                            .map(String::from)
                    })
                    .collect()
            })
            .unwrap_or_default();
        if !epub3_folders.is_empty() {
            match scan_epub3_folders(&bg_state.db, &lib.id, &epub3_folders).await {
                Ok(est) => {
                    tracing::info!(
                        library = %lib.name,
                        discovered = est.discovered,
                        linked = est.linked,
                        unlinked = est.unlinked,
                        invalid_skipped = est.invalid_skipped,
                        "EPUB3 folder scan completed"
                    );
                }
                Err(e) => {
                    tracing::warn!(library = %lib.name, error = %e, "EPUB3 folder scan failed");
                }
            }
        }

        let elapsed = started.elapsed().as_secs_f64();
        let summary = format!(
            "Scan complete: {total_added} added, {total_updated} updated, {total_removed} removed, {total_skipped} unchanged ({elapsed:.1}s)"
        );
        tracing::info!(
            library_id = %lib.id,
            library_name = %lib.name,
            added = total_added,
            updated = total_updated,
            removed = total_removed,
            skipped = total_skipped,
            elapsed_s = format!("{elapsed:.2}"),
            "Library scan finished"
        );

        if let Some(done) = bg_state
            .audio_tasks
            .finish_task(&task_key, Some(summary), scan_error)
        {
            bg_state.socket.admin_emitter("task_finished", &json!(done));
        }
        if let Ok(Some(updated_lib)) = bg_state.db.find_library_by_id(&lib.id).await {
            if let Ok(val) = serde_json::to_value(updated_lib) {
                bg_state.socket.emitter("library_updated", &val);
            }
        }
    });

    Ok(StatusCode::OK)
}

async fn get_backups(
    State(state): State<AppState>,
    AdminUser(_): AdminUser,
) -> Result<Json<Value>, ApiError> {
    let backups_dir = state.config.metadata_path.join("backups");
    let backups = list_backups(&backups_dir)?;
    Ok(Json(json!({ "backups": backups })))
}

async fn run_backup(
    State(state): State<AppState>,
    AdminUser(_): AdminUser,
) -> Result<Json<Value>, ApiError> {
    let backups_dir = state.config.metadata_path.join("backups");
    let created = create_backup(&state.config.db_path(), &backups_dir, 10)?;
    Ok(Json(
        serde_json::to_value(created).unwrap_or_else(|_| json!({})),
    ))
}

// ========================
// Phase 3: EPUB3 Read-Along, Audible Ratings & Branding Icon Security
// ========================

async fn get_item_epub3_manifest(
    State(state): State<AppState>,
    AuthUser(user): AuthUser,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    if !user.is_admin_or_up() && !user.permissions.epub3_read_along {
        return Err(ApiError(AppError::Forbidden(
            "EPUB3 Read-Along permission required".to_string(),
        )));
    }
    let Some((lib_id, explicit, tags)) = state.db.get_library_item_access_info(&id).await? else {
        return Err(ApiError(AppError::NotFound("Item not found".to_string())));
    };
    if !user.can_access_library_item(&AccessCheckItem {
        library_id: &lib_id,
        explicit,
        tags: &tags,
    }) {
        return Err(ApiError(AppError::Forbidden("Forbidden".to_string())));
    }

    let item = state
        .db
        .get_item_expanded_by_id(&id)
        .await?
        .ok_or_else(|| ApiError(AppError::NotFound("Item not found".to_string())))?;

    let epub_path_str = item["epub3File"]["metadata"]["path"]
        .as_str()
        .or_else(|| item["media"]["ebookFile"]["metadata"]["path"].as_str())
        .ok_or_else(|| ApiError(AppError::NotFound("No EPUB3 file attached".to_string())))?;

    let manifest = parse_epub3_media_overlays(std::path::Path::new(epub_path_str))?;
    Ok(Json(
        serde_json::to_value(manifest).unwrap_or_else(|_| json!({})),
    ))
}

async fn get_item_audible_rating(
    State(state): State<AppState>,
    AuthUser(user): AuthUser,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    let Some((lib_id, explicit, tags)) = state.db.get_library_item_access_info(&id).await? else {
        return Err(ApiError(AppError::NotFound("Item not found".to_string())));
    };
    if !user.can_access_library_item(&AccessCheckItem {
        library_id: &lib_id,
        explicit,
        tags: &tags,
    }) {
        return Err(ApiError(AppError::Forbidden("Forbidden".to_string())));
    }

    let item = state
        .db
        .get_item_expanded_by_id(&id)
        .await?
        .ok_or_else(|| ApiError(AppError::NotFound("Item not found".to_string())))?;

    if !item["audibleRating"].is_null() {
        return Ok(Json(
            json!({ "rating": item["audibleRating"], "cached": true }),
        ));
    }
    let Some(asin) = item["media"]["metadata"]["asin"].as_str() else {
        return Ok(Json(json!({ "rating": null, "cached": false })));
    };
    let fetched = fetch_audible_ratings_batch(&[asin.to_string()], Some("audible")).await;
    let rating = fetched.into_values().next();
    Ok(Json(json!({ "rating": rating, "cached": false })))
}

async fn get_item_audible_reviews(
    State(state): State<AppState>,
    AuthUser(user): AuthUser,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    let Some((lib_id, explicit, tags)) = state.db.get_library_item_access_info(&id).await? else {
        return Err(ApiError(AppError::NotFound("Item not found".to_string())));
    };
    if !user.can_access_library_item(&AccessCheckItem {
        library_id: &lib_id,
        explicit,
        tags: &tags,
    }) {
        return Err(ApiError(AppError::Forbidden("Forbidden".to_string())));
    }

    let item = state
        .db
        .get_item_expanded_by_id(&id)
        .await?
        .ok_or_else(|| ApiError(AppError::NotFound("Item not found".to_string())))?;

    let Some(asin) = item["media"]["metadata"]["asin"].as_str() else {
        return Ok(Json(json!({ "reviews": [] })));
    };
    let reviews = fetch_audible_reviews(asin, Some("audible"), 10).await;
    Ok(Json(json!({ "reviews": reviews })))
}

/// Serve uploaded custom branding icon with `nosniff` and strict sandbox CSP headers.
async fn serve_branding_icon(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    let branding_dir = state.config.metadata_path.join("branding");
    for ext in ["png", "jpg", "jpeg", "webp", "gif"] {
        let candidate = branding_dir.join(format!("icon.{ext}"));
        if candidate.exists() {
            let mut resp = serve_file_range(&candidate, &headers)
                .await
                .map_err(ApiError)?;
            resp.headers_mut().insert(
                header::X_CONTENT_TYPE_OPTIONS,
                HeaderValue::from_static("nosniff"),
            );
            resp.headers_mut().insert(
                header::CONTENT_SECURITY_POLICY,
                HeaderValue::from_static("default-src 'none'; sandbox"),
            );
            return Ok(resp);
        }
    }
    Err(ApiError(AppError::NotFound(
        "Branding icon not found".to_string(),
    )))
}

#[derive(Deserialize)]
struct LiteQuery {
    lite: Option<String>,
}

async fn stream_item_epub3(
    State(state): State<AppState>,
    AuthUser(user): AuthUser,
    Path(id): Path<String>,
    Query(q): Query<LiteQuery>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    if !user.is_admin_or_up() && !user.permissions.epub3_read_along {
        return Err(ApiError(AppError::Forbidden(
            "EPUB3 Read-Along permission required".to_string(),
        )));
    }
    let Some((lib_id, explicit, tags)) = state.db.get_library_item_access_info(&id).await? else {
        return Err(ApiError(AppError::NotFound("Item not found".to_string())));
    };
    if !user.can_access_library_item(&AccessCheckItem {
        library_id: &lib_id,
        explicit,
        tags: &tags,
    }) {
        return Err(ApiError(AppError::Forbidden("Forbidden".to_string())));
    }
    let item = state
        .db
        .get_item_expanded_by_id(&id)
        .await?
        .ok_or_else(|| ApiError(AppError::NotFound("Item not found".to_string())))?;
    let lib_id = item.get("libraryId").and_then(|v| v.as_str()).unwrap_or("");
    let explicit = item
        .pointer("/media/metadata/explicit")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let tags: Vec<String> = item
        .pointer("/media/tags")
        .and_then(|v| v.as_array())
        .map(|a| {
            a.iter()
                .filter_map(|x| x.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default();
    if !user.can_access_library_item(&AccessCheckItem {
        library_id: lib_id,
        explicit,
        tags: &tags,
    }) {
        return Err(ApiError(AppError::Forbidden("Forbidden".to_string())));
    }
    let epub_path_str = item["epub3File"]["metadata"]["path"]
        .as_str()
        .or_else(|| item["media"]["ebookFile"]["metadata"]["path"].as_str())
        .ok_or_else(|| ApiError(AppError::NotFound("No EPUB3 file attached".to_string())))?;
    let src_path = PathBuf::from(epub_path_str);

    let want_lite = q
        .lite
        .as_deref()
        .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
        .unwrap_or(false);
    if want_lite {
        let lite_path = state
            .config
            .metadata_path
            .join("cache")
            .join("epub3-lite")
            .join(format!("{id}.lite.epub"));
        if !lite_path.exists() {
            let _ = create_audio_stripped_epub(&src_path, &lite_path);
        }
        if lite_path.exists() {
            return serve_file_range(&lite_path, &headers)
                .await
                .map_err(ApiError);
        }
    }
    serve_file_range(&src_path, &headers)
        .await
        .map_err(ApiError)
}

async fn stream_item_epub3_audio(
    State(state): State<AppState>,
    AuthUser(user): AuthUser,
    Path((id, track_index)): Path<(String, usize)>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    if !user.is_admin_or_up() && !user.permissions.epub3_read_along {
        return Err(ApiError(AppError::Forbidden(
            "EPUB3 Read-Along permission required".to_string(),
        )));
    }
    let item = state
        .db
        .get_item_expanded_by_id(&id)
        .await?
        .ok_or_else(|| ApiError(AppError::NotFound("Item not found".to_string())))?;
    let lib_id = item.get("libraryId").and_then(|v| v.as_str()).unwrap_or("");
    let explicit = item
        .pointer("/media/metadata/explicit")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let tags: Vec<String> = item
        .pointer("/media/tags")
        .and_then(|v| v.as_array())
        .map(|a| {
            a.iter()
                .filter_map(|x| x.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default();
    if !user.can_access_library_item(&AccessCheckItem {
        library_id: lib_id,
        explicit,
        tags: &tags,
    }) {
        return Err(ApiError(AppError::Forbidden("Forbidden".to_string())));
    }
    let epub_path_str = item["epub3File"]["metadata"]["path"]
        .as_str()
        .or_else(|| item["media"]["ebookFile"]["metadata"]["path"].as_str())
        .ok_or_else(|| ApiError(AppError::NotFound("No EPUB3 file attached".to_string())))?;

    let cache_dir = state
        .config
        .metadata_path
        .join("cache")
        .join("epub3-audio")
        .join(&id);
    let track_path =
        extract_audio_track_to_file(std::path::Path::new(epub_path_str), track_index, &cache_dir)?;
    serve_file_range(&track_path, &headers)
        .await
        .map_err(ApiError)
}

async fn scan_library_epub3(
    State(state): State<AppState>,
    AdminUser(_): AdminUser,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    let lib = state
        .db
        .find_library_by_id(&id)
        .await?
        .ok_or_else(|| ApiError(AppError::NotFound("Library not found".to_string())))?;

    let folders: Vec<String> = lib
        .settings
        .get("epub3Folders")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|f| {
                    f.get("fullPath")
                        .or_else(|| f.get("path"))
                        .and_then(|s| s.as_str())
                        .map(String::from)
                })
                .collect()
        })
        .unwrap_or_default();

    let stats = scan_epub3_folders(&state.db, &id, &folders).await?;
    if stats.read_along_shelf_enabled {
        if let Ok(Some(updated)) = state.db.find_library_by_id(&id).await {
            if let Ok(val) = serde_json::to_value(updated) {
                state.socket.emitter("library_updated", &val);
            }
        }
    }
    Ok(Json(
        serde_json::to_value(stats).unwrap_or_else(|_| json!({})),
    ))
}

#[derive(Deserialize)]
struct ForceQuery {
    force: Option<String>,
}

async fn sync_library_audible_ratings(
    State(state): State<AppState>,
    AdminUser(_): AdminUser,
    Path(id): Path<String>,
    Query(q): Query<ForceQuery>,
) -> Result<Json<Value>, ApiError> {
    let lib = state
        .db
        .find_library_by_id(&id)
        .await?
        .ok_or_else(|| ApiError(AppError::NotFound("Library not found".to_string())))?;
    let force = q
        .force
        .as_deref()
        .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
        .unwrap_or(false);

    let rows = sqlx::query(
        r#"SELECT li.id, li.extraData, b.asin
           FROM libraryItems li
           INNER JOIN books b ON b.id = li.mediaId
           WHERE li.libraryId = ? AND li.mediaType = 'book' AND b.asin IS NOT NULL AND TRIM(b.asin) != ''"#,
    )
    .bind(&id)
    .fetch_all(state.db.read_pool())
    .await
    .map_err(|e| ApiError(AppError::Database(e.to_string())))?;

    let total = rows.len();
    let now_ms = Utc::now().timestamp_millis();
    let mut targets: Vec<(String, String, Value)> = Vec::new();
    let mut skipped = 0usize;

    for r in rows {
        let item_id: String = r.try_get("id").unwrap_or_default();
        let raw_asin: String = r.try_get("asin").unwrap_or_default();
        let Some(asin) = normalize_asin(&raw_asin) else {
            skipped += 1;
            continue;
        };
        let extra: Value = r
            .try_get::<Option<String>, _>("extraData")
            .ok()
            .flatten()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_else(|| json!({}));

        if !force {
            if let Some(cached) = extra.get("audibleRating") {
                let same_asin = cached.get("asin").and_then(|v| v.as_str()) == Some(asin.as_str());
                let fetched_at = cached
                    .get("fetchedAt")
                    .and_then(|v| v.as_i64())
                    .unwrap_or(0);
                if same_asin
                    && (now_ms - fetched_at) < rustyshelf_notify::audible::AUDIBLE_CACHE_TTL_MS
                {
                    skipped += 1;
                    continue;
                }
            }
        }
        targets.push((item_id, asin, extra));
    }

    if targets.is_empty() {
        return Ok(Json(json!({
            "total": total,
            "updated": 0,
            "skipped": skipped,
            "notFound": 0
        })));
    }

    let asins: Vec<String> = targets.iter().map(|(_, a, _)| a.clone()).collect();
    let ratings_map = fetch_audible_ratings_batch(&asins, Some(&lib.provider)).await;

    let mut updated = 0usize;
    let mut not_found = 0usize;
    let now_iso = Utc::now().to_rfc3339();

    let mut tx = state
        .db
        .write_pool()
        .begin()
        .await
        .map_err(|e| ApiError(AppError::Database(e.to_string())))?;

    for (item_id, asin, mut extra) in targets {
        let Some(rating) = ratings_map.get(&asin) else {
            not_found += 1;
            continue;
        };
        if !extra.is_object() {
            extra = json!({});
        }
        extra.as_object_mut().unwrap().insert(
            "audibleRating".to_string(),
            serde_json::to_value(rating).unwrap(),
        );
        sqlx::query("UPDATE libraryItems SET extraData = ?, updatedAt = ? WHERE id = ?")
            .bind(serde_json::to_string(&extra).unwrap())
            .bind(&now_iso)
            .bind(&item_id)
            .execute(&mut *tx)
            .await
            .map_err(|e| ApiError(AppError::Database(e.to_string())))?;
        updated += 1;
    }

    tx.commit()
        .await
        .map_err(|e| ApiError(AppError::Database(e.to_string())))?;

    Ok(Json(json!({
        "total": total,
        "updated": updated,
        "skipped": skipped,
        "notFound": not_found
    })))
}

fn detect_image_ext(bytes: &[u8]) -> Option<&'static str> {
    if bytes.starts_with(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]) {
        return Some("png");
    }
    if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        return Some("jpg");
    }
    if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        return Some("gif");
    }
    if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        return Some("webp");
    }
    None
}

async fn upload_branding_icon(
    State(state): State<AppState>,
    AdminUser(_): AdminUser,
    mut multipart: Multipart,
) -> Result<Json<Value>, ApiError> {
    const MAX_ICON_BYTES: usize = 2 * 1024 * 1024;
    let mut file_bytes: Option<Vec<u8>> = None;

    while let Some(field) = multipart.next_field().await.map_err(|e| {
        ApiError(AppError::BadRequest(format!(
            "Invalid multipart payload: {e}"
        )))
    })? {
        if field.name() == Some("icon") || file_bytes.is_none() {
            let data = field
                .bytes()
                .await
                .map_err(|e| ApiError(AppError::BadRequest(format!("Failed reading icon: {e}"))))?;
            if data.len() > MAX_ICON_BYTES {
                return Err(ApiError(AppError::BadRequest(
                    "Icon exceeds 2 MB maximum size".to_string(),
                )));
            }
            file_bytes = Some(data.to_vec());
            break;
        }
    }

    let bytes = file_bytes
        .filter(|b| !b.is_empty())
        .ok_or_else(|| ApiError(AppError::BadRequest("No icon file provided".to_string())))?;
    let ext = detect_image_ext(&bytes).ok_or_else(|| {
        ApiError(AppError::BadRequest(
            "Invalid image format (PNG, JPEG, WebP, or GIF required)".to_string(),
        ))
    })?;

    let branding_dir = state.config.metadata_path.join("branding");
    std::fs::create_dir_all(&branding_dir)
        .map_err(|e| ApiError(AppError::Internal(e.to_string())))?;
    for old_ext in ["png", "jpg", "jpeg", "webp", "gif"] {
        let _ = std::fs::remove_file(branding_dir.join(format!("icon.{old_ext}")));
    }
    std::fs::write(branding_dir.join(format!("icon.{ext}")), &bytes)
        .map_err(|e| ApiError(AppError::Internal(e.to_string())))?;

    let logo_url = format!("/public/branding/icon?v={}", Utc::now().timestamp_millis());
    let mut settings = state
        .db
        .get_setting_json("server-settings")
        .await?
        .unwrap_or_else(|| json!({}));
    if let Some(obj) = settings.as_object_mut() {
        obj.insert("brandingLogoUrl".to_string(), json!(logo_url));
    }
    state
        .db
        .set_setting_json("server-settings", &settings)
        .await?;
    state.socket.emitter("server_settings_updated", &settings);

    Ok(Json(json!({ "logoUrl": logo_url })))
}

async fn delete_branding_icon(
    State(state): State<AppState>,
    AdminUser(_): AdminUser,
) -> Result<StatusCode, ApiError> {
    let branding_dir = state.config.metadata_path.join("branding");
    for old_ext in ["png", "jpg", "jpeg", "webp", "gif"] {
        let _ = std::fs::remove_file(branding_dir.join(format!("icon.{old_ext}")));
    }
    let mut settings = state
        .db
        .get_setting_json("server-settings")
        .await?
        .unwrap_or_else(|| json!({}));
    if let Some(obj) = settings.as_object_mut() {
        obj.insert("brandingLogoUrl".to_string(), Value::Null);
    }
    state
        .db
        .set_setting_json("server-settings", &settings)
        .await?;
    state.socket.emitter("server_settings_updated", &settings);
    Ok(StatusCode::OK)
}

// ========================
// Daily-Driver Parity: Covers, Downloads, Home Shelves & EPUB3 Link/Unlink
// ========================

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct UpdateHomeShelvesPayload {
    home_shelves: Option<Value>,
}

async fn update_my_home_shelves(
    State(state): State<AppState>,
    AuthUser(user): AuthUser,
    Path(library_id): Path<String>,
    Json(payload): Json<UpdateHomeShelvesPayload>,
) -> Result<Json<Value>, ApiError> {
    if !user.can_access_library(&library_id) {
        return Err(ApiError(AppError::Forbidden("Forbidden".to_string())));
    }
    let updated = state
        .db
        .set_user_home_shelves(&user.id, &library_id, payload.home_shelves.clone())
        .await?;
    let user_json =
        serde_json::to_value(updated.to_browser_json(vec![])).unwrap_or_else(|_| json!({}));
    state
        .socket
        .client_emitter(&user.id, "user_updated", &user_json);
    Ok(Json(json!({
        "homeShelves": payload.home_shelves,
        "user": user_json
    })))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct UpdateLibraryPayload {
    name: Option<String>,
    icon: Option<String>,
    provider: Option<String>,
    folders: Option<Vec<LibraryFolderInput>>,
    settings: Option<Value>,
}

async fn update_library(
    State(state): State<AppState>,
    AdminUser(_): AdminUser,
    Path(id): Path<String>,
    Json(payload): Json<UpdateLibraryPayload>,
) -> Result<Json<Value>, ApiError> {
    let _ = state
        .db
        .update_library_settings(&id, payload.name.as_deref(), payload.settings.as_ref())
        .await?
        .ok_or_else(|| ApiError(AppError::NotFound("Library not found".to_string())))?;

    let now = Utc::now().to_rfc3339();
    if let Some(icon) = payload.icon.as_deref() {
        sqlx::query("UPDATE libraries SET icon = ?, updatedAt = ? WHERE id = ?")
            .bind(icon)
            .bind(&now)
            .bind(&id)
            .execute(state.db.write_pool())
            .await
            .map_err(|e| ApiError(AppError::Database(e.to_string())))?;
    }
    if let Some(provider) = payload.provider.as_deref() {
        sqlx::query("UPDATE libraries SET provider = ?, updatedAt = ? WHERE id = ?")
            .bind(provider)
            .bind(&now)
            .bind(&id)
            .execute(state.db.write_pool())
            .await
            .map_err(|e| ApiError(AppError::Database(e.to_string())))?;
    }
    if let Some(folders) = &payload.folders {
        let mut keep_ids = Vec::new();
        for f in folders {
            let fp = f.full_path.trim();
            if fp.is_empty() {
                continue;
            }
            if let Some(existing_id) = f.id.as_deref().filter(|s| !s.trim().is_empty()) {
                keep_ids.push(existing_id.to_string());
                sqlx::query(
                    "INSERT INTO libraryFolders (id, path, libraryId, createdAt, updatedAt) VALUES (?, ?, ?, ?, ?) ON CONFLICT(id) DO UPDATE SET path = excluded.path, updatedAt = excluded.updatedAt",
                )
                .bind(existing_id)
                .bind(fp)
                .bind(&id)
                .bind(&now)
                .bind(&now)
                .execute(state.db.write_pool())
                .await
                .map_err(|e| ApiError(AppError::Database(e.to_string())))?;
            } else {
                let fid = uuid::Uuid::new_v4().to_string();
                keep_ids.push(fid.clone());
                sqlx::query(
                    "INSERT INTO libraryFolders (id, path, libraryId, createdAt, updatedAt) VALUES (?, ?, ?, ?, ?)",
                )
                .bind(&fid)
                .bind(fp)
                .bind(&id)
                .bind(&now)
                .bind(&now)
                .execute(state.db.write_pool())
                .await
                .map_err(|e| ApiError(AppError::Database(e.to_string())))?;
            }
        }
        let existing_rows: Vec<String> =
            sqlx::query_scalar("SELECT id FROM libraryFolders WHERE libraryId = ?")
                .bind(&id)
                .fetch_all(state.db.read_pool())
                .await
                .unwrap_or_default();
        for old_id in existing_rows {
            if !keep_ids.contains(&old_id) {
                let _ = sqlx::query("DELETE FROM libraryFolders WHERE id = ?")
                    .bind(&old_id)
                    .execute(state.db.write_pool())
                    .await;
            }
        }
    }

    let updated = state
        .db
        .find_library_by_id(&id)
        .await?
        .ok_or_else(|| ApiError(AppError::NotFound("Library not found".to_string())))?;

    if updated
        .settings
        .get("audiobooksOnly")
        .and_then(|v| v.as_bool())
        .unwrap_or(false)
    {
        let _ = rustyshelf_scanner::remove_non_audiobook_items(&state.db, &id).await;
    }

    let val = serde_json::to_value(&updated).unwrap_or_else(|_| json!({}));
    state.socket.emitter("library_updated", &val);
    Ok(Json(val))
}

async fn get_item_cover(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    let item = state
        .db
        .get_item_expanded_by_id(&id)
        .await?
        .ok_or_else(|| ApiError(AppError::NotFound("Item not found".to_string())))?;

    if let Some(cover_str) = item["media"]["coverPath"].as_str() {
        let p = PathBuf::from(cover_str);
        if p.exists() {
            return serve_file_range(&p, &headers).await.map_err(ApiError);
        }
    }

    if let Some(first_audio) = item["media"]["audioFiles"]
        .as_array()
        .and_then(|arr| arr.first())
        .and_then(|af| af["metadata"]["path"].as_str())
    {
        let cache_dir = state.config.metadata_path.join("cache").join("covers");
        if let Some(cached) =
            extract_embedded_cover(std::path::Path::new(first_audio), &id, &cache_dir)
        {
            return serve_file_range(&cached, &headers).await.map_err(ApiError);
        }
    }

    Err(ApiError(AppError::NotFound("Cover not found".to_string())))
}

async fn get_author_image(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    let author = state
        .db
        .get_author_by_id(&id)
        .await?
        .ok_or_else(|| ApiError(AppError::NotFound("Author not found".to_string())))?;
    let Some(img_str) = author["imagePath"].as_str() else {
        return Err(ApiError(AppError::NotFound(
            "Author image not found".to_string(),
        )));
    };
    let p = PathBuf::from(img_str);
    if !p.exists() {
        return Err(ApiError(AppError::NotFound(
            "Author image not found".to_string(),
        )));
    }
    serve_file_range(&p, &headers).await.map_err(ApiError)
}

async fn download_item(
    State(state): State<AppState>,
    AuthUser(user): AuthUser,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    if !user.can_download() {
        return Err(ApiError(AppError::Forbidden(
            "Download permission required".to_string(),
        )));
    }
    let Some((lib_id, explicit, tags)) = state.db.get_library_item_access_info(&id).await? else {
        return Err(ApiError(AppError::NotFound("Item not found".to_string())));
    };
    if !user.can_access_library_item(&AccessCheckItem {
        library_id: &lib_id,
        explicit,
        tags: &tags,
    }) {
        return Err(ApiError(AppError::Forbidden("Forbidden".to_string())));
    }
    let item = state
        .db
        .get_item_expanded_by_id(&id)
        .await?
        .ok_or_else(|| ApiError(AppError::NotFound("Item not found".to_string())))?;

    let target = item["media"]["audioFiles"]
        .as_array()
        .and_then(|arr| arr.first())
        .and_then(|af| af["metadata"]["path"].as_str())
        .or_else(|| item["media"]["ebookFile"]["metadata"]["path"].as_str())
        .or_else(|| item["epub3File"]["metadata"]["path"].as_str())
        .ok_or_else(|| ApiError(AppError::NotFound("No downloadable media file".to_string())))?;

    serve_file_range(std::path::Path::new(target), &headers)
        .await
        .map_err(ApiError)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct DownloadMultiplePayload {
    library_item_ids: Vec<String>,
}

/// Bulk download permission pre-flight: rejects with 403 if ANY requested item is forbidden.
async fn download_multiple_items(
    State(state): State<AppState>,
    AuthUser(user): AuthUser,
    Path(library_id): Path<String>,
    Json(payload): Json<DownloadMultiplePayload>,
) -> Result<Json<Value>, ApiError> {
    if !user.can_download() || !user.can_access_library(&library_id) {
        return Err(ApiError(AppError::Forbidden("Forbidden".to_string())));
    }
    let mut allowed_ids = Vec::new();
    for id in &payload.library_item_ids {
        let Some((lib_id, explicit, tags)) = state.db.get_library_item_access_info(id).await?
        else {
            continue;
        };
        if lib_id != library_id
            || !user.can_access_library_item(&AccessCheckItem {
                library_id: &lib_id,
                explicit,
                tags: &tags,
            })
        {
            return Err(ApiError(AppError::Forbidden(
                "Forbidden: one or more items cannot be downloaded".to_string(),
            )));
        }
        allowed_ids.push(id.clone());
    }
    Ok(Json(json!({ "allowedIds": allowed_ids })))
}

async fn list_library_epub3_files(
    State(state): State<AppState>,
    AdminUser(_): AdminUser,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    let lib = state
        .db
        .find_library_by_id(&id)
        .await?
        .ok_or_else(|| ApiError(AppError::NotFound("Library not found".to_string())))?;
    let epub3_folders = lib
        .settings
        .get("epub3Folders")
        .cloned()
        .unwrap_or_else(|| json!([]));

    let mut files = Vec::new();
    if let Some(arr) = epub3_folders.as_array() {
        for f in arr {
            let Some(folder_str) = f
                .get("fullPath")
                .or_else(|| f.get("path"))
                .and_then(|s| s.as_str())
            else {
                continue;
            };
            let root = std::path::Path::new(folder_str);
            if !root.exists() {
                continue;
            }
            for entry in walkdir::WalkDir::new(root)
                .follow_links(false)
                .into_iter()
                .flatten()
            {
                if !entry.file_type().is_file() {
                    continue;
                }
                if entry
                    .path()
                    .extension()
                    .and_then(|e| e.to_str())
                    .map(|s| s.eq_ignore_ascii_case("epub"))
                    != Some(true)
                {
                    continue;
                }
                let parsed = parse_epub3_media_overlays(entry.path());
                let (valid, err_msg, title, cues, dur, is_e3, has_mo, has_aud) = match parsed {
                    Ok(m) => (
                        m.is_valid_read_along,
                        m.validation_error,
                        m.title,
                        m.cues.len(),
                        m.total_duration,
                        m.is_epub3,
                        m.has_media_overlays,
                        m.has_embedded_audio,
                    ),
                    Err(e) => (
                        false,
                        Some(e.to_string()),
                        None,
                        0,
                        0.0,
                        false,
                        false,
                        false,
                    ),
                };
                files.push(json!({
                    "filename": entry.file_name().to_string_lossy(),
                    "path": to_posix_string(entry.path()),
                    "title": title,
                    "isEpub3": is_e3,
                    "hasMediaOverlays": has_mo,
                    "hasEmbeddedAudio": has_aud,
                    "isValidEpub3": valid,
                    "validationError": err_msg,
                    "cueCount": cues,
                    "duration": dur
                }));
            }
        }
    }

    Ok(Json(json!({
        "epub3Folders": epub3_folders,
        "files": files
    })))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct LinkEpub3Payload {
    file_path: String,
    sync_mode: Option<String>,
    audio_offset: Option<f64>,
}

async fn link_item_epub3(
    State(state): State<AppState>,
    AdminUser(_): AdminUser,
    Path(id): Path<String>,
    Json(payload): Json<LinkEpub3Payload>,
) -> Result<Json<Value>, ApiError> {
    let item = state
        .db
        .get_item_expanded_by_id(&id)
        .await?
        .ok_or_else(|| ApiError(AppError::NotFound("Item not found".to_string())))?;
    let lib_id = item["libraryId"].as_str().unwrap_or_default();
    let lib = state
        .db
        .find_library_by_id(lib_id)
        .await?
        .ok_or_else(|| ApiError(AppError::NotFound("Library not found".to_string())))?;

    let target = PathBuf::from(&payload.file_path);
    let folders = lib
        .settings
        .get("epub3Folders")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();
    let mut contained = false;
    for f in folders {
        if let Some(fp) = f
            .get("fullPath")
            .or_else(|| f.get("path"))
            .and_then(|s| s.as_str())
        {
            if verify_canonical_containment(std::path::Path::new(fp), &target).is_ok() {
                contained = true;
                break;
            }
        }
    }
    if !contained {
        return Err(ApiError(AppError::Forbidden(
            "EPUB3 file path must be inside one of the library configured EPUB3 folders"
                .to_string(),
        )));
    }

    let manifest = parse_epub3_media_overlays(&target)?;
    if !manifest.is_valid_read_along {
        return Err(ApiError(AppError::BadRequest(format!(
            "Cannot link EPUB3: {}",
            manifest
                .validation_error
                .unwrap_or_else(|| "Invalid EPUB3".to_string())
        ))));
    }

    let extra_raw: Option<String> =
        sqlx::query_scalar("SELECT extraData FROM libraryItems WHERE id = ?")
            .bind(&id)
            .fetch_optional(state.db.read_pool())
            .await
            .map_err(|e| ApiError(AppError::Database(e.to_string())))?
            .flatten();
    let mut extra: Value = extra_raw
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_else(|| json!({}));
    if !extra.is_object() {
        extra = json!({});
    }

    let now_ms = Utc::now().timestamp_millis();
    let epub3_obj = json!({
        "ebookFormat": "epub",
        "epubVersion": manifest.epub_version,
        "isEpub3": true,
        "hasMediaOverlays": true,
        "hasEmbeddedAudio": true,
        "duration": manifest.total_duration,
        "cueCount": manifest.cues.len(),
        "syncMode": payload.sync_mode.unwrap_or_else(|| "auto".to_string()),
        "audioOffset": payload.audio_offset.unwrap_or(0.0),
        "autoMatched": false,
        "linkedAt": now_ms,
        "updatedAt": now_ms,
        "metadata": {
            "filename": target.file_name().map(|s| s.to_string_lossy().to_string()).unwrap_or_default(),
            "ext": ".epub",
            "path": to_posix_string(&target),
            "size": std::fs::metadata(&target).map(|m| m.len()).unwrap_or(0)
        }
    });
    extra
        .as_object_mut()
        .unwrap()
        .insert("epub3File".to_string(), epub3_obj.clone());

    let now = Utc::now().to_rfc3339();
    sqlx::query("UPDATE libraryItems SET extraData = ?, updatedAt = ? WHERE id = ?")
        .bind(serde_json::to_string(&extra).unwrap())
        .bind(&now)
        .bind(&id)
        .execute(state.db.write_pool())
        .await
        .map_err(|e| ApiError(AppError::Database(e.to_string())))?;

    let _ = state.db.auto_enable_read_along_shelf(lib_id).await;
    let updated_item = state
        .db
        .get_item_expanded_by_id(&id)
        .await?
        .unwrap_or_else(|| json!({}));
    state.socket.emitter("item_updated", &updated_item);

    Ok(Json(json!({
        "libraryItem": updated_item,
        "epub3File": epub3_obj
    })))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SyncEpub3Payload {
    sync_mode: Option<String>,
    audio_offset: Option<f64>,
    chapter_map: Option<Value>,
}

async fn update_item_epub3_sync(
    State(state): State<AppState>,
    AdminUser(_): AdminUser,
    Path(id): Path<String>,
    Json(payload): Json<SyncEpub3Payload>,
) -> Result<Json<Value>, ApiError> {
    let extra_raw: Option<String> =
        sqlx::query_scalar("SELECT extraData FROM libraryItems WHERE id = ?")
            .bind(&id)
            .fetch_optional(state.db.read_pool())
            .await
            .map_err(|e| ApiError(AppError::Database(e.to_string())))?
            .flatten();
    let mut extra: Value = extra_raw
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_else(|| json!({}));
    let Some(ef) = extra.get_mut("epub3File").and_then(|v| v.as_object_mut()) else {
        return Err(ApiError(AppError::BadRequest(
            "Item has no linked EPUB3 file".to_string(),
        )));
    };
    if let Some(m) = payload.sync_mode {
        ef.insert("syncMode".to_string(), json!(m));
    }
    if let Some(o) = payload.audio_offset {
        ef.insert("audioOffset".to_string(), json!(o));
    }
    if let Some(cm) = payload.chapter_map {
        ef.insert("chapterMap".to_string(), cm);
    }

    let now = Utc::now().to_rfc3339();
    sqlx::query("UPDATE libraryItems SET extraData = ?, updatedAt = ? WHERE id = ?")
        .bind(serde_json::to_string(&extra).unwrap())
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
    Ok(Json(json!({ "libraryItem": updated_item })))
}

async fn unlink_item_epub3(
    State(state): State<AppState>,
    AdminUser(_): AdminUser,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    let extra_raw: Option<String> =
        sqlx::query_scalar("SELECT extraData FROM libraryItems WHERE id = ?")
            .bind(&id)
            .fetch_optional(state.db.read_pool())
            .await
            .map_err(|e| ApiError(AppError::Database(e.to_string())))?
            .flatten();
    let mut extra: Value = extra_raw
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_else(|| json!({}));
    if let Some(obj) = extra.as_object_mut() {
        obj.remove("epub3File");
    }

    let now = Utc::now().to_rfc3339();
    sqlx::query("UPDATE libraryItems SET extraData = ?, updatedAt = ? WHERE id = ?")
        .bind(serde_json::to_string(&extra).unwrap())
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
    Ok(Json(json!({ "libraryItem": updated_item })))
}
