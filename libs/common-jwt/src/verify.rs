use jsonwebtoken::{decode, decode_header, encode, Algorithm, EncodingKey, Header, Validation};
use serde_json::{json, Value};
use std::time::Duration;
use thiserror::Error;

use crate::cache::{JWKSCache, JwksError};

#[derive(Error, Debug)]
pub enum VerifyError {
    #[error("malformed JWT: {0}")]
    Malformed(String),
    #[error("signature invalid")]
    SignatureInvalid,
    #[error("audience mismatch: expected {expected}, got {got}")]
    AudienceMismatch { expected: String, got: String },
    #[error("expired")]
    Expired,
    #[error("JWKS error: {0}")]
    Jwks(#[from] JwksError),
}

#[derive(Error, Debug)]
pub enum SignError {
    #[error("invalid PEM key: {0}")]
    InvalidKey(String),
    #[error("encode failed: {0}")]
    Encode(String),
}

/// Sign a JWT with RS256 and the given PEM-encoded private key.
/// `claims["iat"]` and `claims["exp"]` are overridden based on `now() + ttl`.
/// Header `kid` is the legacy `"default"` — see `sign_token_with_kid` for
/// keystore-driven deployments (token-service 2026-11-23 key persistence).
pub fn sign_token(
    private_key_pem: &str,
    claims: &Value,
    ttl: Duration,
) -> Result<String, SignError> {
    sign_token_with_kid(private_key_pem, crate::cache::LEGACY_KID, claims, ttl)
}

/// Same as `sign_token` but with an explicit header `kid`. Verifiers are
/// kid-strict (`verify_token`), so a rotated signer MUST stamp the kid its
/// public key is published under in JWKS — otherwise every verifier rejects
/// the token with "unknown kid".
pub fn sign_token_with_kid(
    private_key_pem: &str,
    kid: &str,
    claims: &Value,
    ttl: Duration,
) -> Result<String, SignError> {
    let mut claims = claims.clone();
    let now = chrono::Utc::now().timestamp();
    claims["iat"] = json!(now);
    claims["exp"] = json!(now + ttl.as_secs() as i64);
    let key = EncodingKey::from_rsa_pem(private_key_pem.as_bytes())
        .map_err(|e| SignError::InvalidKey(e.to_string()))?;
    let mut header = Header::new(Algorithm::RS256);
    header.kid = Some(kid.to_string());
    encode(&header, &claims, &key).map_err(|e| SignError::Encode(e.to_string()))
}

/// Verify a JWT against a JWKSCache. If `expected_aud` is Some, the JWT's
/// `aud` claim must equal `expected_aud` exactly.
pub async fn verify_token(
    token: &str,
    cache: &JWKSCache,
    expected_aud: Option<&str>,
) -> Result<Value, VerifyError> {
    verify_token_with_issuer(token, cache, expected_aud, None).await
}

/// Verify a JWT against a JWKSCache with optional `expected_aud` and `expected_iss`,
/// enforcing `exp`, `nbf`, RS256 algorithm, and kid-strict lookup with cooldown-bounded
/// on-demand JWKS refresh on unknown `kid`.
pub async fn verify_token_with_issuer(
    token: &str,
    cache: &JWKSCache,
    expected_aud: Option<&str>,
    expected_iss: Option<&str>,
) -> Result<Value, VerifyError> {
    let header = decode_header(token).map_err(|e| VerifyError::Malformed(e.to_string()))?;
    // 2026-11-05 review (P0-9) + WP-IAM-SECURITY-01 FIX-E (P1-3): kid-strict
    // verification with cooldown-bounded single-flight refresh on unknown kid.
    let key = match header.kid.as_deref() {
        Some(kid) => cache
            .get_or_refresh(kid)
            .await
            .ok_or_else(|| VerifyError::Malformed(format!("unknown kid: {kid}")))?,
        None => cache
            .get_async(crate::cache::LEGACY_KID)
            .await
            .ok_or_else(|| VerifyError::Malformed("missing kid and no default key".into()))?,
    };
    let mut validation = Validation::new(Algorithm::RS256);
    validation.validate_nbf = true;
    let expected_aud_owned: String;
    match expected_aud {
        Some(aud) => {
            expected_aud_owned = aud.to_string();
            validation.set_audience(&[&expected_aud_owned]);
        }
        None => {
            validation.validate_aud = false;
        }
    }
    if let Some(iss) = expected_iss {
        validation.set_issuer(&[iss]);
    }
    let data = decode::<Value>(token, &key, &validation).map_err(|e| match e.kind() {
        jsonwebtoken::errors::ErrorKind::InvalidSignature => VerifyError::SignatureInvalid,
        jsonwebtoken::errors::ErrorKind::ExpiredSignature => VerifyError::Expired,
        jsonwebtoken::errors::ErrorKind::InvalidAudience => VerifyError::AudienceMismatch {
            expected: expected_aud.unwrap_or("(none)").to_string(),
            got: "(see token)".to_string(),
        },
        _ => VerifyError::Malformed(e.to_string()),
    })?;
    Ok(data.claims)
}
