use chrono::{Duration, Utc};
use jsonwebtoken::{decode, encode, Algorithm, DecodingKey, EncodingKey, Header, Validation};
use rand::RngCore;
use rustyshelf_core::{AppError, AppResult};
use serde::{Deserialize, Serialize};

pub const ACCESS_TOKEN_TTL_HOURS: i64 = 12;
pub const REFRESH_TOKEN_TTL_DAYS: i64 = 30;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AccessTokenClaims {
    pub user_id: String,
    pub username: String,
    #[serde(default = "default_access_type")]
    pub token_type: String,
    pub exp: usize,
    pub iat: usize,
}

fn default_access_type() -> String {
    "access".to_string()
}

#[derive(Clone)]
pub struct TokenManager {
    encoding_key: EncodingKey,
    decoding_key: DecodingKey,
}

impl TokenManager {
    pub fn new(secret: &str) -> Self {
        Self {
            encoding_key: EncodingKey::from_secret(secret.as_bytes()),
            decoding_key: DecodingKey::from_secret(secret.as_bytes()),
        }
    }

    /// Generate an HS256 JWT access token (12h TTL).
    pub fn generate_access_token(&self, user_id: &str, username: &str) -> AppResult<String> {
        let now = Utc::now();
        let exp = (now + Duration::hours(ACCESS_TOKEN_TTL_HOURS)).timestamp() as usize;
        let claims = AccessTokenClaims {
            user_id: user_id.to_string(),
            username: username.to_string(),
            token_type: "access".to_string(),
            exp,
            iat: now.timestamp() as usize,
        };
        encode(&Header::new(Algorithm::HS256), &claims, &self.encoding_key)
            .map_err(|e| AppError::Internal(format!("JWT encode failed: {e}")))
    }

    /// Validate a JWT access token. Strictly rejects refresh tokens presented as access tokens.
    pub fn validate_access_token(&self, token: &str) -> AppResult<AccessTokenClaims> {
        let mut validation = Validation::new(Algorithm::HS256);
        validation.validate_exp = true;
        let data = decode::<AccessTokenClaims>(token, &self.decoding_key, &validation)
            .map_err(|_| AppError::Unauthorized("Invalid or expired access token".to_string()))?;

        if data.claims.token_type != "access" {
            return Err(AppError::Unauthorized(
                "Refresh tokens cannot be used for API authentication".to_string(),
            ));
        }

        Ok(data.claims)
    }

    /// Generate a cryptographically random 48-byte hex opaque refresh token.
    pub fn generate_refresh_token() -> String {
        let mut buf = [0u8; 48];
        rand::thread_rng().fill_bytes(&mut buf);
        hex::encode(buf)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_access_tokens_and_rejects_refresh_type() {
        let tm = TokenManager::new("test-secret-key-1234567890");
        let access = tm.generate_access_token("u-1", "alice").unwrap();
        let claims = tm.validate_access_token(&access).unwrap();
        assert_eq!(claims.user_id, "u-1");
        assert_eq!(claims.username, "alice");

        // Mint a refresh-typed JWT and ensure it is rejected by validate_access_token
        let fake_refresh = encode(
            &Header::new(Algorithm::HS256),
            &AccessTokenClaims {
                user_id: "u-1".into(),
                username: "alice".into(),
                token_type: "refresh".into(),
                exp: (Utc::now() + Duration::hours(1)).timestamp() as usize,
                iat: Utc::now().timestamp() as usize,
            },
            &tm.encoding_key,
        )
        .unwrap();
        assert!(tm.validate_access_token(&fake_refresh).is_err());
    }
}
