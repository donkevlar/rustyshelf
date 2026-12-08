use axum::extract::FromRequestParts;
use axum::http::request::Parts;
use axum::http::{header, StatusCode};
use axum::response::{IntoResponse, Response};
use rustyshelf_auth::{FailureRateLimiter, OidcSessionStore, TokenManager};
use rustyshelf_core::models::User;
use rustyshelf_core::{AppError, Config};
use rustyshelf_db::Database;
use rustyshelf_media::{AudioTaskManager, HlsStreamManager, PlaybackSessionManager};
use rustyshelf_realtime::{SocketAuthority, SocketIoLayer};
use std::time::Duration;

#[derive(Clone)]
pub struct AppState {
    pub config: Config,
    pub db: Database,
    pub tokens: TokenManager,
    pub auth_limiter: FailureRateLimiter,
    pub password_limiter: FailureRateLimiter,
    pub oidc_sessions: OidcSessionStore,
    pub playback_sessions: PlaybackSessionManager,
    pub hls: HlsStreamManager,
    pub audio_tasks: AudioTaskManager,
    pub socket: SocketAuthority,
}

impl AppState {
    pub async fn new(config: Config, db: Database) -> Result<(Self, SocketIoLayer), AppError> {
        let jwt_secret = db.get_or_init_jwt_secret().await?;
        let tokens = TokenManager::new(&jwt_secret);
        let auth_limiter =
            FailureRateLimiter::new(config.rate_limit_auth_max, Duration::from_secs(600));
        let password_limiter = FailureRateLimiter::new(10, Duration::from_secs(900));
        let streams_root = config.metadata_path.join("streams");
        let (socket_layer, socket) = SocketAuthority::build(db.clone(), tokens.clone());
        crate::logger::global_log_store().attach_socket(socket.clone());

        Ok((
            Self {
                config,
                db,
                tokens,
                auth_limiter,
                password_limiter,
                oidc_sessions: OidcSessionStore::default(),
                playback_sessions: PlaybackSessionManager::new(),
                hls: HlsStreamManager::new(streams_root),
                audio_tasks: AudioTaskManager::new(),
                socket,
            },
            socket_layer,
        ))
    }
}

/// Wrapper implementing Axum `IntoResponse` for `AppError`.
pub struct ApiError(pub AppError);

impl From<AppError> for ApiError {
    fn from(err: AppError) -> Self {
        Self(err)
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let status =
            StatusCode::from_u16(self.0.status_code()).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
        (status, self.0.client_message()).into_response()
    }
}

/// Extract a Bearer token from `Authorization`, `?token=` query param, or cookie.
fn extract_token(parts: &Parts) -> Option<String> {
    if let Some(auth_hdr) = parts
        .headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
    {
        if let Some(token) = auth_hdr
            .strip_prefix("Bearer ")
            .or_else(|| auth_hdr.strip_prefix("bearer "))
        {
            let trimmed = token.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_string());
            }
        }
    }

    if let Some(query) = parts.uri.query() {
        for pair in query.split('&') {
            if let Some((k, v)) = pair.split_once('=') {
                if k == "token" && !v.is_empty() {
                    return Some(v.to_string());
                }
            }
        }
    }

    None
}

/// Authenticated active user extractor (supports JWT access tokens and API keys).
pub struct AuthUser(pub User);

impl FromRequestParts<AppState> for AuthUser {
    type Rejection = ApiError;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &AppState,
    ) -> Result<Self, Self::Rejection> {
        let token = extract_token(parts)
            .ok_or_else(|| ApiError(AppError::Unauthorized("Unauthorized".to_string())))?;

        // 1. Try JWT access token first
        if let Ok(claims) = state.tokens.validate_access_token(&token) {
            let user = state
                .db
                .find_user_by_id(&claims.user_id)
                .await
                .map_err(ApiError)?
                .ok_or_else(|| ApiError(AppError::Unauthorized("User not found".to_string())))?;
            if !user.is_active || user.is_locked {
                return Err(ApiError(AppError::Unauthorized(
                    "User account is inactive or locked".to_string(),
                )));
            }
            return Ok(Self(user));
        }

        // 2. Fallback to active API key lookup
        if let Some(user) = state
            .db
            .find_user_by_api_key(&token)
            .await
            .map_err(ApiError)?
        {
            return Ok(Self(user));
        }

        Err(ApiError(AppError::Unauthorized(
            "Invalid or expired token".to_string(),
        )))
    }
}

/// Admin-or-root authenticated user extractor.
pub struct AdminUser(#[allow(dead_code)] pub User);

impl FromRequestParts<AppState> for AdminUser {
    type Rejection = ApiError;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &AppState,
    ) -> Result<Self, Self::Rejection> {
        let AuthUser(user) = AuthUser::from_request_parts(parts, state).await?;
        if !user.is_admin_or_up() {
            return Err(ApiError(AppError::Forbidden(
                "Admin permissions required".to_string(),
            )));
        }
        Ok(Self(user))
    }
}
