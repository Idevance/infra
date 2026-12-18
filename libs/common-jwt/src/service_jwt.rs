use crate::sign_token;
use serde::Deserialize;
use std::collections::HashMap;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use thiserror::Error;
use tokio::sync::{watch, RwLock};

#[derive(Clone, Debug)]
pub struct ServiceJwtConfig {
    pub token_service_url: String,
    pub bootstrap_token: String,
    pub caller_service_name: String,
    pub caller_tenant: i64,
    pub refresh_skew: Duration,
    pub request_timeout: Duration,
}

#[derive(Error, Debug)]
pub enum ServiceJwtError {
    #[error("token-service request failed: {0}")]
    TokenServiceUnavailable(#[from] reqwest::Error),
    /// Transport failure surfaced to singleflight WAITERS: the leader's
    /// original `reqwest::Error` is neither `Clone` nor publicly
    /// constructible, so waiters cannot rebuild it. They instead get this
    /// variant — the same token-service-unavailable classification with the
    /// same Display prefix and the original diagnostics as a message.
    #[error("token-service request failed: {0}")]
    TokenServiceUnavailableMessage(String),
    #[error("token-service response parse failed: {0}")]
    ParseFailed(String),
    #[error("auth failure: {0}")]
    AuthFailed(String),
    #[error("internal: {0}")]
    Internal(String),
}

struct ServiceJwtInner {
    tokens: HashMap<String, String>, // cache key -> JWT
    expires_at: HashMap<String, Instant>,
    /// Mint params per cache key, so the background refresh loop can re-mint
    /// without knowing how the key was created. Key = "target" (legacy
    /// fixed-tenant path) or "target:tid:ct" (per-tenant path).
    params: HashMap<String, (String, i64, bool)>,
}

/// Cloneable classification of one mint failure, published by the leader and
/// reconstructed by every waiter on that flight, so leader and waiters always
/// observe the SAME error classification for one shared mint.
///
/// `ServiceJwtError` itself cannot be shared: it is not `Clone` because
/// `TokenServiceUnavailable` owns a `reqwest::Error`, which holds a boxed
/// source chain and has no public constructor. The failure is therefore
/// carried as a classification tag plus the original diagnostic message.
#[derive(Clone, Debug, PartialEq)]
enum MintFailure {
    /// Token-service request failed at the transport/HTTP level (connect
    /// error, timeout, non-success status). The original `reqwest::Error`
    /// cannot be rebuilt, so this carries its formatted message and
    /// reconstructs as `ServiceJwtError::TokenServiceUnavailableMessage`.
    Transport(String),
    ParseFailed(String),
    AuthFailed(String),
    Internal(String),
}

impl MintFailure {
    /// Capture the leader error's classification and diagnostics.
    fn classify(e: &ServiceJwtError) -> Self {
        match e {
            ServiceJwtError::TokenServiceUnavailable(err) => {
                MintFailure::Transport(err.to_string())
            }
            ServiceJwtError::TokenServiceUnavailableMessage(msg) => {
                MintFailure::Transport(msg.clone())
            }
            ServiceJwtError::ParseFailed(msg) => MintFailure::ParseFailed(msg.clone()),
            ServiceJwtError::AuthFailed(msg) => MintFailure::AuthFailed(msg.clone()),
            ServiceJwtError::Internal(msg) => MintFailure::Internal(msg.clone()),
        }
    }

    /// Rebuild an error of the SAME variant/classification for waiters.
    fn into_service_jwt_error(self) -> ServiceJwtError {
        match self {
            MintFailure::Transport(msg) => ServiceJwtError::TokenServiceUnavailableMessage(msg),
            MintFailure::ParseFailed(msg) => ServiceJwtError::ParseFailed(msg),
            MintFailure::AuthFailed(msg) => ServiceJwtError::AuthFailed(msg),
            MintFailure::Internal(msg) => ServiceJwtError::Internal(msg),
        }
    }
}

/// Outcome of one in-flight mint, published by the leader and shared with
/// all waiters on that cache key.
type SharedMintOutcome = Arc<Result<String, MintFailure>>;

/// Registration slot for the mint currently running for one cache key.
/// Waiters clone the receiver; the leader publishes exactly one
/// `Some(outcome)` before its guard drops.
struct FlightHandle {
    rx: watch::Receiver<Option<SharedMintOutcome>>,
    /// Test-only deterministic synchronization (final SJA-01 acceptance
    /// round), compiled out of production builds entirely: every waiter that
    /// joins this flight releases one permit, so the in-crate singleflight
    /// failure tests can await registration of EVERY expected waiter instead
    /// of guessing with delays.
    #[cfg(test)]
    waiter_joined: Arc<tokio::sync::Semaphore>,
}

/// Held by the leader for the duration of one mint.
///
/// Lock lifecycle / cancellation safety: dropping this guard — after normal
/// completion, when the leader's future is cancelled mid-`await`, or during
/// a panic unwind — synchronously removes the registry entry and closes the
/// channel. A key therefore can never stay blocked forever: waiters see the
/// closed channel immediately and get a recoverable error, and the next
/// caller becomes a fresh leader. The entry cannot be overwritten by a new
/// registration while we hold it: registrations only insert when the key is
/// absent, which cannot happen before this removal.
struct InflightLeader<'a> {
    inflight: &'a Mutex<HashMap<String, FlightHandle>>,
    key: String,
    tx: watch::Sender<Option<SharedMintOutcome>>,
}

impl Drop for InflightLeader<'_> {
    fn drop(&mut self) {
        self.inflight
            .lock()
            .expect("service-jwt inflight registry poisoned")
            .remove(&self.key);
    }
}

pub struct ServiceJwtCache {
    inner: Arc<RwLock<ServiceJwtInner>>,
    /// Singleflight registry: cache key -> in-flight mint.
    ///
    /// Lock lifecycle: this `Mutex` is held ONLY for the O(1) synchronous
    /// map operations in `mint()` (lookup / insert / remove). It is never
    /// held across an `.await` and never during the HTTP call, so it cannot
    /// serialize network traffic: different cache keys mint fully in
    /// parallel. Entries live exactly as long as their mint (removed by the
    /// leader guard's `Drop`), so the map cannot grow without bound.
    inflight: Mutex<HashMap<String, FlightHandle>>,
    /// Test-only deterministic synchronization (final SJA-01 acceptance
    /// round), compiled out of production builds entirely: released with one
    /// permit when a flight is registered, so the in-crate singleflight
    /// failure tests can await the leader's registration instead of guessing
    /// with delays.
    #[cfg(test)]
    flight_registered: Arc<tokio::sync::Semaphore>,
    config: ServiceJwtConfig,
    http: reqwest::Client,
    private_key_pem: String,
    /// Single-start guard for the background renewal loop (SJA-02, T-10):
    /// exactly one loop may ever run per cache instance. Restarting a
    /// stopped loop requires a fresh cache, matching the per-service
    /// lifetime model.
    loop_started: AtomicBool,
}

#[derive(Deserialize)]
struct MintResponse {
    access_token: String,
    expires_in: i64,
}

impl ServiceJwtCache {
    pub fn new(config: ServiceJwtConfig, http: reqwest::Client, private_key_pem: String) -> Self {
        Self {
            inner: Arc::new(RwLock::new(ServiceJwtInner {
                tokens: HashMap::new(),
                expires_at: HashMap::new(),
                params: HashMap::new(),
            })),
            inflight: Mutex::new(HashMap::new()),
            #[cfg(test)]
            flight_registered: Arc::new(tokio::sync::Semaphore::new(0)),
            config,
            http,
            private_key_pem,
            loop_started: AtomicBool::new(false),
        }
    }

    /// Get service-jwt for a target. Triggers a refresh if cache empty or
    /// within `refresh_skew` of expiry.
    pub async fn get(&self, target: &str) -> Result<String, ServiceJwtError> {
        let key = self.tenant_key(target, self.config.caller_tenant, false);
        // Fast path: try cache
        if let Some(tok) = self.try_get_cached(&key).await {
            return Ok(tok);
        }
        // Cold path or near-expiry: refresh
        self.mint(&key, target, self.config.caller_tenant, false)
            .await
    }

    async fn try_get_cached(&self, target: &str) -> Option<String> {
        let g = self.inner.try_read().ok()?;
        let tok = g.tokens.get(target).cloned()?;
        let exp = g.expires_at.get(target).copied()?;
        if exp.duration_since(Instant::now()) > self.config.refresh_skew {
            Some(tok)
        } else {
            None
        }
    }

    /// Force mint a new service-jwt for `target` and cache it.
    pub async fn refresh(&self, target: &str) -> Result<String, ServiceJwtError> {
        let key = self.tenant_key(target, self.config.caller_tenant, false);
        self.mint(&key, target, self.config.caller_tenant, false)
            .await
    }

    /// One-time recovery after a downstream service rejected this cache's
    /// service JWT with HTTP 401 (SJA-03): conditionally invalidate the
    /// cached token, then serve a usable token through the normal `get()`
    /// path.
    ///
    /// Conditional invalidation (SJA-03 OD-1): the cache entry is removed
    /// ONLY while it still holds EXACTLY `rejected_token`. A stale request's
    /// late 401 must never delete a newer token that a concurrent request or
    /// the SJA-02 background renewal already installed — in that case the
    /// newer token survives untouched and no extra mint happens. The mint
    /// `params` entry is always preserved so the background renewal loop
    /// keeps re-minting the same identity for this key.
    ///
    /// Lock discipline (SJA-03 OD-6): the comparison and removal happen
    /// atomically under one cache write acquisition, and the guard is
    /// dropped BEFORE the network await — no lock is held across `get()`.
    /// The subsequent `get()` reuses the existing machinery unchanged: a
    /// cold cache recovers through `mint()` with its SJA-01 per-key
    /// singleflight, an already-updated cache returns its newer token
    /// directly. Only the caller decides when to invoke this (exact HTTP
    /// 401 on an audited path); 403 / other statuses must never reach it.
    pub async fn recover_after_unauthorized(
        &self,
        target: &str,
        rejected_token: &str,
    ) -> Result<String, ServiceJwtError> {
        let key = self.tenant_key(target, self.config.caller_tenant, false);
        {
            let mut g = self.inner.write().await;
            if g.tokens
                .get(&key)
                .is_some_and(|cached| cached == rejected_token)
            {
                g.tokens.remove(&key);
                g.expires_at.remove(&key);
            }
        }
        self.get(target).await
    }

    /// Cache key for a per-tenant mint. The legacy fixed-tenant path keeps
    /// the plain `target` key so existing deployments are unaffected.
    fn tenant_key(&self, target: &str, tid: i64, ct: bool) -> String {
        if ct {
            format!("{target}:{tid}:ct")
        } else {
            format!("{target}:{tid}")
        }
    }

    /// Multi-tenant mint: service-jwt with `aud=target, tid=<tid>` (and
    /// `ct=true` for cross-tenant callers). Required when the calling service
    /// serves many tenants (e.g. a business API proxying file uploads on
    /// behalf of its users): the downstream tenant scope is derived from the
    /// token's `tid` claim, not from any request field. Tokens are cached per
    /// `(target, tid, ct)`; a per-tenant mint never disturbs the legacy
    /// fixed-tenant cache entry.
    pub async fn get_for_tenant(
        &self,
        target: &str,
        tid: i64,
        cross_tenant: bool,
    ) -> Result<String, ServiceJwtError> {
        let key = self.tenant_key(target, tid, cross_tenant);
        if let Some(tok) = self.try_get_cached(&key).await {
            return Ok(tok);
        }
        self.mint(&key, target, tid, cross_tenant).await
    }

    /// Mint with explicit params and store under `key`, coordinated per
    /// cache key (singleflight): concurrent callers on the same key share
    /// ONE mint, different keys mint fully in parallel.
    ///
    /// Flow: register-or-join under a short synchronous lock (never across
    /// an await) → the leader performs the HTTP call with no lock held →
    /// the leader writes the cache, then publishes the result on a `watch`
    /// channel for the waiters. The leader's guard removes the registry
    /// entry on drop, so a cancelled or panicked leader can never leave the
    /// key permanently blocked. The `params` entry is written here so the
    /// background refresh loop can re-mint without knowing how the key was
    /// created.
    async fn mint(
        &self,
        key: &str,
        target: &str,
        tid: i64,
        ct: bool,
    ) -> Result<String, ServiceJwtError> {
        enum Flight<'a> {
            /// We registered first: perform the mint and publish the result.
            Leader(InflightLeader<'a>),
            /// Someone else is already minting this key: share their result.
            Waiter(watch::Receiver<Option<SharedMintOutcome>>),
        }

        let flight = {
            let mut registry = self
                .inflight
                .lock()
                .expect("service-jwt inflight registry poisoned");
            match registry.get(key) {
                Some(handle) => {
                    // Test-only deterministic sync (compiled out of
                    // production builds): signal this join.
                    #[cfg(test)]
                    handle.waiter_joined.add_permits(1);
                    Flight::Waiter(handle.rx.clone())
                }
                None => {
                    let (tx, rx) = watch::channel(None);
                    registry.insert(
                        key.to_string(),
                        FlightHandle {
                            rx,
                            #[cfg(test)]
                            waiter_joined: Arc::new(tokio::sync::Semaphore::new(0)),
                        },
                    );
                    // Test-only deterministic sync (compiled out of
                    // production builds): signal flight registration.
                    #[cfg(test)]
                    self.flight_registered.add_permits(1);
                    Flight::Leader(InflightLeader {
                        inflight: &self.inflight,
                        key: key.to_string(),
                        tx,
                    })
                }
            }
        };

        match flight {
            Flight::Leader(leader) => {
                let (ret, published) = match self.mint_http(target, tid, ct).await {
                    Ok((token, expires_at)) => {
                        // Write the cache BEFORE publishing: once the result
                        // is published, fresh callers take the cache fast
                        // path instead of starting another mint.
                        self.cache_put(key, target, tid, ct, &token, expires_at)
                            .await;
                        let published: SharedMintOutcome = Arc::new(Ok(token.clone()));
                        (Ok(token), published)
                    }
                    Err(e) => {
                        // Waiters share the classification + diagnostics via
                        // the clonable `MintFailure`; this caller keeps the
                        // original error untouched.
                        let published: SharedMintOutcome = Arc::new(Err(MintFailure::classify(&e)));
                        (Err(e), published)
                    }
                };
                // Publish exactly once; the guard's `Drop` at the end of this
                // scope then removes the registry entry. Waiters that already
                // hold a receiver still observe the published value after the
                // channel closes.
                let _ = leader.tx.send(Some(published));
                ret
            }
            Flight::Waiter(mut rx) => {
                loop {
                    // `borrow_and_update` marks the current value as seen: if
                    // the leader already published, return without awaiting.
                    if let Some(outcome) = rx.borrow_and_update().clone() {
                        return match outcome.as_ref() {
                            Ok(token) => Ok(token.clone()),
                            // Reconstruct the leader's error classification,
                            // never a downgraded `Internal`.
                            Err(failure) => Err(failure.clone().into_service_jwt_error()),
                        };
                    }
                    // The channel closes only if the leader vanished without
                    // publishing (its future was cancelled or it panicked).
                    // Fail fast with a recoverable error: the registry entry
                    // is already gone, so the NEXT caller becomes a fresh
                    // leader and retries the mint.
                    if rx.changed().await.is_err() {
                        return Err(ServiceJwtError::Internal(format!(
                            "service-jwt mint for key {key} was cancelled before completion"
                        )));
                    }
                }
            }
        }
    }

    /// Pure mint: POST /tokens/service-jwt and parse the response. No cache
    /// access and no lock held for the duration of the HTTP call, so the
    /// network request never serializes other callers.
    async fn mint_http(
        &self,
        target: &str,
        tid: i64,
        ct: bool,
    ) -> Result<(String, Instant), ServiceJwtError> {
        // Minting flow:
        // 1. POST /tokens/service-jwt with Authorization: Bearer <bootstrap>
        // 2. Server returns access_token (RS256 JWT signed by token-service)
        //
        // For testability, we support a "test mode" where the bootstrap_token
        // is itself a pre-signed JWT — see tests for that path. In production
        // bootstrap_token is opaque and we always POST.
        let url = format!(
            "{}/tokens/service-jwt",
            self.config.token_service_url.trim_end_matches('/')
        );
        let mut body = serde_json::json!({
            "aud": target,
            "tid": tid,
        });
        if ct {
            body["ct"] = serde_json::json!(true);
        }
        let resp = self
            .http
            .post(&url)
            .timeout(self.config.request_timeout)
            .bearer_auth(&self.config.bootstrap_token)
            .json(&body)
            .send()
            .await?;
        if resp.status() == reqwest::StatusCode::UNAUTHORIZED {
            return Err(ServiceJwtError::AuthFailed("bootstrap rejected".into()));
        }
        let resp = resp.error_for_status()?;
        let parsed: MintResponse = resp
            .json()
            .await
            .map_err(|e| ServiceJwtError::ParseFailed(e.to_string()))?;
        let expires_at = Instant::now() + Duration::from_secs(parsed.expires_in.max(0) as u64);
        Ok((parsed.access_token, expires_at))
    }

    /// Store a minted token under `key` and record its mint params (so the
    /// background refresh loop can re-mint). Only touches the in-memory
    /// cache maps.
    async fn cache_put(
        &self,
        key: &str,
        target: &str,
        tid: i64,
        ct: bool,
        token: &str,
        expires_at: Instant,
    ) {
        let mut g = self.inner.write().await;
        g.params
            .entry(key.to_string())
            .or_insert((target.to_string(), tid, ct));
        g.tokens.insert(key.to_string(), token.to_string());
        g.expires_at.insert(key.to_string(), expires_at);
    }

    /// Pre-fill cache with a locally-signed service-jwt so subsequent
    /// `get(target)` calls return without HTTP. Test-only; production
    /// always goes through `refresh()`.
    #[doc(hidden)]
    pub async fn prime_cache(
        &self,
        target: &str,
        ttl: Duration,
    ) -> Result<String, crate::SignError> {
        let key = self.tenant_key(target, self.config.caller_tenant, false);
        let tok = self.sign_local(target, ttl)?;
        let exp = Instant::now() + ttl;
        self.cache_put(&key, target, self.config.caller_tenant, false, &tok, exp)
            .await;
        Ok(tok)
    }

    /// Sign a local service-jwt using the same private key as token-service.
    /// Used for testing; in production, always go through the HTTP path.
    #[doc(hidden)]
    pub fn sign_local(&self, target: &str, ttl: Duration) -> Result<String, crate::SignError> {
        let now = chrono::Utc::now().timestamp();
        let claims = serde_json::json!({
            "iss": "token-service",
            "sub": self.config.caller_service_name,
            "aud": target,
            "tid": self.config.caller_tenant,
            "iat": now,
            "exp": now + ttl.as_secs() as i64,
            "roles": ["service"],
        });
        sign_token(&self.private_key_pem, &claims, ttl)
    }

    /// Background-loop refresh: re-mint by cache key using the stored params.
    async fn refresh_by_key(&self, key: &str) -> Result<String, ServiceJwtError> {
        let (target, tid, ct) = {
            let g = self.inner.read().await;
            match g.params.get(key) {
                Some(p) => p.clone(),
                // Key without params (e.g. primed via prime_cache in tests):
                // treat the whole key as the target with config tenant.
                None => (key.to_string(), self.config.caller_tenant, false),
            }
        };
        if self.try_get_cached(key).await.is_some() {
            return Ok(self.inner.read().await.tokens[key].clone());
        }
        self.mint(key, &target, tid, ct).await
    }

    /// Start the background renewal loop and return the task's
    /// `JoinHandle<()>` so callers can observe or await loop exit.
    ///
    /// Lifecycle rules (SJA-02):
    /// - Exactly one loop per cache: a duplicate call logs a warning and
    ///   returns an immediately completed handle (single-start guard,
    ///   acceptance scenario T-10). Restarting a stopped loop requires a
    ///   fresh cache instance.
    /// - The loop exits on an explicit shutdown `true` AND on channel
    ///   closure. Before SJA-02 a dropped sender silently stalled all
    ///   renewals while the task spun forever: `shutdown.changed()` stayed
    ///   immediately ready and starved the freshly recreated `sleep`
    ///   future every iteration (Phase A finding N-1, proven by harness
    ///   test A4). Channel closure is now an exit, not a spin.
    /// - A zero `refresh_skew` no longer produces a zero tick interval;
    ///   the interval is clamped to a 1 s floor with a warning (Phase A
    ///   findings N-2 / O-3). Construction behaviour is unchanged.
    pub fn spawn_refresh_loop(
        self: Arc<Self>,
        mut shutdown: tokio::sync::watch::Receiver<bool>,
    ) -> tokio::task::JoinHandle<()> {
        if self
            .loop_started
            .swap(true, std::sync::atomic::Ordering::SeqCst)
        {
            tracing::warn!(
                "service-jwt refresh loop already started for this cache; ignoring duplicate start"
            );
            return tokio::spawn(async {});
        }
        let interval = {
            let half = self.config.refresh_skew / 2;
            if half.is_zero() {
                tracing::warn!(
                    "service-jwt refresh_skew is zero; clamping the tick interval to 1s to avoid a hot loop"
                );
                Duration::from_secs(1)
            } else {
                half
            }
        };
        tracing::info!(
            "service-jwt refresh loop started (tick interval {:?})",
            interval
        );
        tokio::spawn(async move {
            loop {
                tokio::select! {
                    _ = tokio::time::sleep(interval) => {
                        let keys: Vec<String> = self.inner.try_read()
                            .map(|g| g.params.keys().cloned().collect())
                            .unwrap_or_default();
                        for k in keys {
                            if self.try_get_cached(&k).await.is_none() {
                                match self.refresh_by_key(&k).await {
                                    Ok(_) => {
                                        tracing::debug!("service-jwt renewed for key {}", k);
                                    }
                                    Err(ServiceJwtError::AuthFailed(msg)) => {
                                        // Bootstrap rejected: permanent until the
                                        // credential is rotated (SJA-04). Keep
                                        // retrying at tick cadence, but make it
                                        // impossible to mistake for an outage.
                                        tracing::error!(
                                            "service-jwt refresh for {} failed permanently \
                                             (bootstrap rejected; credential rotation is SJA-04 \
                                             scope): auth failure: {}",
                                            k,
                                            msg
                                        );
                                    }
                                    Err(e) => {
                                        tracing::warn!("service-jwt refresh for {} failed: {}", k, e);
                                    }
                                }
                            }
                        }
                    }
                    res = shutdown.changed() => {
                        // Exit on an explicit `true` or on channel closure
                        // (sender dropped without sending). Both mean the
                        // process is going away; spinning would only burn
                        // CPU while renewals are already dead.
                        if res.is_err() || *shutdown.borrow() {
                            break;
                        }
                    }
                }
            }
            tracing::warn!("service-jwt refresh loop stopped");
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// SJA-01 P2: the shared `MintFailure` representation must preserve the
    /// classification for EVERY variant — a waiter reconstructing from it
    /// must get the same classification (and diagnostics) the leader got,
    /// never a downgraded `Internal`. `reqwest::Error` has no public
    /// constructor, so the transport case uses a real connection-refused
    /// error (nothing listens on this port).
    #[tokio::test]
    async fn mint_failure_classification_is_preserved_for_every_variant() {
        let transport_err = reqwest::get("http://127.0.0.1:1/")
            .await
            .expect_err("nothing listens on port 1: connection must be refused");

        // Transport: leader keeps the original reqwest-backed variant; a
        // waiter reconstructs the message-carried variant with the SAME
        // transport classification, Display prefix and diagnostics.
        let leader = ServiceJwtError::TokenServiceUnavailable(transport_err);
        let waiter = MintFailure::classify(&leader).into_service_jwt_error();
        assert!(
            matches!(waiter, ServiceJwtError::TokenServiceUnavailableMessage(_)),
            "waiter must reconstruct the transport classification, got: {waiter}"
        );
        assert_eq!(
            leader.to_string(),
            waiter.to_string(),
            "transport Display (classification + diagnostics) must be identical"
        );

        // The remaining variants reconstruct EXACTLY: same variant, same
        // message.
        let exact_cases = [
            ServiceJwtError::ParseFailed("bad json".into()),
            ServiceJwtError::AuthFailed("bootstrap rejected".into()),
            ServiceJwtError::Internal("boom".into()),
            // A message-carried transport failure re-classifies as transport.
            ServiceJwtError::TokenServiceUnavailableMessage("timeout".into()),
        ];
        for original in exact_cases {
            let reconstructed = MintFailure::classify(&original).into_service_jwt_error();
            assert_eq!(
                original.to_string(),
                reconstructed.to_string(),
                "waiter must get the leader's exact classification and message"
            );
            assert_eq!(
                MintFailure::classify(&original),
                MintFailure::classify(&reconstructed),
                "classification tag must round-trip unchanged"
            );
        }
    }

    /// MintFailure is the shared type: it must be cloneable so one published
    /// outcome can be handed to arbitrarily many waiters.
    #[test]
    fn mint_failure_is_cloneable() {
        let failure = MintFailure::AuthFailed("bootstrap rejected".into());
        let shared = failure.clone();
        assert_eq!(
            shared.into_service_jwt_error().to_string(),
            "auth failure: bootstrap rejected"
        );
    }

    // -------------------------------------------------------------------
    // SJA-01 final acceptance round: deterministic singleflight failure
    // tests (moved from tests/service_jwt_test.rs)
    //
    // The failure-path singleflight tests used to live in
    // tests/service_jwt_test.rs and relied on 500 ms response delays to
    // leave a window for waiters to join the leader's flight. That is a
    // timing guess, not a proof of registration. This round replaces it
    // with two `#[cfg(test)]`-only synchronization hooks (compiled out of
    // production builds entirely, zero production footprint):
    //
    // * `ServiceJwtCache::flight_registered` — released when a flight is
    //   registered, so the test can await the leader's registration.
    // * `FlightHandle::waiter_joined` — released once per waiter that joins
    //   the flight, so the test can await registration of EVERY expected
    //   waiter on THAT flight.
    //
    // wiremock cannot hold a response open until a test condition is met
    // (its `Respond` trait is synchronous), so the "mock answers with the
    // failure only after all waiters joined" requirement is provided by
    // `GatedTokenServer`, a minimal test-only TCP origin: it accepts the
    // leader's POST, reads the request head, and writes the configured
    // failure response only when the test opens the gate. Later connections
    // (the post-failure retry) are answered immediately with a success
    // body. Every connection answers with `Connection: close`, so one mint
    // equals exactly one connection and the request counter doubles as the
    // mint counter.
    //
    // Nothing below exists in a non-test build; production `mint()`
    // behavior is unchanged.
    // -------------------------------------------------------------------

    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::{TcpListener, TcpStream};

    /// The failure response the gated origin writes once the gate opens.
    #[derive(Clone, Copy)]
    enum FailureResponse {
        /// 401 → `mint_http` maps to `AuthFailed("bootstrap rejected")`.
        Unauthorized,
        /// 500 → `error_for_status` → `TokenServiceUnavailable`.
        ServerError,
        /// 200 with an unparseable body → `ParseFailed`.
        BadJson,
    }

    impl FailureResponse {
        /// Raw HTTP/1.1 response bytes (Content-Length computed from the
        /// body, `Connection: close` so each mint owns exactly one
        /// connection).
        fn raw_bytes(self) -> Vec<u8> {
            let (status, content_type, body): (&str, &str, &str) = match self {
                FailureResponse::Unauthorized => ("401 Unauthorized", "text/plain", "unauthorized"),
                FailureResponse::ServerError => ("500 Internal Server Error", "text/plain", "boom"),
                FailureResponse::BadJson => {
                    ("200 OK", "application/json", "{\"unexpected\":\"shape\"}")
                }
            };
            raw_http_response(status, content_type, body)
        }
    }

    /// Build one raw HTTP/1.1 response with framing computed from `body`.
    fn raw_http_response(status: &str, content_type: &str, body: &str) -> Vec<u8> {
        format!(
            "HTTP/1.1 {status}\r\n\
             Content-Type: {content_type}\r\n\
             Content-Length: {}\r\n\
             Connection: close\r\n\
             \r\n\
             {body}",
            body.len()
        )
        .into_bytes()
    }

    /// Success body for post-failure retry mints.
    fn success_bytes() -> Vec<u8> {
        raw_http_response(
            "200 OK",
            "application/json",
            r#"{"access_token":"jwt-retry","expires_in":3600}"#,
        )
    }

    /// Test-only origin server for the deterministic failure tests.
    ///
    /// Connection 1 (the leader's mint POST) is held open — no bytes
    /// written — until the gate flips to `true`; every later connection is
    /// answered immediately with a success body.
    struct GatedTokenServer {
        /// Base URL for `ServiceJwtConfig::token_service_url`.
        url: String,
        /// Flip to `true` to release the held leader response.
        gate: tokio::sync::watch::Sender<bool>,
        /// Number of mint POSTs received (request line verified).
        requests: Arc<AtomicUsize>,
        /// Test-side deterministic signal: released with one permit per
        /// mint POST whose request head has been received, so a test can
        /// await the leader's request arrival before acting on the flight
        /// (e.g. aborting the leader in the cancellation test).
        mint_arrived: Arc<tokio::sync::Semaphore>,
    }

    impl GatedTokenServer {
        async fn spawn(failure: FailureResponse) -> Self {
            let listener = TcpListener::bind("127.0.0.1:0")
                .await
                .expect("bind test origin");
            let url = format!("http://{}", listener.local_addr().expect("local addr"));
            let (gate_tx, gate_rx) = tokio::sync::watch::channel(false);
            let requests = Arc::new(AtomicUsize::new(0));
            let mint_arrived = Arc::new(tokio::sync::Semaphore::new(0));
            let requests_for_task = requests.clone();
            let mint_arrived_for_task = mint_arrived.clone();
            tokio::spawn(async move {
                let mut conn_index = 0usize;
                loop {
                    let Ok((socket, _)) = listener.accept().await else {
                        return;
                    };
                    conn_index += 1;
                    tokio::spawn(handle_gated_connection(
                        socket,
                        conn_index,
                        gate_rx.clone(),
                        requests_for_task.clone(),
                        mint_arrived_for_task.clone(),
                        failure,
                    ));
                }
            });
            Self {
                url,
                gate: gate_tx,
                requests,
                mint_arrived,
            }
        }
    }

    /// Serve one gated-origin connection: read the request head, count the
    /// mint POST, hold connection 1 until the gate opens, then answer.
    async fn handle_gated_connection(
        mut socket: TcpStream,
        conn_index: usize,
        mut gate: tokio::sync::watch::Receiver<bool>,
        requests: Arc<AtomicUsize>,
        mint_arrived: Arc<tokio::sync::Semaphore>,
        failure: FailureResponse,
    ) {
        // Read the request head so the mint POST is fully received. Only a
        // POST on the mint path counts as a mint attempt.
        let mut head = Vec::new();
        let mut buf = [0u8; 1024];
        let _ = tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                match socket.read(&mut buf).await {
                    Ok(0) | Err(_) => break,
                    Ok(k) => {
                        head.extend_from_slice(&buf[..k]);
                        if head.windows(4).any(|w| w == &b"\r\n\r\n"[..]) || head.len() > 16 * 1024
                        {
                            break;
                        }
                    }
                }
            }
        })
        .await;
        if head.starts_with(b"POST /tokens/service-jwt") {
            requests.fetch_add(1, Ordering::SeqCst);
            mint_arrived.add_permits(1);
        }
        // Connection 1 is the leader's mint: hold it open (nothing written)
        // until the test opens the gate — the mint provably cannot complete
        // before the test has observed every waiter joining the flight.
        if conn_index == 1 {
            while !*gate.borrow_and_update() {
                if gate.changed().await.is_err() {
                    // Gate dropped: the test is over, no response needed.
                    return;
                }
            }
        }
        let response = if conn_index == 1 {
            failure.raw_bytes()
        } else {
            success_bytes()
        };
        let _ = socket.write_all(&response).await;
        let _ = socket.shutdown().await;
    }

    /// Fixture PEM: the failure paths never sign locally, but the cache is
    /// wired with the same identity as the integration tests.
    const FAILURE_TEST_PRIVATE_PEM: &str = include_str!("../tests/fixtures/test_private.pem");

    /// Cache wired to the gated origin with the standard test identity
    /// (mirrors `concurrent_cache()` in tests/service_jwt_test.rs).
    fn gated_cache(uri: String) -> Arc<ServiceJwtCache> {
        let http = reqwest::Client::builder()
            .no_proxy()
            .build()
            .expect("reqwest client");
        Arc::new(ServiceJwtCache::new(
            ServiceJwtConfig {
                token_service_url: uri,
                bootstrap_token: "bt-test".into(),
                caller_service_name: "test-svc".into(),
                caller_tenant: 1,
                refresh_skew: Duration::from_secs(60),
                request_timeout: Duration::from_secs(5),
            },
            http,
            FAILURE_TEST_PRIVATE_PEM.to_string(),
        ))
    }

    /// Concurrent callers on one flight in the failure tests.
    const FAILURE_TEST_CALLERS: usize = 8;

    /// Deterministic shared-failure harness (replaces the barrier + 500 ms
    /// delay window): await the leader's flight registration, await
    /// registration of ALL `callers - 1` waiters on THAT flight, and only
    /// then release the failure response. Asserts singleflight collapse
    /// (exactly one mint) and post-failure recovery: the failed flight is
    /// cleaned up, the next caller re-mints and succeeds, then the cache
    /// serves without further mints. Returns every caller's error.
    async fn deterministic_shared_mint_failure(failure: FailureResponse) -> Vec<ServiceJwtError> {
        let callers = FAILURE_TEST_CALLERS;
        let server = GatedTokenServer::spawn(failure).await;
        let cache = gated_cache(server.url.clone());

        // 1. Leader registers its flight — awaited, never slept on.
        let leader_cache = cache.clone();
        let leader = tokio::spawn(async move { leader_cache.get("iam-service").await });
        let _ = tokio::time::timeout(Duration::from_secs(10), cache.flight_registered.acquire())
            .await
            .expect("no deadlock: leader must register its flight")
            .expect("semaphore not closed");

        // 2. Grab the flight's waiter-join signal while the registry entry
        //    is held open by the gated response.
        let flight_join = cache
            .inflight
            .lock()
            .expect("service-jwt inflight registry poisoned")
            .get("iam-service:1")
            .map(|handle| handle.waiter_joined.clone())
            .expect("leader flight must be registered");

        // 3. Spawn the waiters and await their registration — one permit per
        //    waiter on that exact flight, acquired as a single batch.
        let mut handles = Vec::with_capacity(callers);
        for _ in 1..callers {
            let cache = cache.clone();
            handles.push(tokio::spawn(async move { cache.get("iam-service").await }));
        }
        let _ = tokio::time::timeout(
            Duration::from_secs(10),
            flight_join.acquire_many((callers - 1) as u32),
        )
        .await
        .expect("no deadlock: every waiter must register on the leader's flight")
        .expect("semaphore not closed");

        // 4. Every caller is now provably on the flight: release the held
        //    failure response.
        server.gate.send(true).expect("gate receiver alive");

        // 5. Leader and waiters share the failed mint: collect the leader's
        //    own error first, then every waiter's.
        let mut errors = Vec::with_capacity(callers);
        let leader_res = tokio::time::timeout(Duration::from_secs(10), leader)
            .await
            .expect("no deadlock: failed mint must not block the leader")
            .expect("leader task must not panic");
        errors.push(leader_res.expect_err("the leader must observe the failed mint"));
        for h in handles {
            let res = tokio::time::timeout(Duration::from_secs(10), h)
                .await
                .expect("no deadlock: failed mint must not block waiters")
                .expect("caller task must not panic");
            errors.push(res.expect_err("every waiter must share the failed mint"));
        }
        assert_eq!(
            errors.len(),
            callers,
            "all {callers} concurrent callers (1 leader + {callers} - 1 waiters) must share \
             the failed mint"
        );
        assert_eq!(
            server.requests.load(Ordering::SeqCst),
            1,
            "one failed mint must collapse all {callers} callers into ONE attempt: \
             exactly one leader, all {callers} - 1 others waiters on that flight"
        );

        // 6. Failed flight must be cleaned up: the next caller becomes a
        //    fresh leader and mints successfully; afterwards the cache
        //    serves normally with zero further mints.
        let retry = tokio::time::timeout(Duration::from_secs(10), cache.get("iam-service"))
            .await
            .expect("no deadlock: retry mint must complete")
            .expect("retry mint after failed flight must succeed");
        assert_eq!(retry, "jwt-retry");
        assert_eq!(cache.get("iam-service").await.unwrap(), "jwt-retry");
        assert_eq!(server.requests.load(Ordering::SeqCst), 2);

        errors
    }

    /// SJA-01 Test 4 (deterministic): the first mint FAILS — concurrent
    /// waiters share the failure without deadlocking, and a NEW request
    /// afterwards can mint successfully and prime the cache again.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn singleflight_failed_mint_is_shared_then_retryable() {
        let errors = deterministic_shared_mint_failure(FailureResponse::ServerError).await;
        assert_eq!(
            errors.len(),
            FAILURE_TEST_CALLERS,
            "all concurrent callers must share the failed mint"
        );
    }

    /// Assert every caller observed the same classification and the exact
    /// same diagnostics — classification consistency, not just `is_err()`.
    fn assert_all_callers_share_classification(
        errors: &[ServiceJwtError],
        expected: fn(&ServiceJwtError) -> bool,
        expected_label: &str,
    ) {
        assert!(
            !errors.is_empty(),
            "test must have one leader and at least one waiter"
        );
        for e in errors {
            assert!(
                expected(e),
                "every caller (leader and waiters) must classify as {expected_label}, got: {e}"
            );
        }
        let first = errors[0].to_string();
        assert!(
            errors.iter().all(|e| e.to_string() == first),
            "waiters must carry the leader's exact diagnostics: {errors:?}"
        );
    }

    /// P2 (deterministic): bootstrap rejected (401) — leader AND waiters all
    /// observe `AuthFailed`, never a downgraded `Internal`.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn singleflight_auth_failure_classification_is_shared() {
        let errors = deterministic_shared_mint_failure(FailureResponse::Unauthorized).await;
        assert_all_callers_share_classification(
            &errors,
            |e| matches!(e, ServiceJwtError::AuthFailed(_)),
            "AuthFailed",
        );
    }

    /// P2 (deterministic): token-service returns a shapeless 200 — leader
    /// AND waiters all observe `ParseFailed` with identical diagnostics.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn singleflight_parse_failure_classification_is_shared() {
        let errors = deterministic_shared_mint_failure(FailureResponse::BadJson).await;
        assert_all_callers_share_classification(
            &errors,
            |e| matches!(e, ServiceJwtError::ParseFailed(_)),
            "ParseFailed",
        );
    }

    /// P2 (deterministic): token-service request fails (HTTP 500 through
    /// `error_for_status`) — the leader keeps the original reqwest-backed
    /// `TokenServiceUnavailable`; each waiter reconstructs the SAME transport
    /// classification as `TokenServiceUnavailableMessage` (`reqwest::Error`
    /// is not cloneable and has no public constructor) with the same Display
    /// prefix and diagnostics. The registration semaphores prove the split:
    /// exactly one mint happened, so exactly one caller holds the leader
    /// form and all others hold the waiter form.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn singleflight_transport_failure_classification_is_shared() {
        let errors = deterministic_shared_mint_failure(FailureResponse::ServerError).await;
        let leader_form = errors
            .iter()
            .filter(|e| matches!(e, ServiceJwtError::TokenServiceUnavailable(_)))
            .count();
        let waiter_form = errors
            .iter()
            .filter(|e| matches!(e, ServiceJwtError::TokenServiceUnavailableMessage(_)))
            .count();
        assert_eq!(
            leader_form + waiter_form,
            errors.len(),
            "every caller must be transport-classified, got: {errors:?}"
        );
        assert_eq!(
            leader_form, 1,
            "exactly the leader holds the original reqwest-backed variant"
        );
        assert_eq!(
            waiter_form,
            errors.len() - 1,
            "every waiter reconstructs the same transport classification"
        );
        // Same Display prefix and same diagnostics: classification-identical
        // output for leader and waiters.
        let first = errors[0].to_string();
        assert!(
            errors.iter().all(|e| e.to_string() == first),
            "transport Display (classification + diagnostics) must be identical: {errors:?}"
        );
    }

    /// SJA-01 Test 5b (deterministic): cancelling the MINTING (leader)
    /// request must not leave a permanent lock — the waiter fails fast
    /// instead of hanging, and a fresh caller becomes a new leader and mints
    /// successfully. The gate is never opened, so the leader's POST is held
    /// open until the abort: the waiter is provably registered on that
    /// flight when the leader dies.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn singleflight_leader_cancellation_leaves_no_permanent_lock() {
        let server = GatedTokenServer::spawn(FailureResponse::ServerError).await;
        let cache = gated_cache(server.url.clone());

        let leader_cache = cache.clone();
        let leader = tokio::spawn(async move { leader_cache.get("iam-service").await });
        // Leader registers its flight — awaited, never slept on.
        let _ = tokio::time::timeout(Duration::from_secs(10), cache.flight_registered.acquire())
            .await
            .expect("no deadlock: leader must register its flight")
            .expect("semaphore not closed");
        let flight_join = cache
            .inflight
            .lock()
            .expect("service-jwt inflight registry poisoned")
            .get("iam-service:1")
            .map(|handle| handle.waiter_joined.clone())
            .expect("leader flight must be registered");

        let waiter_cache = cache.clone();
        let waiter = tokio::spawn(async move { waiter_cache.get("iam-service").await });
        // The waiter is provably registered on the leader's flight.
        let _ = tokio::time::timeout(Duration::from_secs(10), flight_join.acquire_many(1))
            .await
            .expect("no deadlock: waiter must register on the leader's flight")
            .expect("semaphore not closed");

        // The leader's mint POST is provably on the wire (request head
        // received by the gated origin) — awaited, never slept on — so the
        // cancellation below always kills a genuinely in-flight HTTP call.
        let _ = tokio::time::timeout(Duration::from_secs(10), server.mint_arrived.acquire())
            .await
            .expect("no deadlock: leader mint POST must reach the origin")
            .expect("semaphore not closed");

        // Cancel the minting request while its HTTP call is held open.
        leader.abort();

        // The waiter must observe the cancelled mint quickly — not hang
        // forever. A cancelled flight has no mint classification to share,
        // so waiters get the recoverable `Internal` classification (never a
        // token, never a misclassified mint failure).
        let started = std::time::Instant::now();
        let res = tokio::time::timeout(Duration::from_secs(5), waiter)
            .await
            .expect("waiter deadlocked on a cancelled leader")
            .expect("waiter task must not panic")
            .expect_err("waiter of a cancelled leader must get an error, never a token");
        assert!(
            matches!(res, ServiceJwtError::Internal(_)),
            "waiter of a cancelled leader must get the recoverable Internal classification, got: {res}"
        );
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "waiter must fail fast after the leader was cancelled (took {:?})",
            started.elapsed()
        );

        // No permanent lock: a fresh caller becomes a new leader and mints.
        let tok = tokio::time::timeout(Duration::from_secs(10), cache.get("iam-service"))
            .await
            .expect("no deadlock after cancelled leader")
            .expect("fresh mint after cancelled leader must succeed");
        assert_eq!(tok, "jwt-retry");

        // Cache consistency afterwards: further callers hit the cache.
        assert_eq!(cache.get("iam-service").await.unwrap(), "jwt-retry");
        assert_eq!(
            server.requests.load(Ordering::SeqCst),
            2,
            "exactly the cancelled attempt plus one fresh mint"
        );
    }
}

// -----------------------------------------------------------------------
// SJA-02: background renewal loop lifecycle tests (acceptance T-2…T-10).
//
// These live in-crate on purpose: `cargo test --workspace --lib` (Logic
// Tests stage A and Public Release) runs them in CI without touching the
// `scripts/test-logic.js` integration allowlist. The origin is a raw-TCP
// stand-in for token-service (wiremock's synchronous `Respond` cannot hold
// or switch responses), counting mints, recording seen `tid` values and
// switching between success and 500 responses at runtime for recovery
// tests. Ticks run at 100 ms (`refresh_skew` 200 ms) with generous sleep
// margins — no sleep-based wait-guessing, per the SJA-01 §4.2 lesson.
// -----------------------------------------------------------------------

#[cfg(test)]
mod refresh_loop_tests {
    use super::*;
    use std::collections::HashMap;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    #[derive(Clone, Copy, PartialEq)]
    enum OriginMode {
        /// 200 with `expires_in` seconds; 0 keeps the token permanently
        /// inside the refresh window.
        Success(u64),
        /// 500 → `TokenServiceUnavailable`.
        Fail500,
    }

    struct LoopOrigin {
        uri: String,
        mints: Arc<AtomicUsize>,
        default: Arc<Mutex<OriginMode>>,
        routing: Arc<Mutex<HashMap<String, OriginMode>>>,
        seen_tids: Arc<Mutex<Vec<i64>>>,
    }

    async fn spawn_origin(mode: OriginMode, delay_ms: u64) -> LoopOrigin {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let mints = Arc::new(AtomicUsize::new(0));
        let seq = Arc::new(AtomicUsize::new(0));
        let default = Arc::new(Mutex::new(mode));
        let routing = Arc::new(Mutex::new(HashMap::new()));
        let seen_tids = Arc::new(Mutex::new(Vec::new()));
        let (m2, s2, d2, r2, t2) = (
            mints.clone(),
            seq.clone(),
            default.clone(),
            routing.clone(),
            seen_tids.clone(),
        );
        tokio::spawn(async move {
            loop {
                let (sock, _) = match listener.accept().await {
                    Ok(x) => x,
                    Err(_) => break,
                };
                let (m, s, d, r, t) = (m2.clone(), s2.clone(), d2.clone(), r2.clone(), t2.clone());
                tokio::spawn(async move {
                    let _ = answer(sock, d, r, delay_ms, m, s, t).await;
                });
            }
        });
        LoopOrigin {
            uri: format!("http://{addr}"),
            mints,
            default,
            routing,
            seen_tids,
        }
    }

    async fn answer(
        mut sock: tokio::net::TcpStream,
        default: Arc<Mutex<OriginMode>>,
        routing: Arc<Mutex<HashMap<String, OriginMode>>>,
        delay_ms: u64,
        mints: Arc<AtomicUsize>,
        seq: Arc<AtomicUsize>,
        seen_tids: Arc<Mutex<Vec<i64>>>,
    ) -> std::io::Result<()> {
        let mut data: Vec<u8> = Vec::new();
        let mut buf = [0u8; 2048];
        let head_end = loop {
            let n = sock.read(&mut buf).await?;
            if n == 0 {
                return Ok(());
            }
            data.extend_from_slice(&buf[..n]);
            if let Some(p) = data.windows(4).position(|w| w == b"\r\n\r\n") {
                break p;
            }
            if data.len() > 64 * 1024 {
                return Ok(());
            }
        };
        let head = String::from_utf8_lossy(&data[..head_end]).to_string();
        let clen: usize = head
            .split("\r\n")
            .find_map(|l| {
                let mut it = l.splitn(2, ':');
                let k = it.next()?.trim().to_ascii_lowercase();
                let v = it.next()?.trim().to_string();
                if k == "content-length" {
                    v.parse().ok()
                } else {
                    None
                }
            })
            .unwrap_or(0);
        let mut body: Vec<u8> = data[head_end + 4..].to_vec();
        while body.len() < clen {
            let n = sock.read(&mut buf).await?;
            if n == 0 {
                break;
            }
            body.extend_from_slice(&buf[..n]);
        }
        mints.fetch_add(1, Ordering::SeqCst);
        let body_text = String::from_utf8_lossy(&body).to_string();
        if let Some(i) = body_text.find("\"tid\":") {
            let rest = &body_text[i + 6..];
            let num: String = rest
                .chars()
                .take_while(|c| c.is_ascii_digit() || *c == '-')
                .collect();
            if let Ok(tid) = num.parse::<i64>() {
                seen_tids.lock().expect("tid lock poisoned").push(tid);
            }
        }
        let aud = body_text
            .find("\"aud\":\"")
            .map(|i| body_text[i + 7..].split('"').next().unwrap().to_string());
        let mode = match &aud {
            Some(a) => routing
                .lock()
                .expect("routing lock poisoned")
                .get(a)
                .copied(),
            None => None,
        }
        .unwrap_or_else(|| *default.lock().expect("mode lock poisoned"));
        if delay_ms > 0 {
            tokio::time::sleep(Duration::from_millis(delay_ms)).await;
        }
        let n = seq.fetch_add(1, Ordering::SeqCst) + 1;
        let (status, payload) = match mode {
            OriginMode::Success(ttl) => (
                "200 OK",
                format!(r#"{{"access_token":"jwt-{n}","expires_in":{ttl}}}"#),
            ),
            OriginMode::Fail500 => ("500 Internal Server Error", "boom".to_string()),
        };
        let resp = format!(
            "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{payload}",
            payload.len()
        );
        sock.write_all(resp.as_bytes()).await?;
        sock.shutdown().await?;
        Ok(())
    }

    fn mints(o: &LoopOrigin) -> usize {
        o.mints.load(Ordering::SeqCst)
    }

    fn loop_cache(uri: &str, skew: Duration) -> Arc<ServiceJwtCache> {
        Arc::new(ServiceJwtCache::new(
            ServiceJwtConfig {
                token_service_url: uri.to_string(),
                bootstrap_token: "test-bootstrap".into(),
                caller_service_name: "loop-test".into(),
                caller_tenant: 1,
                refresh_skew: skew,
                request_timeout: Duration::from_secs(2),
            },
            reqwest::Client::new(),
            // HTTP mints never touch the key; it exists so `prime_cache`
            // (used to pin exact cache TTLs) can sign deterministic tokens.
            include_str!("../tests/fixtures/test_private.pem").to_string(),
        ))
    }

    /// T-2 + T-4: renew exactly once once the token enters the window, and
    /// serve the NEW token from cache afterwards.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn loop_renews_within_window_and_updates_cache() {
        let o = spawn_origin(OriginMode::Success(3600), 0).await;
        let c = loop_cache(&o.uri, Duration::from_millis(200));
        let (_tx, rx) = tokio::sync::watch::channel(false);
        let _handle = c.clone().spawn_refresh_loop(rx);
        c.prime_cache("svc-a", Duration::from_millis(400))
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_millis(800)).await;
        assert_eq!(
            mints(&o),
            1,
            "exactly one background renewal inside the window"
        );
        let t2 = c.get("svc-a").await.unwrap();
        assert_eq!(t2, "jwt-1", "cache must serve the renewed token");
        let before = mints(&o);
        let _ = c.get("svc-a").await.unwrap();
        assert_eq!(mints(&o), before, "post-renewal get() must be a cache hit");
    }

    /// T-3: outside the window neither the loop nor `get()` may mint.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn loop_does_not_mint_outside_window() {
        let o = spawn_origin(OriginMode::Success(3600), 0).await;
        let c = loop_cache(&o.uri, Duration::from_millis(200));
        let (_tx, rx) = tokio::sync::watch::channel(false);
        let _handle = c.clone().spawn_refresh_loop(rx);
        c.prime_cache("svc-a", Duration::from_secs(10))
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_millis(600)).await;
        assert_eq!(mints(&o), 0, "no mint while outside the window");
        let _ = c.get("svc-a").await.unwrap();
        assert_eq!(mints(&o), 0, "get() outside the window is a cache hit");
    }

    /// O-9 regression: an empty cache must not be pre-warmed; the first
    /// mint stays lazy on the first request.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn loop_first_mint_stays_lazy() {
        let o = spawn_origin(OriginMode::Success(3600), 0).await;
        let c = loop_cache(&o.uri, Duration::from_millis(200));
        let (_tx, rx) = tokio::sync::watch::channel(false);
        let _handle = c.clone().spawn_refresh_loop(rx);
        tokio::time::sleep(Duration::from_millis(600)).await;
        assert_eq!(mints(&o), 0, "empty cache must not be pre-warmed");
        let _ = c.get("svc-a").await.unwrap();
        assert_eq!(mints(&o), 1);
    }

    /// T-5: a failing origin keeps the loop alive at tick cadence (no tight
    /// loop), the in-window token stays unserved (OD-1), and after recovery
    /// the next tick renews and updates the cache.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn loop_survives_failing_origin_then_recovers() {
        let o = spawn_origin(OriginMode::Fail500, 0).await;
        let c = loop_cache(&o.uri, Duration::from_millis(200));
        let (_tx, rx) = tokio::sync::watch::channel(false);
        let _handle = c.clone().spawn_refresh_loop(rx);
        c.prime_cache("svc-a", Duration::from_millis(500))
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_millis(800)).await;
        let f1 = mints(&o);
        assert!(f1 >= 2, "tick-cadence failures expected, got {f1}");
        assert!(
            c.get("svc-a").await.is_err(),
            "in-window token must not be served while renewal fails"
        );
        *o.default.lock().expect("mode lock poisoned") = OriginMode::Success(3600);
        tokio::time::sleep(Duration::from_millis(400)).await;
        let t = c.get("svc-a").await.unwrap();
        assert!(t.starts_with("jwt-"), "cache updated after recovery: {t}");
    }

    /// T-8: a background renewal and 20 concurrent `get()` calls on one key
    /// share ONE flight — exactly one mint, one shared token.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn loop_and_requests_share_one_flight() {
        let o = spawn_origin(OriginMode::Success(3600), 80).await;
        let c = loop_cache(&o.uri, Duration::from_millis(200));
        let (_tx, rx) = tokio::sync::watch::channel(false);
        let _handle = c.clone().spawn_refresh_loop(rx);
        c.prime_cache("svc-a", Duration::from_millis(210))
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_millis(110)).await; // first tick starts the leader mint
        let mut joins = Vec::new();
        for _ in 0..20 {
            let cc = c.clone();
            joins.push(tokio::spawn(async move { cc.get("svc-a").await.unwrap() }));
        }
        let mut tokens = Vec::new();
        for j in joins {
            tokens.push(j.await.unwrap());
        }
        assert!(
            tokens.iter().all(|t| t == &tokens[0]),
            "all callers share one token"
        );
        assert_eq!(
            mints(&o),
            1,
            "one flight shared by the loop and all getters"
        );
    }

    /// T-9: an explicit shutdown `true` exits the loop promptly.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn loop_stops_on_explicit_shutdown() {
        let o = spawn_origin(OriginMode::Success(0), 0).await;
        let c = loop_cache(&o.uri, Duration::from_millis(200));
        let (tx, rx) = tokio::sync::watch::channel(false);
        let handle = c.clone().spawn_refresh_loop(rx);
        let _ = c.get("svc-a").await.unwrap(); // seed; expires_in 0 keeps it in-window
        tokio::time::sleep(Duration::from_millis(400)).await;
        assert!(
            mints(&o) >= 2,
            "precondition: loop renewing, got {}",
            mints(&o)
        );
        tx.send(true).unwrap();
        tokio::time::timeout(Duration::from_secs(2), handle)
            .await
            .expect("loop must exit after explicit shutdown")
            .unwrap();
        let stopped = mints(&o);
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert_eq!(mints(&o), stopped, "no renewals after shutdown");
    }

    /// N-1 fix proof: Phase A harness test A4 showed the old behaviour froze
    /// renewals and spun forever when the sender was dropped without
    /// sending `true`. The loop must now EXIT; the returned JoinHandle lets
    /// the test await that exit directly.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn loop_exits_when_shutdown_sender_dropped() {
        let o = spawn_origin(OriginMode::Success(0), 0).await;
        let c = loop_cache(&o.uri, Duration::from_millis(200));
        let (tx, rx) = tokio::sync::watch::channel(false);
        let handle = c.clone().spawn_refresh_loop(rx);
        let _ = c.get("svc-a").await.unwrap();
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert!(
            mints(&o) >= 2,
            "precondition: loop renewing, got {}",
            mints(&o)
        );
        drop(tx);
        tokio::time::timeout(Duration::from_secs(2), handle)
            .await
            .expect("loop must exit when the shutdown channel closes (N-1 fix)")
            .unwrap();
        let stopped = mints(&o);
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert_eq!(mints(&o), stopped, "no renewals after exit");
    }

    /// T-10: the second `spawn_refresh_loop` on the same cache returns a
    /// completed handle immediately; only the first loop keeps running.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn duplicate_loop_start_is_ignored() {
        let o = spawn_origin(OriginMode::Success(0), 0).await;
        let c = loop_cache(&o.uri, Duration::from_millis(200));
        let (_tx, rx) = tokio::sync::watch::channel(false);
        let h1 = c.clone().spawn_refresh_loop(rx.clone());
        let h2 = c.clone().spawn_refresh_loop(rx);
        tokio::time::timeout(Duration::from_millis(300), h2)
            .await
            .expect("duplicate start must return an already-completed handle")
            .unwrap();
        let _ = c.get("svc-a").await.unwrap(); // seed; keeps the first loop minting
        tokio::time::sleep(Duration::from_millis(400)).await;
        assert!(
            mints(&o) >= 2,
            "the first loop must keep renewing, got {}",
            mints(&o)
        );
        // The first loop must NOT have exited (only the duplicate no-ops).
        let still = tokio::time::timeout(Duration::from_millis(150), h1).await;
        assert!(still.is_err(), "the first loop must keep running");
    }

    /// T-6: two keys — one audience failing must not disturb the other,
    /// and the failing key recovers once its endpoint recovers.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn two_keys_fail_independently() {
        let o = spawn_origin(OriginMode::Success(3600), 0).await;
        o.routing
            .lock()
            .expect("routing lock poisoned")
            .insert("svc-a".to_string(), OriginMode::Fail500);
        let c = loop_cache(&o.uri, Duration::from_millis(200));
        let (_tx, rx) = tokio::sync::watch::channel(false);
        let _handle = c.clone().spawn_refresh_loop(rx);
        c.prime_cache("svc-a", Duration::from_millis(250))
            .await
            .unwrap();
        c.prime_cache("svc-b", Duration::from_millis(250))
            .await
            .unwrap();
        let b1 = c.get("svc-b").await.unwrap();
        tokio::time::sleep(Duration::from_millis(600)).await;
        assert!(
            c.get("svc-a").await.is_err(),
            "svc-a must fail while its endpoint 500s"
        );
        let b2 = c.get("svc-b").await.unwrap();
        assert_ne!(b2, b1, "svc-b must have been renewed in the background");
        o.routing
            .lock()
            .expect("routing lock poisoned")
            .insert("svc-a".to_string(), OriginMode::Success(3600));
        tokio::time::sleep(Duration::from_millis(400)).await;
        assert!(
            c.get("svc-a").await.is_ok(),
            "svc-a must recover after the endpoint does"
        );
    }

    /// O-3 guard: `refresh_skew = 0` is clamped to a 1 s tick floor — the
    /// loop still renews, but mint count stays bounded (Phase A A5 showed
    /// unbounded back-to-back minting before the guard).
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn zero_skew_uses_minimum_interval() {
        let o = spawn_origin(OriginMode::Success(0), 0).await;
        let c = loop_cache(&o.uri, Duration::ZERO);
        let (_tx, rx) = tokio::sync::watch::channel(false);
        let _handle = c.clone().spawn_refresh_loop(rx);
        let _ = c.get("svc-a").await.unwrap(); // seed mint
        tokio::time::sleep(Duration::from_millis(1400)).await;
        let n = mints(&o);
        assert!(n >= 2, "loop still renews with a zero skew, mints={n}");
        assert!(
            n <= 4,
            "zero skew must be clamped to the 1s floor, mints={n}"
        );
    }

    /// T-7: per-tenant keys renew independently with their stored mint
    /// params (`tid` preserved), never contaminating each other.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn tenant_keys_renew_independently() {
        let o = spawn_origin(OriginMode::Success(0), 0).await;
        let c = loop_cache(&o.uri, Duration::from_millis(200));
        let (_tx, rx) = tokio::sync::watch::channel(false);
        let _handle = c.clone().spawn_refresh_loop(rx);
        let _ = c.get_for_tenant("svc-x", 1, false).await.unwrap();
        let _ = c.get_for_tenant("svc-x", 2, false).await.unwrap();
        let before = mints(&o);
        tokio::time::sleep(Duration::from_millis(500)).await;
        assert!(mints(&o) > before, "loop renewed the per-tenant keys");
        let tids = o.seen_tids.lock().expect("tid lock poisoned").clone();
        assert!(
            tids.contains(&1) && tids.contains(&2),
            "both tenant keys must renew with their own tid, tids={tids:?}"
        );
    }
}

// -----------------------------------------------------------------------
// SJA-03: recover_after_unauthorized in-crate tests.
//
// These can assert the cache maps directly (private fields), which the
// integration tests in tests/service_jwt_test.rs cannot: params survival
// (SJA-02 renewal must keep working) and exact conditional-invalidation
// state transitions are pinned here, while mint-count / concurrency
// behavior lives in the integration tests with wiremock.
// -----------------------------------------------------------------------

#[cfg(test)]
mod recover_tests {
    use super::*;

    const RECOVER_TEST_PRIVATE_PEM: &str = include_str!("../tests/fixtures/test_private.pem");

    /// Cache wired to `uri` with the standard test identity.
    fn recover_cache(uri: String) -> Arc<ServiceJwtCache> {
        let http = reqwest::Client::builder()
            .no_proxy()
            .build()
            .expect("reqwest client");
        Arc::new(ServiceJwtCache::new(
            ServiceJwtConfig {
                token_service_url: uri,
                bootstrap_token: "bt-test".into(),
                caller_service_name: "test-svc".into(),
                caller_tenant: 1,
                refresh_skew: Duration::from_secs(60),
                request_timeout: Duration::from_secs(5),
            },
            http,
            RECOVER_TEST_PRIVATE_PEM.to_string(),
        ))
    }

    /// SJA-03 C-05: the recovery invalidation must remove ONLY `tokens` and
    /// `expires_at` for the matching key and must preserve the mint `params`
    /// entry, so the SJA-02 background renewal can still re-mint the same
    /// identity afterwards.
    #[tokio::test]
    async fn recover_preserves_mint_params_for_background_renewal() {
        use wiremock::matchers::{body_partial_json, method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/tokens/service-jwt"))
            .and(body_partial_json(
                serde_json::json!({"aud": "svc-a", "tid": 1}),
            ))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!(
                {"access_token": "jwt-recovered", "expires_in": 3600}
            )))
            .mount(&server)
            .await;
        let cache = recover_cache(server.uri());
        let rejected = cache
            .prime_cache("svc-a", Duration::from_secs(300))
            .await
            .unwrap();

        let recovered = cache
            .recover_after_unauthorized("svc-a", &rejected)
            .await
            .expect("recovery mint must succeed");
        assert_eq!(recovered, "jwt-recovered");

        // Direct state assertion (in-crate only): token + expiry were
        // replaced for exactly this key, and the params entry survived.
        let g = cache.inner.read().await;
        assert_eq!(
            g.tokens.get("svc-a:1").map(String::as_str),
            Some("jwt-recovered"),
            "cache must serve the recovered token"
        );
        assert!(
            g.expires_at.contains_key("svc-a:1"),
            "recovered token must have a fresh expiry entry"
        );
        assert_eq!(
            g.params.get("svc-a:1"),
            Some(&("svc-a".to_string(), 1, false)),
            "mint params must survive the recovery invalidation (SJA-02 renewal)"
        );
    }

    /// SJA-03 C-02 (exact-state variant): a late 401 carrying the OLD token
    /// must keep the NEWER cached token and must not need any mint — the
    /// token-service URL is unroutable, so any attempted mint would fail the
    /// test loudly instead of silently passing.
    #[tokio::test]
    async fn recover_with_stale_rejected_token_keeps_newer_cache_entry() {
        let cache = recover_cache("http://127.0.0.1:1".into()); // nothing listens
        let old = cache
            .prime_cache("svc-a", Duration::from_secs(300))
            .await
            .unwrap();
        let newer = cache
            .prime_cache("svc-a", Duration::from_secs(600))
            .await
            .unwrap();
        assert_ne!(old, newer, "the two primed tokens must differ");

        let got = cache
            .recover_after_unauthorized("svc-a", &old)
            .await
            .expect("stale 401 must not touch the newer token");
        assert_eq!(
            got, newer,
            "recovery must return the newer cached token without any mint"
        );
    }
}
