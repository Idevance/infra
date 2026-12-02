use crate::store::{Clock, TokenStore, TokenStoreError};
use async_trait::async_trait;
use chrono::{DateTime, Duration, Utc};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use crate::store::{ClientView, OAuthClientStore, OAuthClientStoreError};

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
        let _ = self.try_mark_refresh_jti(jti, ttl_sec).await?;
        Ok(())
    }

    async fn try_mark_refresh_jti(&self, jti: &str, ttl_sec: i64) -> Result<bool, TokenStoreError> {
        let mut guard = self.state.lock().expect("in-memory store lock poisoned");
        Self::check_forced_error(&guard)?;
        let now = self.clock.now();
        if guard.refresh_markers.get(jti).is_some_and(|exp| *exp > now) {
            return Ok(false);
        }
        let expires_at = now + Duration::seconds(ttl_sec);
        guard.refresh_markers.insert(jti.to_string(), expires_at);
        Ok(true)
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

// ---------------------------------------------------------------------------
// InMemoryOAuthClientStore (WP-1C-S1)
// ---------------------------------------------------------------------------

/// `%kw%` LIKE matcher: wraps `filter` with leading/trailing `%` then runs the
/// single-width DP below. Copied from
/// `services/file-service/src/store/in_memory.rs` (WP-1C-02) per the store
/// template; matches `client_id` OR `name` in the OAuth client listing.
///
/// Documented dialect gaps (NOT emulated, mirrored from the file-service
/// matcher header):
/// - Backslash: MySQL (default `NO_BACKSLASH_ESCAPES` off) and PostgreSQL both
///   treat `\` as the default LIKE escape character. This matcher treats `\`
///   as a literal character; filters containing `\` are outside the InMemory
///   contract.
/// - Case sensitivity: this matcher is case-sensitive, which matches
///   PostgreSQL LIKE but NOT MySQL's default `*_ai_ci` collations (LIKE is
///   case-insensitive there). InMemory case behavior does not represent
///   production collations; keyword-case assertions are excluded from the
///   store contract (see `tests/oauth_client_store_contract_test.rs`).
fn sql_like_contains(text: &str, filter: &str) -> bool {
    let mut pattern: Vec<char> = Vec::with_capacity(filter.chars().count() + 2);
    pattern.push('%');
    pattern.extend(filter.chars());
    pattern.push('%');
    let chars: Vec<char> = text.chars().collect();
    like_match(&chars, &pattern)
}

/// Classic single-width DP over `(text prefix, pattern prefix)` states:
/// `dp[j] == true` iff `text[..i]` matches `pattern[..j]`. Rolled row by row
/// over the text with only one `Vec<bool>` alive per step.
fn like_match(text: &[char], pattern: &[char]) -> bool {
    let m = pattern.len();
    // Row i=0: the empty text matches only a (possibly empty) leading run of '%'.
    let mut dp: Vec<bool> = {
        let mut row = vec![false; m + 1];
        row[0] = true;
        for j in 1..=m {
            row[j] = row[j - 1] && pattern[j - 1] == '%';
        }
        row
    };
    for &tc in text {
        let mut next = vec![false; m + 1];
        // Empty pattern never matches a non-empty text.
        next[0] = dp[0] && m > 0 && pattern[0] == '%';
        for (j, &pc) in pattern.iter().enumerate() {
            next[j + 1] = match pc {
                '%' => next[j] || dp[j + 1],
                '_' => dp[j],
                c => dp[j] && tc == c,
            };
        }
        dp = next;
    }
    dp[m]
}

#[derive(Debug, Clone)]
struct ClientRowEntry {
    client: crate::models::oauth_client::Client,
    created_at: DateTime<Utc>,
    updated_at: DateTime<Utc>,
}

#[derive(Debug, Default)]
struct ClientInnerState {
    rows: HashMap<String, ClientRowEntry>,
    forced_error: Option<String>,
}

/// Pure in-memory `OAuthClientStore` for fast, isolated, database-free tests.
///
/// Mirrors `SqlOAuthClientStore` semantics:
/// - `HashMap` storage keyed by `client_id`; no disk or network I/O, no clock
///   injection (rows are stamped with `Utc::now()` at insert/update time; the
///   SQL `created_at DESC` ordering is mirrored, but same-timestamp ties are
///   unordered and must not be asserted).
/// - Duplicate-key `insert` is an error (`Backend`), mirroring the bare-INSERT
///   PK conflict of the SQL implementation — exactly one concurrent winner.
/// - `update_fields` / `update_secret_hash` return `true` iff the row exists
///   (PostgreSQL affected-row semantics; MySQL may report 0 affected rows when
///   values are unchanged — documented dialect gap, excluded from contracts).
#[derive(Clone, Default)]
pub struct InMemoryOAuthClientStore {
    state: Arc<Mutex<ClientInnerState>>,
}

impl InMemoryOAuthClientStore {
    pub fn new() -> Self {
        Self::default()
    }

    /// Inject a backend error for subsequent calls (pass `None` to clear).
    /// Used to verify error propagation and `OAuthClientStoreError` mapping.
    pub fn set_forced_error(&self, err: Option<String>) {
        let mut guard = self.state.lock().expect("in-memory store lock poisoned");
        guard.forced_error = err;
    }

    fn check_forced_error(guard: &ClientInnerState) -> Result<(), OAuthClientStoreError> {
        if let Some(ref msg) = guard.forced_error {
            return Err(OAuthClientStoreError::Backend(msg.clone()));
        }
        Ok(())
    }
}

#[async_trait]
impl OAuthClientStore for InMemoryOAuthClientStore {
    async fn find(
        &self,
        client_id: &str,
    ) -> Result<Option<crate::models::oauth_client::Client>, OAuthClientStoreError> {
        let guard = self.state.lock().expect("in-memory store lock poisoned");
        Self::check_forced_error(&guard)?;
        Ok(guard.rows.get(client_id).map(|e| e.client.clone()))
    }

    async fn insert(
        &self,
        c: &crate::models::oauth_client::Client,
    ) -> Result<(), OAuthClientStoreError> {
        let mut guard = self.state.lock().expect("in-memory store lock poisoned");
        Self::check_forced_error(&guard)?;
        if guard.rows.contains_key(&c.client_id) {
            // Mirror the bare-INSERT duplicate-PK error of the SQL backend.
            return Err(OAuthClientStoreError::Backend(format!(
                "duplicate oauth client id: {}",
                c.client_id
            )));
        }
        let now = Utc::now();
        guard.rows.insert(
            c.client_id.clone(),
            ClientRowEntry {
                client: c.clone(),
                created_at: now,
                updated_at: now,
            },
        );
        Ok(())
    }

    async fn count(&self) -> Result<i64, OAuthClientStoreError> {
        let guard = self.state.lock().expect("in-memory store lock poisoned");
        Self::check_forced_error(&guard)?;
        Ok(guard.rows.len() as i64)
    }

    async fn list(
        &self,
        keyword: Option<&str>,
        status: Option<&str>,
        page: u32,
        size: u32,
    ) -> Result<(Vec<ClientView>, i64), OAuthClientStoreError> {
        let guard = self.state.lock().expect("in-memory store lock poisoned");
        Self::check_forced_error(&guard)?;
        let page = page.max(1);
        let size = size.clamp(1, 200);
        let offset: i64 = ((page - 1) as i64) * (size as i64);
        let kw_pat = keyword
            .map(|k| format!("%{}%", k))
            .unwrap_or_else(|| "%".into());

        // Shared filter predicate keeps COUNT == list semantics (like the SQL
        // QueryBuilder arms sharing their WHERE clauses).
        let matches = |e: &ClientRowEntry| -> bool {
            if let Some(s) = status {
                if e.client.status != s {
                    return false;
                }
            }
            sql_like_contains(&e.client.client_id, &kw_pat)
                || sql_like_contains(&e.client.name, &kw_pat)
        };

        let mut rows: Vec<&ClientRowEntry> = guard.rows.values().filter(|e| matches(e)).collect();
        // SQL: ORDER BY created_at DESC. Same-timestamp ties are unordered by
        // the SQL spec (and by HashMap iteration) — tests must not assert them.
        rows.sort_by_key(|e| std::cmp::Reverse(e.created_at));
        let total = rows.len() as i64;
        let page_rows: Vec<ClientView> = rows
            .into_iter()
            .skip(offset.max(0) as usize)
            .take(size as usize)
            .map(|e| ClientView {
                client_id: e.client.client_id.clone(),
                name: e.client.name.clone(),
                permissions: e.client.permissions.clone(),
                grant_types: e.client.grant_types.clone(),
                access_token_ttl_sec: e.client.access_token_ttl_sec,
                refresh_token_ttl_sec: e.client.refresh_token_ttl_sec,
                status: e.client.status.clone(),
                user_id: e.client.user_id.clone(),
                expires_at: e.client.expires_at,
                created_at: e.created_at,
                updated_at: e.updated_at,
            })
            .collect();
        Ok((page_rows, total))
    }

    async fn update_fields(
        &self,
        client_id: &str,
        name: String,
        permissions: Vec<String>,
        grant_types: Vec<String>,
        access_token_ttl_sec: i64,
        refresh_token_ttl_sec: i64,
        status: String,
    ) -> Result<bool, OAuthClientStoreError> {
        let mut guard = self.state.lock().expect("in-memory store lock poisoned");
        Self::check_forced_error(&guard)?;
        let Some(entry) = guard.rows.get_mut(client_id) else {
            return Ok(false);
        };
        entry.client.name = name;
        entry.client.permissions = permissions;
        entry.client.grant_types = grant_types;
        entry.client.access_token_ttl_sec = access_token_ttl_sec;
        entry.client.refresh_token_ttl_sec = refresh_token_ttl_sec;
        entry.client.status = status;
        entry.updated_at = Utc::now();
        Ok(true)
    }

    async fn update_secret_hash(
        &self,
        client_id: &str,
        secret_hash: &str,
    ) -> Result<bool, OAuthClientStoreError> {
        let mut guard = self.state.lock().expect("in-memory store lock poisoned");
        Self::check_forced_error(&guard)?;
        let Some(entry) = guard.rows.get_mut(client_id) else {
            return Ok(false);
        };
        entry.client.client_secret_hash = secret_hash.to_string();
        entry.updated_at = Utc::now();
        Ok(true)
    }

    async fn delete(&self, client_id: &str) -> Result<bool, OAuthClientStoreError> {
        let mut guard = self.state.lock().expect("in-memory store lock poisoned");
        Self::check_forced_error(&guard)?;
        Ok(guard.rows.remove(client_id).is_some())
    }
}
