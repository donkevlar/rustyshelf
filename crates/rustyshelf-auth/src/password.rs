use rustyshelf_core::{AppError, AppResult};

/// Default bcrypt cost matching upstream Audiobookshelf security posture.
pub const BCRYPT_COST: u32 = 10;

/// Hash a plaintext password with bcrypt.
pub fn hash_password(plaintext: &str) -> AppResult<String> {
    bcrypt::hash(plaintext, BCRYPT_COST)
        .map_err(|e| AppError::Internal(format!("Password hashing failed: {e}")))
}

/// Verify a plaintext password against an existing bcrypt hash (`$2a$`, `$2b$`, `$2y$`),
/// providing 100% migration compatibility with Node `bcryptjs` hashes from `absdatabase.sqlite`.
pub fn verify_password(plaintext: &str, hash: &str) -> bool {
    if hash.is_empty() {
        return false;
    }
    bcrypt::verify(plaintext, hash).unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hashes_and_verifies_passwords() {
        let hash = hash_password("s3cr3t-p@ss!").unwrap();
        assert!(verify_password("s3cr3t-p@ss!", &hash));
        assert!(!verify_password("wrong", &hash));
        assert!(!verify_password("s3cr3t-p@ss!", ""));
    }
}
