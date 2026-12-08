use crate::state::{ApiError, AppState};
use axum::extract::{Query, State};
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Redirect, Response};
use axum::Json;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use chrono::{Duration, Utc};
use rand::RngCore;
use rustyshelf_auth::oidc::OidcPendingSession;
use rustyshelf_auth::tokens::REFRESH_TOKEN_TTL_DAYS;
use rustyshelf_auth::TokenManager;
use rustyshelf_core::validation::is_valid_web_callback_url;
use rustyshelf_core::AppError;
use serde::Deserialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::time::Instant;
use url::Url;

#[derive(Debug, Clone, Default)]
pub struct OidcSettings {
    pub enabled: bool,
    pub authorization_url: String,
    pub token_url: String,
    pub userinfo_url: String,
    pub client_id: String,
    pub client_secret: String,
    pub button_text: String,
    pub auto_launch: bool,
    pub auto_register: bool,
    pub match_existing_by: String,
    pub mobile_redirect_uris: Vec<String>,
}

pub async fn load_oidc_settings(state: &AppState) -> OidcSettings {
    let raw: Option<String> =
        sqlx::query_scalar("SELECT value FROM settings WHERE key = 'server-settings'")
            .fetch_optional(state.db.read_pool())
            .await
            .ok()
            .flatten();

    let Some(json_val) = raw.and_then(|s| serde_json::from_str::<Value>(&s).ok()) else {
        return OidcSettings::default();
    };

    let methods: Vec<String> = json_val
        .get("authActiveAuthMethods")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default();

    let get_str = |k: &str| {
        json_val
            .get(k)
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_string()
    };

    let mobile_uris: Vec<String> = json_val
        .get("authOpenIDMobileRedirectURIs")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str().map(|s| s.trim().to_string()))
                .filter(|s| !s.is_empty())
                .collect()
        })
        .unwrap_or_default();

    OidcSettings {
        enabled: methods.iter().any(|m| m == "openid"),
        authorization_url: get_str("authOpenIDAuthorizationURL"),
        token_url: get_str("authOpenIDTokenURL"),
        userinfo_url: get_str("authOpenIDUserinfoURL"),
        client_id: get_str("authOpenIDClientID"),
        client_secret: get_str("authOpenIDClientSecret"),
        button_text: {
            let t = get_str("authOpenIDButtonText");
            if t.is_empty() {
                "Login with OpenId".to_string()
            } else {
                t
            }
        },
        auto_launch: json_val
            .get("authOpenIDAutoLaunch")
            .and_then(|v| v.as_bool())
            .unwrap_or(false),
        auto_register: json_val
            .get("authOpenIDAutoRegister")
            .and_then(|v| v.as_bool())
            .unwrap_or(false),
        match_existing_by: get_str("authOpenIDMatchExistingBy"),
        mobile_redirect_uris: mobile_uris,
    }
}

fn random_urlsafe(bytes_len: usize) -> String {
    let mut buf = vec![0u8; bytes_len];
    rand::thread_rng().fill_bytes(&mut buf);
    URL_SAFE_NO_PAD.encode(buf)
}

fn pkce_s256_challenge(verifier: &str) -> String {
    let digest = Sha256::digest(verifier.as_bytes());
    URL_SAFE_NO_PAD.encode(digest)
}

fn request_origin(headers: &HeaderMap) -> String {
    let proto = headers
        .get("x-forwarded-proto")
        .and_then(|v| v.to_str().ok())
        .map(|s| s.split(',').next().unwrap_or("http").trim())
        .unwrap_or("http");
    let host = headers
        .get("x-forwarded-host")
        .or_else(|| headers.get(header::HOST))
        .and_then(|v| v.to_str().ok())
        .map(|s| s.split(',').next().unwrap_or("localhost").trim())
        .unwrap_or("localhost");
    format!("{proto}://{host}")
}

fn is_allowed_mobile_redirect(uri: &str, allowed: &[String]) -> bool {
    if allowed.iter().any(|a| a == "*") {
        return !uri.trim().is_empty();
    }
    allowed.iter().any(|a| a == uri)
}

#[derive(Deserialize, Default)]
pub struct OidcStartQuery {
    pub callback: Option<String>,
    pub redirect_uri: Option<String>,
}

/// `GET /auth/openid` — Initiate OpenID Connect authorization code flow with PKCE.
pub async fn oidc_authorize(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<OidcStartQuery>,
) -> Result<Response, ApiError> {
    let rate_key = format!(
        "oidc:{}",
        headers
            .get(header::HOST)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("default")
    );
    if state.auth_limiter.is_limited(&rate_key) {
        return Err(ApiError(AppError::TooManyRequests(
            "Too many authentication attempts. Please try again later.".to_string(),
        )));
    }
    let cfg = load_oidc_settings(&state).await;
    if !cfg.enabled || cfg.authorization_url.is_empty() || cfg.client_id.is_empty() {
        return Err(ApiError(AppError::BadRequest(
            "OpenID Connect authentication is not configured or enabled".to_string(),
        )));
    }

    let origin = request_origin(&headers);
    let (callback_url, is_mobile) = if let Some(mobile_uri) = query.redirect_uri.as_deref() {
        if !is_allowed_mobile_redirect(mobile_uri, &cfg.mobile_redirect_uris) {
            return Err(ApiError(AppError::BadRequest(
                "Invalid or disallowed mobile redirect_uri".to_string(),
            )));
        }
        (mobile_uri.to_string(), true)
    } else {
        let cb = query.callback.as_deref().unwrap_or("/");
        if !is_valid_web_callback_url(cb, &origin, &state.config.router_base_path) {
            return Err(ApiError(AppError::BadRequest(
                "Invalid callback URL (must be same-origin or relative path)".to_string(),
            )));
        }
        (cb.to_string(), false)
    };

    let state_tok = random_urlsafe(24);
    let nonce = random_urlsafe(24);
    let pkce_verifier = random_urlsafe(32);
    let challenge = pkce_s256_challenge(&pkce_verifier);

    let redirect_callback = format!("{origin}/auth/openid/callback");

    state.oidc_sessions.insert(
        state_tok.clone(),
        OidcPendingSession {
            state: state_tok.clone(),
            nonce: nonce.clone(),
            pkce_verifier,
            callback_url,
            is_mobile,
            created_at: Instant::now(),
        },
    );

    let mut auth_url = Url::parse(&cfg.authorization_url).map_err(|_| {
        ApiError(AppError::BadRequest(
            "Invalid OIDC authorization URL configured".to_string(),
        ))
    })?;
    auth_url
        .query_pairs_mut()
        .append_pair("response_type", "code")
        .append_pair("client_id", &cfg.client_id)
        .append_pair("redirect_uri", &redirect_callback)
        .append_pair("scope", "openid profile email")
        .append_pair("state", &state_tok)
        .append_pair("nonce", &nonce)
        .append_pair("code_challenge", &challenge)
        .append_pair("code_challenge_method", "S256");

    Ok(Redirect::temporary(auth_url.as_str()).into_response())
}

#[derive(Deserialize, Default)]
pub struct OidcCallbackQuery {
    pub code: Option<String>,
    pub state: Option<String>,
    pub error: Option<String>,
}

/// `GET /auth/openid/callback` — Validate state, exchange code+PKCE, match/register user, issue tokens.
pub async fn oidc_callback(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<OidcCallbackQuery>,
) -> Result<Response, ApiError> {
    let rate_key = format!(
        "oidc:{}",
        headers
            .get(header::HOST)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("default")
    );
    if state.auth_limiter.is_limited(&rate_key) {
        return Err(ApiError(AppError::TooManyRequests(
            "Too many authentication attempts. Please try again later.".to_string(),
        )));
    }
    if let Some(err) = query.error {
        state.auth_limiter.record_failure(&rate_key);
        return Err(ApiError(AppError::Unauthorized(format!(
            "OIDC provider returned error: {err}"
        ))));
    }
    let code = query
        .code
        .filter(|s| !s.is_empty())
        .ok_or_else(|| ApiError(AppError::BadRequest("Missing OIDC code".to_string())))?;
    let state_param = query
        .state
        .filter(|s| !s.is_empty())
        .ok_or_else(|| ApiError(AppError::BadRequest("Missing OIDC state".to_string())))?;

    let Some(pending) = state.oidc_sessions.take(&state_param) else {
        state.auth_limiter.record_failure(&rate_key);
        return Err(ApiError(AppError::BadRequest(
            "Invalid or expired OIDC state".to_string(),
        )));
    };

    let cfg = load_oidc_settings(&state).await;
    if !cfg.enabled || cfg.token_url.is_empty() {
        return Err(ApiError(AppError::BadRequest(
            "OpenID Connect is not configured".to_string(),
        )));
    }

    let origin = request_origin(&headers);
    let redirect_callback = format!("{origin}/auth/openid/callback");

    // Exchange authorization code for tokens
    let http = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(15))
        .build()
        .map_err(|e| ApiError(AppError::Internal(e.to_string())))?;

    let mut form = vec![
        ("grant_type", "authorization_code"),
        ("code", code.as_str()),
        ("redirect_uri", redirect_callback.as_str()),
        ("client_id", cfg.client_id.as_str()),
        ("code_verifier", pending.pkce_verifier.as_str()),
    ];
    if !cfg.client_secret.is_empty() {
        form.push(("client_secret", cfg.client_secret.as_str()));
    }

    let token_resp = http
        .post(&cfg.token_url)
        .form(&form)
        .send()
        .await
        .map_err(|e| {
            ApiError(AppError::Unauthorized(format!(
                "OIDC token exchange failed: {e}"
            )))
        })?;

    if !token_resp.status().is_success() {
        return Err(ApiError(AppError::Unauthorized(format!(
            "OIDC token endpoint returned HTTP {}",
            token_resp.status()
        ))));
    }
    let token_json: Value = token_resp.json().await.map_err(|e| {
        ApiError(AppError::Unauthorized(format!(
            "Invalid OIDC token JSON: {e}"
        )))
    })?;

    let idp_access_token = token_json
        .get("access_token")
        .and_then(|v| v.as_str())
        .unwrap_or("");

    // Fetch userinfo claims
    let claims: Value = if !cfg.userinfo_url.is_empty() && !idp_access_token.is_empty() {
        let ui_resp = http
            .get(&cfg.userinfo_url)
            .bearer_auth(idp_access_token)
            .send()
            .await
            .map_err(|e| ApiError(AppError::Unauthorized(format!("OIDC userinfo failed: {e}"))))?;
        ui_resp.json().await.unwrap_or_else(|_| json!({}))
    } else if let Some(id_token) = token_json.get("id_token").and_then(|v| v.as_str()) {
        decode_jwt_payload_unverified(id_token).unwrap_or_else(|| json!({}))
    } else {
        json!({})
    };

    let sub = claims
        .get("sub")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            ApiError(AppError::Unauthorized(
                "OIDC response missing sub claim".to_string(),
            ))
        })?;
    let email = claims
        .get("email")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let preferred_username = claims
        .get("preferred_username")
        .or_else(|| claims.get("name"))
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty());

    // Match user by sub -> email/username -> auto-register
    let mut matched_user = find_user_by_oidc_sub(&state, sub).await?;
    if matched_user.is_none() {
        match cfg.match_existing_by.as_str() {
            "email" => {
                if let Some(em) = email {
                    matched_user = find_user_by_email(&state, em).await?;
                }
            }
            "username" => {
                if let Some(un) = preferred_username {
                    matched_user = state.db.find_user_by_username(un).await?;
                }
            }
            _ => {}
        }
    }

    let user = match matched_user {
        Some(u) => u,
        None if cfg.auto_register => {
            let uname = preferred_username.or(email).unwrap_or(sub).to_string();
            let created = state.db.create_user(&uname, email, "", "user").await?;
            // Persist openIdSub on extraData
            let extra = json!({ "openIdSub": sub });
            sqlx::query("UPDATE users SET extraData = ? WHERE id = ?")
                .bind(extra.to_string())
                .bind(&created.id)
                .execute(state.db.write_pool())
                .await
                .map_err(|e| ApiError(AppError::Database(e.to_string())))?;
            created
        }
        None => {
            return Err(ApiError(AppError::Unauthorized(
                "No matching user found and OIDC auto-register is disabled".to_string(),
            )));
        }
    };

    if !user.is_active || user.is_locked {
        return Err(ApiError(AppError::Unauthorized(
            "User account is inactive or locked".to_string(),
        )));
    }

    let access_token = state
        .tokens
        .generate_access_token(&user.id, &user.username)?;
    let refresh_token = TokenManager::generate_refresh_token();
    let expires_at = Utc::now() + Duration::days(REFRESH_TOKEN_TTL_DAYS);
    let ua = headers
        .get(header::USER_AGENT)
        .and_then(|v| v.to_str().ok())
        .map(String::from);
    let _ = state
        .db
        .create_auth_session(&user.id, &refresh_token, None, ua.as_deref(), expires_at)
        .await?;

    let wants_json = headers
        .get(header::ACCEPT)
        .and_then(|v| v.to_str().ok())
        .map(|s| s.contains("application/json"))
        .unwrap_or(false);

    if wants_json {
        let mut browser_user = user.to_browser_json(vec![]);
        browser_user.token = access_token.clone();
        return Ok(Json(json!({
            "user": browser_user,
            "accessToken": access_token,
            "refreshToken": refresh_token,
        }))
        .into_response());
    }

    let mut resp = Redirect::temporary(&pending.callback_url).into_response();
    if let Ok(cookie) = HeaderValue::from_str(&format!(
        "refresh_token={refresh_token}; Path=/; HttpOnly; SameSite=Lax; Max-Age={}",
        REFRESH_TOKEN_TTL_DAYS * 86400
    )) {
        resp.headers_mut().append(header::SET_COOKIE, cookie);
    }
    Ok(resp)
}

#[derive(Deserialize, Default)]
pub struct MobileRedirectQuery {
    pub redirect_uri: Option<String>,
    pub code: Option<String>,
    pub state: Option<String>,
}

/// `GET /auth/openid/mobile-redirect` — Safe redirect helper for mobile OIDC clients.
pub async fn oidc_mobile_redirect(
    State(state): State<AppState>,
    Query(query): Query<MobileRedirectQuery>,
) -> Result<Response, ApiError> {
    let cfg = load_oidc_settings(&state).await;
    let uri = query
        .redirect_uri
        .filter(|s| !s.is_empty())
        .ok_or_else(|| ApiError(AppError::BadRequest("Missing redirect_uri".to_string())))?;

    if !is_allowed_mobile_redirect(&uri, &cfg.mobile_redirect_uris) {
        return Err(ApiError(AppError::Forbidden(
            "Mobile redirect_uri is not in the configured allowlist".to_string(),
        )));
    }

    let mut target = Url::parse(&uri)
        .map_err(|_| ApiError(AppError::BadRequest("Malformed redirect_uri".to_string())))?;
    if let Some(code) = query.code {
        target.query_pairs_mut().append_pair("code", &code);
    }
    if let Some(st) = query.state {
        target.query_pairs_mut().append_pair("state", &st);
    }
    Ok((StatusCode::FOUND, [(header::LOCATION, target.to_string())]).into_response())
}

fn decode_jwt_payload_unverified(jwt: &str) -> Option<Value> {
    let part = jwt.split('.').nth(1)?;
    let bytes = URL_SAFE_NO_PAD.decode(part).ok()?;
    serde_json::from_slice(&bytes).ok()
}

async fn find_user_by_oidc_sub(
    state: &AppState,
    sub: &str,
) -> Result<Option<rustyshelf_core::models::User>, AppError> {
    let id: Option<String> = sqlx::query_scalar(
        "SELECT id FROM users WHERE json_valid(extraData) AND json_extract(extraData, '$.openIdSub') = ? LIMIT 1",
    )
    .bind(sub)
    .fetch_optional(state.db.read_pool())
    .await
    .map_err(|e| AppError::Database(e.to_string()))?;
    match id {
        Some(uid) => state.db.find_user_by_id(&uid).await,
        None => Ok(None),
    }
}

async fn find_user_by_email(
    state: &AppState,
    email: &str,
) -> Result<Option<rustyshelf_core::models::User>, AppError> {
    let id: Option<String> =
        sqlx::query_scalar("SELECT id FROM users WHERE LOWER(email) = LOWER(?) LIMIT 1")
            .bind(email)
            .fetch_optional(state.db.read_pool())
            .await
            .map_err(|e| AppError::Database(e.to_string()))?;
    match id {
        Some(uid) => state.db.find_user_by_id(&uid).await,
        None => Ok(None),
    }
}
