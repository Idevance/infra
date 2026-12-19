use std::time::Duration;

#[derive(Debug, Clone)]
pub struct IdevanceHttpOptions {
    pub token_endpoint: String,
    pub connect_timeout: Duration,
    pub read_timeout: Duration,
    pub retry_count: u32,
    /// Transport-level retry configuration: when `true`, **every** non-GET
    /// request sent through this transport (POST / PUT / DELETE / …) may be
    /// retried on transport errors. This is deliberately *not* a statement
    /// about HTTP idempotency semantics — the retryable set is "everything
    /// that is not GET", regardless of whether the method is formally
    /// idempotent. The caller must guarantee that re-sending any request
    /// made through this transport is safe, i.e. the server tolerates
    /// duplicate submissions for every endpoint it will receive. Default
    /// `false`: only GET is retried automatically. There is no per-request
    /// override — enabling it is a transport-wide statement about retry
    /// safety.
    ///
    /// Renamed from `retry_non_idempotent` (API review R2): the old name
    /// implied only formally non-idempotent methods are affected, while the
    /// actual behavior retries PUT/DELETE (which are idempotent) too.
    pub retry_non_get: bool,
    pub refresh_skew: Duration,
    pub user_agent: String,
}

impl Default for IdevanceHttpOptions {
    fn default() -> Self {
        Self {
            token_endpoint: "http://token-service:8082/tokens/access".to_string(),
            connect_timeout: Duration::from_secs(5),
            read_timeout: Duration::from_secs(15),
            retry_count: 1,
            retry_non_get: false,
            refresh_skew: Duration::from_secs(60),
            user_agent: format!("idevance-http-client/{}", env!("CARGO_PKG_VERSION")),
        }
    }
}
