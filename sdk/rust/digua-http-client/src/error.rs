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
/// never produced a response. The response body is preserved verbatim in
/// `details` and `op` names the failed SDK operation.
///
/// The only deliberate deviation lives in `IamClient::logout`, which treats
/// 401/403 as idempotent success *before* reaching this classifier.
pub fn classify_status_error(status: u16, body: &str, op: &str) -> KudiHttpError {
    let details = Some(body.to_string());
    let message = format!("{}: HTTP {}", op, status);
    match status {
        400 | 422 => KudiHttpError::Validation {
            status,
            message,
            details,
        },
        401 | 403 => KudiHttpError::Auth {
            status,
            message,
            details,
        },
        404 => KudiHttpError::NotFound { message, details },
        409 => KudiHttpError::Conflict { message, details },
        429 => KudiHttpError::RateLimit { message, details },
        500..=599 => KudiHttpError::Server {
            status,
            message,
            details,
        },
        _ => KudiHttpError::HttpStatus {
            status,
            message,
            details,
        },
    }
}
