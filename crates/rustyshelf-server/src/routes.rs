use crate::state::{AdminUser, ApiError, AppState, AuthUser};
use axum::extract::{DefaultBodyLimit, Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::routing::{get, patch, post};
use axum::{Json, Router};
use chrono::{DateTime, Duration, Utc};
use rustyshelf_auth::tokens::REFRESH_TOKEN_TTL_DAYS;
use rustyshelf_auth::{hash_password, verify_password, TokenManager};
use rustyshelf_core::models::{SERVER_VERSION, UPSTREAM_COMPAT_VERSION};
use rustyshelf_core::rbac::AccessCheckItem;
use rustyshelf_core::AppError;
use serde::Deserialize;
use serde_json::{json, Value};
use tower_http::cors::{Any, CorsLayer};
use tower_http::services::{ServeDir, ServeFile};

pub fn build_router(state: AppState) -> Router {
    let api_router = Router::new()
        .route("/me", get(get_me))
        .route("/me/password", patch(change_my_password))
        .route("/me/item/{id}/rating", patch(update_my_book_rating))
        .route("/users", get(list_users).post(create_user))
        .route("/libraries", get(list_libraries).post(create_library))
        .route("/libraries/{id}", get(get_library))
        .route("/libraries/{id}/items", get(get_library_items))
        .route("/libraries/{id}/authors", get(get_library_authors))
        .route("/libraries/{id}/narrators", get(get_library_narrators));

    let mut app = Router::new()
        .route("/ping", get(ping))
        .route("/healthcheck", get(healthcheck))
        .route("/status", get(server_status))
        .route("/init", post(init_server))
        .route("/login", post(login))
        .route("/logout", post(logout))
        .route("/auth/refresh", post(refresh_token))
        .nest("/api", api_router)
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

    app.with_state(state)
}

async fn ping() -> Json<Value> {
    Json(json!({ "success": true }))
}

async fn healthcheck() -> StatusCode {
    StatusCode::OK
}

async fn server_status(State(state): State<AppState>) -> Result<Json<Value>, ApiError> {
    let user_count = state.db.count_users().await?;
    let branding = state.db.get_branding().await?;
    Ok(Json(json!({
        "app": "rustyshelf",
        "serverVersion": SERVER_VERSION,
        "upstreamCompatVersion": UPSTREAM_COMPAT_VERSION,
        "isInit": user_count > 0,
        "language": "en-us",
        "ConfigPath": state.config.config_path.display().to_string(),
        "MetadataPath": state.config.metadata_path.display().to_string(),
        "authMethods": ["local"],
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
) -> Result<Json<Value>, ApiError> {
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

    let mut browser_user = user.to_browser_json(vec![]);
    browser_user.token = access_token.clone();

    Ok(Json(json!({
        "user": browser_user,
        "userDefaultLibraryId": default_lib_id,
        "serverSettings": state.db.get_setting_json("server-settings").await?.unwrap_or_else(|| json!({})),
        "Source": "rustyshelf",
        "accessToken": access_token,
        "refreshToken": refresh_token,
        "sessionId": session_id
    })))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RefreshPayload {
    refresh_token: String,
}

async fn refresh_token(
    State(state): State<AppState>,
    Json(payload): Json<RefreshPayload>,
) -> Result<Json<Value>, ApiError> {
    let Some((session_id, user_id, expires_str)) = state
        .db
        .find_session_by_refresh_token(&payload.refresh_token)
        .await?
    else {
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
        .rotate_session_refresh_token(&session_id, &payload.refresh_token, &new_refresh, new_exp)
        .await?;

    Ok(Json(json!({
        "user": user.to_browser_json(vec![]),
        "accessToken": new_access,
        "refreshToken": new_refresh
    })))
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
struct CreateUserPayload {
    username: String,
    password: String,
    #[serde(rename = "type")]
    user_type: Option<String>,
    email: Option<String>,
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
    let user = state
        .db
        .create_user(username, payload.email.as_deref(), &pash, role)
        .await?;
    Ok(Json(json!({
        "user": user.to_browser_json(vec![])
    })))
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
struct CreateLibraryPayload {
    name: String,
    media_type: Option<String>,
    provider: Option<String>,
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
    Ok(Json(
        serde_json::to_value(lib).unwrap_or_else(|_| json!({})),
    ))
}

async fn get_library(
    State(state): State<AppState>,
    AuthUser(user): AuthUser,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    if !user.can_access_library(&id) {
        return Err(ApiError(AppError::Forbidden("Forbidden".to_string())));
    }
    let lib = state
        .db
        .find_library_by_id(&id)
        .await?
        .ok_or_else(|| ApiError(AppError::NotFound("Library not found".to_string())))?;
    Ok(Json(
        serde_json::to_value(lib).unwrap_or_else(|_| json!({})),
    ))
}

#[derive(Deserialize)]
struct PageQuery {
    limit: Option<i64>,
    page: Option<i64>,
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
    let limit = q.limit.unwrap_or(50).clamp(1, 500);
    let page = q.page.unwrap_or(0).max(0);
    let offset = page * limit;

    let (results, total) = state
        .db
        .get_library_book_items_paginated(&id, limit, offset)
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
    let limit = q.limit.unwrap_or(50).clamp(1, 500);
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
