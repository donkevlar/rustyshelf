use dashmap::DashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Default 10-minute TTL matching upstream `OidcAuthStrategy.openIdAuthSession`.
pub const OIDC_SESSION_TTL: Duration = Duration::from_secs(600);
/// Hard cap on pending OIDC sessions to prevent memory exhaustion under abuse.
pub const MAX_OIDC_SESSIONS: usize = 1024;

#[derive(Debug, Clone)]
pub struct OidcPendingSession {
    pub state: String,
    pub nonce: String,
    pub pkce_verifier: String,
    pub callback_url: String,
    pub is_mobile: bool,
    pub created_at: Instant,
}

/// TTL-enforced OIDC auth session map with automatic expiry cleanup.
#[derive(Clone)]
pub struct OidcSessionStore {
    ttl: Duration,
    entries: Arc<DashMap<String, OidcPendingSession>>,
}

impl Default for OidcSessionStore {
    fn default() -> Self {
        Self::new(OIDC_SESSION_TTL)
    }
}

impl OidcSessionStore {
    pub fn new(ttl: Duration) -> Self {
        Self {
            ttl,
            entries: Arc::new(DashMap::new()),
        }
    }

    pub fn insert(&self, state: String, session: OidcPendingSession) {
        self.purge_expired();
        if self.entries.len() >= MAX_OIDC_SESSIONS {
            if let Some(oldest_key) = self
                .entries
                .iter()
                .min_by_key(|e| e.value().created_at)
                .map(|e| e.key().clone())
            {
                self.entries.remove(&oldest_key);
            }
        }
        self.entries.insert(state, session);
    }

    pub fn take(&self, state: &str) -> Option<OidcPendingSession> {
        self.purge_expired();
        self.entries.remove(state).and_then(|(_, s)| {
            if s.created_at.elapsed() <= self.ttl {
                Some(s)
            } else {
                None
            }
        })
    }

    pub fn purge_expired(&self) {
        let ttl = self.ttl;
        self.entries.retain(|_, v| v.created_at.elapsed() <= ttl);
    }

    pub fn len(&self) -> usize {
        self.purge_expired();
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn expires_abandoned_oidc_sessions_after_ttl() {
        let store = OidcSessionStore::new(Duration::from_millis(20));
        store.insert(
            "state-1".into(),
            OidcPendingSession {
                state: "state-1".into(),
                nonce: "n1".into(),
                pkce_verifier: "v1".into(),
                callback_url: "/".into(),
                is_mobile: false,
                created_at: Instant::now() - Duration::from_millis(50),
            },
        );
        assert!(store.take("state-1").is_none());
        assert!(store.is_empty());
    }
}
