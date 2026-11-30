use thiserror::Error;

#[derive(Debug, Error)]
pub enum KudiHttpError {
    #[error("auth failed (HTTP {status}): {message}")]
    Auth {
        status: u16,
        message: String,
        details: Option<String>,
    },
    #[error("validation failed (HTTP {status}): {message}")]
    Validation {
        status: u16,
        message: String,
        details: Option<String>,
    },
    #[error("not found (HTTP 404): {message}")]
    NotFound {
        message: String,
        details: Option<String>,
    },
    #[error("conflict (HTTP 409): {message}")]
    Conflict {
        message: String,
        details: Option<String>,
    },
    #[error("rate limited (HTTP 429): {message}")]
    RateLimit {
        message: String,
        details: Option<String>,
    },
    #[error("server error (HTTP {status}): {message}")]
    Server {
        status: u16,
        message: String,
        details: Option<String>,
    },
    /// Any other non-2xx status with no dedicated variant above (e.g. 304
    /// surfaced by the transport, 405, 410, 451). Deliberately distinct
    /// from [`KudiHttpError::Network`], which is reserved for transport
    /// failures (connect/write/read) — an `HttpStatus` error always means
    /// the server answered, so callers can retry-vs-report reliably.
    #[error("http status error (HTTP {status}): {message}")]
    HttpStatus {
        status: u16,
        message: String,
        details: Option<String>,
    },
    #[error("network error: {0}")]
    Network(String),
}

pub type AuthError = KudiHttpError;
pub type ServerError = KudiHttpError;
pub type NetworkError = KudiHttpError;
pub type ValidationError = KudiHttpError;
pub type RateLimitError = KudiHttpError;
