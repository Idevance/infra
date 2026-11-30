use std::time::Duration;

#[derive(Debug, Clone)]
pub struct KudiHttpOptions {
    pub token_endpoint: String,
    pub connect_timeout: Duration,
    pub read_timeout: Duration,
    pub retry_count: u32,
    /// Whether non-idempotent methods (POST / PUT / DELETE) may be retried
    /// on transport errors. Default `false`: only GET is retried
    /// automatically, because blindly repeating a non-idempotent request can
    /// duplicate side effects (double token issuance, double submissions).
    /// Set to `true` only when every request sent through this transport is
    /// known to be retry-safe — i.e. the server tolerates duplicate
    /// submissions for all POST/PUT/DELETE endpoints it will receive. This
    /// is the explicit opt-in required for non-idempotent retrying; there is
    /// no per-request override, so enabling it is a transport-wide statement
    /// about retry safety.
    pub retry_non_idempotent: bool,
    pub refresh_skew: Duration,
    pub user_agent: String,
}

impl Default for KudiHttpOptions {
    fn default() -> Self {
        Self {
            token_endpoint: "http://token-svc/api/tokens/access".to_string(),
            connect_timeout: Duration::from_secs(5),
            read_timeout: Duration::from_secs(15),
            retry_count: 1,
            retry_non_idempotent: false,
            refresh_skew: Duration::from_secs(60),
            user_agent: format!("kudi-http-client/{}", env!("CARGO_PKG_VERSION")),
        }
    }
}
