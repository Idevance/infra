use crate::store::{Clock, TokenStore, TokenStoreError};
use async_trait::async_trait;
use chrono::{DateTime, Duration, Utc};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

/// Deterministic manual clock for TTL and boundary testing without `sleep`.
#[derive(Debug, Clone)]
pub struct ManualClock {
    now: Arc<Mutex<DateTime<Utc>>>,
}

impl ManualClock {
    pub fn new(initial: DateTime<Utc>) -> Self {
        Self {
            now: Arc::new(Mutex::new(initial)),
        }
    }

    pub fn from_timestamp(secs: i64) -> Self {
        let dt = DateTime::<Utc>::from_timestamp(secs, 0).expect("valid unix timestamp");
        Self::new(dt)
    }

    pub fn advance(&self, delta: Duration) {
        let mut guard = self.now.lock().expect("manual clock lock poisoned");
        *guard += delta;
    }

    pub fn advance_secs(&self, secs: i64) {
        self.advance(Duration::seconds(secs));
    }

    pub fn set(&self, dt: DateTime<Utc>) {
        let mut guard = self.now.lock().expect("manual clock lock poisoned");
        *guard = dt;
    }
}

impl Default for ManualClock {
    fn default() -> Self {
        // Fixed deterministic epoch: 2026-01-01T00:00:00Z
        Self::from_timestamp(1_767_225_600)
    }
}

impl Clock for ManualClock {
    fn now(&self) -> DateTime<Utc> {
        *self.now.lock().expect("manual clock lock poisoned")
    }
}

#[derive(Debug, Clone)]
struct AuthCodeEntry {
    user_id: String,
    expires_at: DateTime<Utc>,
    consumed_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Default)]
struct InnerState {
    revoked_jtis: HashMap<String, DateTime<Utc>>,
    refresh_markers: HashMap<String, DateTime<Utc>>,
    auth_codes: HashMap<String, AuthCodeEntry>,
    forced_error: Option<String>,
}

/// Pure in-memory `TokenStore` for fast, isolated, database-free business tests.
///
/// Mirrors `SqlTokenStore` semantics:
/// - `HashMap` storage, no disk or network I/O
/// - Duplicate-key inserts are idempotent no-ops (preserving original row)
/// - Strict `expires_at > now` TTL check (matching SQL `expires_at > NOW()`)
/// - Single-mutex atomic one-time `consume_auth_code`
#[derive(Clone)]
pub struct InMemoryTokenStore {
    state: Arc<Mutex<InnerState>>,
    clock: Arc<dyn Clock>,
}

impl InMemoryTokenStore {
    pub fn new(clock: Arc<dyn Clock>) -> Self {
        Self {
            state: Arc::new(Mutex::new(InnerState::default())),
            clock,
        }
    }

    /// Create an isolated store paired with its own `ManualClock`.
    pub fn with_manual_clock() -> (Self, Arc<ManualClock>) {
        let clock = Arc::new(ManualClock::default());
        let store = Self::new(clock.clone());
        (store, clock)
    }

    /// Inject a backend error for subsequent calls (pass `None` to clear).
    /// Used to verify error propagation and `TokenStoreError` mapping.
    pub fn set_forced_error(&self, err: Option<String>) {
        let mut guard = self.state.lock().expect("in-memory store lock poisoned");
        guard.forced_error = err;
    }

    fn check_forced_error(guard: &InnerState) -> Result<(), TokenStoreError> {
        if let Some(ref msg) = guard.forced_error {
            return Err(TokenStoreError::Backend(msg.clone()));
        }
        Ok(())
    }
}

impl Default for InMemoryTokenStore {
    fn default() -> Self {
        Self::new(Arc::new(ManualClock::default()))
    }
}

#[async_trait]
impl TokenStore for InMemoryTokenStore {
    async fn revoke_jti(&self, jti: &str, ttl_sec: i64) -> Result<(), TokenStoreError> {
        let mut guard = self.state.lock().expect("in-memory store lock poisoned");
        Self::check_forced_error(&guard)?;
        let expires_at = self.clock.now() + Duration::seconds(ttl_sec);
        // Mirror SQL duplicate-PK idempotency: keep existing entry if present.
        guard
            .revoked_jtis
            .entry(jti.to_string())
            .or_insert(expires_at);
        Ok(())
    }

    async fn is_jti_revoked(&self, jti: &str) -> Result<bool, TokenStoreError> {
        let guard = self.state.lock().expect("in-memory store lock poisoned");
        Self::check_forced_error(&guard)?;
        let now = self.clock.now();
        Ok(guard.revoked_jtis.get(jti).is_some_and(|exp| *exp > now))
    }

    async fn mark_refresh_jti(&self, jti: &str, ttl_sec: i64) -> Result<(), TokenStoreError> {
        let mut guard = self.state.lock().expect("in-memory store lock poisoned");
        Self::check_forced_error(&guard)?;
        let expires_at = self.clock.now() + Duration::seconds(ttl_sec);
        guard
            .refresh_markers
            .entry(jti.to_string())
            .or_insert(expires_at);
        Ok(())
    }

    async fn is_refresh_jti_marked(&self, jti: &str) -> Result<bool, TokenStoreError> {
        let guard = self.state.lock().expect("in-memory store lock poisoned");
        Self::check_forced_error(&guard)?;
        let now = self.clock.now();
        Ok(guard.refresh_markers.get(jti).is_some_and(|exp| *exp > now))
    }

    async fn save_auth_code(
        &self,
        code: &str,
        user_id: &str,
        ttl_sec: i64,
    ) -> Result<(), TokenStoreError> {
        let mut guard = self.state.lock().expect("in-memory store lock poisoned");
        Self::check_forced_error(&guard)?;
        let expires_at = self.clock.now() + Duration::seconds(ttl_sec);
        guard
            .auth_codes
            .entry(code.to_string())
            .or_insert(AuthCodeEntry {
                user_id: user_id.to_string(),
                expires_at,
                consumed_at: None,
            });
        Ok(())
    }

    async fn consume_auth_code(&self, code: &str) -> Result<Option<String>, TokenStoreError> {
        let mut guard = self.state.lock().expect("in-memory store lock poisoned");
        Self::check_forced_error(&guard)?;
        let now = self.clock.now();
        let Some(entry) = guard.auth_codes.get_mut(code) else {
            return Ok(None);
        };
        if entry.consumed_at.is_some() || entry.expires_at <= now {
            return Ok(None);
        }
        entry.consumed_at = Some(now);
        Ok(Some(entry.user_id.clone()))
    }
}
