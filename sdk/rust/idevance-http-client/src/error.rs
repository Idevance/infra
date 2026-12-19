use thiserror::Error;

#[derive(Debug, Error)]
pub enum IdevanceHttpError {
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
    /// from [`IdevanceHttpError::Network`], which is reserved for transport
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
    /// The selected transport implementation does not implement a
    /// capability (HTTP-01 v0.3 §5.1/§7). Deliberately distinct from
    /// [`IdevanceHttpError::Network`]: an `Unsupported` error is a static API
    /// fact, never a transport failure, so callers must not retry it.
    /// Only ever produced by the default trait-method bodies; the built-in
    /// `ReqwestTransport` implements every HTTP-01 capability.
    #[error("unsupported capability: {capability}")]
    Unsupported {
        /// Safe static capability name (e.g. `"get_bytes"`); never carries
        /// request data.
        capability: &'static str,
    },
    /// A caller-supplied header name/value, a bearer value, or a forbidden
    /// transport-owned header override was rejected before network I/O
    /// (HTTP-01 v0.3 §4.1/§7/§10.2). The `reason` is a safe static
    /// classification; rejected values are never embedded.
    #[error("invalid header: {reason}")]
    InvalidHeader {
        /// Safe static reason (e.g. `"reserved header override"`); never
        /// carries the rejected value.
        reason: &'static str,
    },
}

pub type AuthError = IdevanceHttpError;
pub type ServerError = IdevanceHttpError;
pub type NetworkError = IdevanceHttpError;
pub type ValidationError = IdevanceHttpError;
pub type RateLimitError = IdevanceHttpError;

/// Single HTTP status classifier for the whole SDK family
/// (iam / token / audit / file / notification service SDKs).
///
/// Every service SDK maps a non-2xx response through this function instead
/// of keeping its own `match` table, so the same status always surfaces as
/// the same variant across SDKs. Mapping contract:
///
/// | HTTP      | variant                          |
/// |-----------|----------------------------------|
/// | 400, 422  | `Validation`                     |
/// | 401, 403  | `Auth`                           |
/// | 404       | `NotFound`                       |
/// | 409       | `Conflict`                       |
/// | 429       | `RateLimit`                      |
/// | 500..=599 | `Server`                         |
/// | other     | `HttpStatus` (never `Network`)   |
///
/// A status-derived error is *never* classified as `Network`: `Network` is
/// reserved for transport failures (connect/send/read), where the server
/// never produced a response. Server-controlled response bodies are deliberately
/// discarded: `details` remains in the public variants for source compatibility
/// but is always `None` for errors created by this classifier. `op` names the
/// failed SDK operation.
///
/// The only deliberate deviation lives in `IamClient::logout`, which treats
/// 401/403 as idempotent success *before* reaching this classifier.
pub fn classify_status_error(status: u16, body: &str, op: &str) -> IdevanceHttpError {
    // Response bodies are untrusted and may contain credentials or tokens.
    // Never retain them in a public error value (including Debug output).
    let _ = body;
    let details = None;
    let message = format!("{}: HTTP {}", op, status);
    match status {
        400 | 422 => IdevanceHttpError::Validation {
            status,
            message,
            details,
        },
        401 | 403 => IdevanceHttpError::Auth {
            status,
            message,
            details,
        },
        404 => IdevanceHttpError::NotFound { message, details },
        409 => IdevanceHttpError::Conflict { message, details },
        429 => IdevanceHttpError::RateLimit { message, details },
        500..=599 => IdevanceHttpError::Server {
            status,
            message,
            details,
        },
        _ => IdevanceHttpError::HttpStatus {
            status,
            message,
            details,
        },
    }
}
