//! Strict status→variant mapping contract for `classify_status_error`
//! (WP-LMMS-RUST-SDK-FIX1 / F-01).
//!
//! Every mapped status is asserted with an exact variant match — no wildcard
//! `match err { _ => .. }` and no `matches!` fallback — so a regression that
//! shifts any status to the wrong variant fails loudly. This is the single
//! source of truth for the mapping table; the service SDKs (iam / token /
//! audit / file / notification) all delegate to this classifier.

use idevance_http_client::classify_status_error;
use idevance_http_client::SdkError;

/// Extract a uniform (variant-name, status, message, details) tuple to assert
/// on, or panic with the actual variant name if it is not one of the
/// status-carrying variants.
fn inspect(err: &SdkError) -> (&'static str, u16, String, Option<String>) {
    match err {
        SdkError::Auth {
            status,
            message,
            details,
        } => ("Auth", *status, message.clone(), details.clone()),
        SdkError::Validation {
            status,
            message,
            details,
        } => ("Validation", *status, message.clone(), details.clone()),
        SdkError::NotFound { message, details } => {
            ("NotFound", 404, message.clone(), details.clone())
        }
        SdkError::Conflict { message, details } => {
            ("Conflict", 409, message.clone(), details.clone())
        }
        SdkError::RateLimit { message, details } => {
            ("RateLimit", 429, message.clone(), details.clone())
        }
        SdkError::Server {
            status,
            message,
            details,
        } => ("Server", *status, message.clone(), details.clone()),
        SdkError::HttpStatus {
            status,
            message,
            details,
        } => ("HttpStatus", *status, message.clone(), details.clone()),
        other => panic!("unexpected variant (must not be Network or a new wildcard): {other:?}"),
    }
}

fn assert_mapping(status: u16, expect_variant: &'static str) {
    let body = format!("payload-{status}");
    let err = classify_status_error(status, &body, "svc op");
    let (variant, got_status, message, details) = inspect(&err);
    assert_eq!(variant, expect_variant, "status {status}: {err:?}");
    assert_eq!(got_status, status, "original status must be preserved");
    assert!(
        message.contains("svc op") && message.contains(&format!("HTTP {status}")),
        "message must carry op + status context: {message}"
    );
    assert_eq!(
        details, None,
        "untrusted response body must never be retained in public error details"
    );
    let debug = format!("{err:?}");
    let display = err.to_string();
    assert!(
        !debug.contains(&body),
        "Debug leaked response body: {debug}"
    );
    assert!(
        !display.contains(&body),
        "Display leaked response body: {display}"
    );
}

#[test]
fn exact_mapping_table() {
    // 400 / 422 → Validation
    assert_mapping(400, "Validation");
    assert_mapping(422, "Validation");
    // 401 / 403 → Auth
    assert_mapping(401, "Auth");
    assert_mapping(403, "Auth");
    // 404 → NotFound
    assert_mapping(404, "NotFound");
    // 409 → Conflict
    assert_mapping(409, "Conflict");
    // 429 → RateLimit
    assert_mapping(429, "RateLimit");
    // 500..=599 → Server
    assert_mapping(500, "Server");
    assert_mapping(502, "Server");
    assert_mapping(599, "Server");
    // Other non-2xx → HttpStatus (never Network)
    assert_mapping(304, "HttpStatus");
    assert_mapping(405, "HttpStatus");
    assert_mapping(410, "HttpStatus");
    assert_mapping(418, "HttpStatus");
    assert_mapping(451, "HttpStatus");
}

#[test]
fn no_variant_is_network_for_any_status() {
    // Exhaustive sweep of every plausible status 3xx/4xx/5xx: a status-derived
    // error must NEVER be Network — that variant is reserved for transport
    // failures only.
    for status in (300..=599u16).collect::<Vec<_>>() {
        let err = classify_status_error(status, "b", "op");
        assert!(
            !matches!(err, SdkError::Network(_)),
            "status {status} misclassified as Network: {err:?}"
        );
    }
}

#[test]
fn success_statuses_never_reach_classifier_by_contract() {
    // The classifier is only invoked for non-2xx (callers gate on 2xx first),
    // but document the boundary: it still produces a well-defined variant for
    // a stray 2xx call rather than panicking.
    let err = classify_status_error(200, "b", "op");
    assert!(
        matches!(err, SdkError::HttpStatus { status: 200, .. }),
        "{err:?}"
    );
}

#[test]
fn empty_body_is_not_retained_in_error_details() {
    let err = classify_status_error(500, "", "op");
    match err {
        SdkError::Server { details, .. } => assert_eq!(details, None),
        other => panic!("expected Server, got {other:?}"),
    }
}

#[test]
fn response_body_is_not_retained_even_when_utf8_replacement_is_present() {
    // Body arrived as a Rust String already (transport guarantees UTF-8 or
    // replacement chars) — arbitrary bytes are fine, classifier must not
    // mutate them.
    let body = "error: token quota \u{FFFD} exceeded";
    let err = classify_status_error(429, body, "token issue");
    match err {
        SdkError::RateLimit { details, .. } => assert_eq!(details, None),
        other => panic!("expected RateLimit, got {other:?}"),
    }
}
