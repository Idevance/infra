use crate::service::{oauth_client_svc, refresh_svc, revoke_svc};
use crate::TokenServerState;
use argon2::{PasswordHash, PasswordVerifier};
use axum::extract::State;
use axum::http::StatusCode;
use axum::Json;
use jwt_simple::prelude::*;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use utoipa::ToSchema;

#[derive(Debug, Deserialize, ToSchema)]
pub struct RefreshRequest {
    pub refresh_token: String,
    pub client_id: String,
    pub client_secret: String,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct RefreshResponse {
    pub access_token: String,
    pub refresh_token: String,
    pub token_type: String,
    pub expires_in: i64,
}

#[derive(Debug)]
struct RefreshTokenInfo {
    sub: String,
    jti: String,
    exp: i64,
    tid: i64,
    /// Issuance channel carried from the access/refresh family. `None` for
    /// legacy tokens — the rotated access token then stays purpose-less
    /// (contract: claim absent = legacy, downstream keeps old inference).
    purpose: Option<String>,
}

/// Multi-key refresh decode: try every JWKS-published public key (active
/// first, then retiring). Refresh families issued before a rotation keep
/// verifying until the key is retired out of the JWKS.
fn decode_refresh_token_multi(
    token: &str,
    public_key_pems: &[String],
    issuer: &str,
) -> Result<RefreshTokenInfo, StatusCode> {
    let options = VerificationOptions {
        allowed_issuers: Some(std::collections::HashSet::from([issuer.to_string()])),
        accept_future: false,
        ..Default::default()
    };

    for pem in public_key_pems {
        let public_key =
            RS256PublicKey::from_pem(pem).map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
        if let Ok(claims) = public_key
            .verify_token::<HashMap<String, serde_json::Value>>(token, Some(options.clone()))
        {
            // Signature already verified — the token is genuinely ours, so a
            // missing/ill-formed `tid` is a fail-closed 401, not a reason to
            // try the next key (WP-LMMS-REFRESH-TID-01).
            return claims_into_info(claims);
        }
    }
    Err(StatusCode::UNAUTHORIZED)
}

/// Mandatory `tid` extraction (WP-LMMS-REFRESH-TID-01): a refresh token
/// without a well-formed tenant id fails closed — no default-tenant
/// fallback (the former `unwrap_or(1)`), no legacy reinterpretation.
fn claims_into_info(
    claims: JWTClaims<HashMap<String, serde_json::Value>>,
) -> Result<RefreshTokenInfo, StatusCode> {
    // WP-IAM-SECURITY-01 FIX-C (IAM-P0-5): strictly enforce token type separation.
    // Only genuine refresh tokens (`scope == "refresh"` and not a service JWT) with a
    // non-empty `jti` are accepted at `/tokens/refresh`.
    let scope = claims.custom.get("scope").and_then(|v| v.as_str());
    if scope != Some("refresh") {
        return Err(StatusCode::UNAUTHORIZED);
    }
    if claims.custom.get("purpose").and_then(|v| v.as_str())
        == Some(crate::issuer::purpose::SERVICE)
    {
        return Err(StatusCode::UNAUTHORIZED);
    }

    let sub = claims.subject.clone().unwrap_or_default();
    if sub.trim().is_empty() {
        return Err(StatusCode::UNAUTHORIZED);
    }
    let jti = claims.jwt_id.clone().unwrap_or_default();
    if jti.trim().is_empty() {
        return Err(StatusCode::UNAUTHORIZED);
    }
    let exp = claims.expires_at.map(|d| d.as_secs() as i64).unwrap_or(0);
    // `tid` must be a real tenant id: present, an integer, positive.
    // Anything else (missing / string / null / float / zero / negative)
    // rejects the whole token with 401.
    let tid = claims
        .custom
        .get("tid")
        .and_then(|v| v.as_i64())
        .filter(|t| *t > 0)
        .ok_or(StatusCode::UNAUTHORIZED)?;
    let purpose = claims
        .custom
        .get("purpose")
        .and_then(|v| v.as_str())
        .map(|s| s.to_string());

    Ok(RefreshTokenInfo {
        sub,
        jti,
        exp,
        tid,
        purpose,
    })
}

/// Tenant binding check (WP-LMMS-REFRESH-TID-01): the refresh token's `tid`
/// must equal the tenant in iam's authoritative claims response
/// (`UserClaimsResponse.tid`, i64). Missing/ill-formed iam tid or a mismatch
/// → 401. Never silently re-tenants, never overwrites the token's tid with
/// iam's.
fn verify_tenant_binding(
    info_tid: i64,
    extra_claims: &serde_json::Value,
) -> Result<(), StatusCode> {
    let iam_tid = extra_claims
        .get("tid")
        .and_then(|v| v.as_i64())
        .filter(|t| *t > 0)
        .ok_or(StatusCode::UNAUTHORIZED)?;
    if iam_tid != info_tid {
        return Err(StatusCode::UNAUTHORIZED);
    }
    Ok(())
}

#[utoipa::path(
    post,
    path = "/tokens/refresh",
    summary = "Refresh access token (single-use refresh_token)",
    request_body = RefreshRequest,
    responses(
        (status = 200, description = "refreshed tokens", body = RefreshResponse),
        (status = 401, description = "invalid or expired"),
    ),
    tag = "tokens"
)]
pub async fn handle_refresh(
    State(state): State<TokenServerState>,

    Json(req): Json<RefreshRequest>,
) -> Result<Json<RefreshResponse>, (StatusCode, &'static str)> {
    let client =
        oauth_client_svc::find_by_id_with_store(state.oauth_client_store.as_ref(), &req.client_id)
            .await
            .map_err(|_| (StatusCode::INTERNAL_SERVER_ERROR, "internal error"))?
            .ok_or((StatusCode::UNAUTHORIZED, "invalid client"))?;

    let password_verified = PasswordHash::new(&client.client_secret_hash)
        .ok()
        .and_then(|ph| {
            argon2::Argon2::default()
                .verify_password(req.client_secret.as_bytes(), &ph)
                .ok()
        })
        .is_some();
    if !password_verified {
        return Err((StatusCode::UNAUTHORIZED, "invalid client"));
    }
    if client.status != "active" {
        return Err((StatusCode::UNAUTHORIZED, "client disabled"));
    }
    if let Some(exp) = client.expires_at {
        if exp <= chrono::Utc::now() {
            return Err((StatusCode::UNAUTHORIZED, "client expired"));
        }
    }
    if !client.grant_types.iter().any(|g| g == "refresh_token") {
        return Err((
            StatusCode::FORBIDDEN,
            "grant_type refresh_token not allowed",
        ));
    }

    let info = {
        let pub_pems = {
            let ks = state.keys.read().expect("keystore lock poisoned");
            ks.verify_public_pems()
        };
        decode_refresh_token_multi(&req.refresh_token, &pub_pems, &state.issuer_str)
    }
    .map_err(|_| (StatusCode::UNAUTHORIZED, "invalid or expired refresh_token"))?;

    // WP-IAM-SECURITY-01 FIX-C (IAM-P0-8): check persisted revocation fail-closed.
    let revoked = revoke_svc::is_revoked_with_store(state.token_store.as_ref(), &info.jti)
        .await
        .map_err(|e| {
            tracing::error!(error = %e, jti = %info.jti, "refresh revocation check failed (fail-closed 503)");
            (StatusCode::SERVICE_UNAVAILABLE, "token store unavailable")
        })?;
    if revoked {
        return Err((StatusCode::UNAUTHORIZED, "refresh token revoked"));
    }

    // WP-IAM-SECURITY-01 FIX-C (IAM-P0-5): single-step atomic claim via PK uniqueness,
    // fail-closed (503) on any store error. The marker must stay until the refresh
    // token expires, so the TTL is the token's REMAINING lifetime (exp - now).
    // NOTE: remaining lifetime is computed as `exp - now` rather than
    // `exp - iat`. Historically `issue_refresh_token` did not stamp
    // `issued_at` (info.iat == 0 made `exp - iat` an absolute timestamp
    // ~1.8e9 s that overflowed the marker's DATETIME); issuer.rs stamps
    // `iat` now, but this path deliberately stays on wall-clock time.
    let now_sec = chrono::Utc::now().timestamp();
    let ttl = (info.exp - now_sec).max(1);
    let claimed = refresh_svc::try_mark_with_store(state.token_store.as_ref(), &info.jti, ttl)
        .await
        .map_err(|e| {
            tracing::error!(error = %e, jti = %info.jti, "refresh atomic replay mark failed (fail-closed 503)");
            (StatusCode::SERVICE_UNAVAILABLE, "token store unavailable")
        })?;
    if !claimed {
        return Err((StatusCode::UNAUTHORIZED, "refresh token already used"));
    }

    let claims_url = format!(
        "{}/internal/users/{}/claims?tenant_id={}",
        state.user_service_url, info.sub, info.tid
    );
    // 2026-11-05 review (P0-3): the claims endpoint enforces
    // `aud == iam-service`; forward the self-signed service-jwt instead of the
    // caller's user-jwt (whose aud is `coder-micro-services`).
    let iam_bearer = crate::mint_service_bearer_for_state(&state, "iam-service", 300)
        .map_err(|_| (StatusCode::INTERNAL_SERVER_ERROR, "internal error"))?;
    let extra_claims: serde_json::Value = match crate::fetch_json(
        &state.http_client,
        "iam-service",
        &claims_url,
        Some(&iam_bearer),
    )
    .await
    {
        Ok(v) => v,
        Err(e) => {
            tracing::warn!("refresh: user-service unreachable: {}", e);
            return Err((StatusCode::SERVICE_UNAVAILABLE, "user_service_unreachable"));
        }
    };

    // WP-LMMS-REFRESH-TID-01: tenant binding consistency — the refresh
    // token's tid must equal iam's authoritative tenant for this user.
    // Mismatch (e.g. the user moved tenants since issuance) fails closed:
    // the client must log in again. Like every post-decode failure this runs
    // after `mark`, so the consumed token cannot be replayed.
    verify_tenant_binding(info.tid, &extra_claims)
        .map_err(|_| (StatusCode::UNAUTHORIZED, "tenant mismatch"))?;

    let issuer = &state.issuer;
    // Inherit the issuance channel from the refresh token family
    // (None for legacy tokens → purpose-less access token, see contract).
    let purpose = info.purpose.as_deref();
    let at = issuer
        .issue_access_token(
            &info.sub,
            &req.client_id,
            purpose,
            extra_claims,
            client.access_token_ttl_sec,
        )
        .map_err(|_| (StatusCode::INTERNAL_SERVER_ERROR, "token issue failed"))?;

    // Rotation keeps the verified tenant binding: the new refresh token
    // carries the tid already checked against iam above — never re-derived
    // from a default (WP-LMMS-REFRESH-TID-01).
    let (rt, _family) = issuer
        .issue_refresh_token(&info.sub, info.tid, purpose, client.refresh_token_ttl_sec)
        .map_err(|_| (StatusCode::INTERNAL_SERVER_ERROR, "token issue failed"))?;

    Ok(Json(RefreshResponse {
        access_token: at,
        refresh_token: rt,
        token_type: "Bearer".into(),
        expires_in: client.access_token_ttl_sec,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::issuer::purpose;

    fn keypair() -> (RS256KeyPair, String) {
        let kp = RS256KeyPair::generate(2048).unwrap();
        let public_pem = kp.public_key().to_pem().unwrap();
        (kp, public_pem)
    }

    fn decode(public_pem: &str, token: &str) -> Result<RefreshTokenInfo, StatusCode> {
        decode_refresh_token_multi(token, &[public_pem.to_string()], "test-issuer")
    }

    fn now_plus(secs: u64) -> jwt_simple::prelude::Duration {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs();
        jwt_simple::prelude::Duration::from_secs(now + secs)
    }

    /// 手工签发任意 custom claims 的 refresh token（绕过 TokenIssuer），
    /// 模拟修复前的旧 token / tid 畸形变体，验证 decode fail-closed。
    fn mint_raw_refresh(kp: &RS256KeyPair, custom: serde_json::Value) -> String {
        let mut claims: JWTClaims<HashMap<String, serde_json::Value>> = JWTClaims::new();
        claims.subject = Some("user-1".to_string());
        claims.jwt_id = Some(uuid::Uuid::new_v4().to_string());
        claims.issuer = Some("test-issuer".to_string());
        claims.expires_at = Some(now_plus(3600));
        claims.custom = custom
            .as_object()
            .map(|m| m.iter().map(|(k, v)| (k.clone(), v.clone())).collect())
            .unwrap_or_default();
        kp.sign(claims).unwrap()
    }

    // --- T01: 正常含 tid 的 refresh token 成功解析，tid 原样读出 ---
    #[test]
    fn t01_decode_reads_verified_tid() {
        let (kp, public_pem) = keypair();
        let issuer = crate::issuer::TokenIssuer::new(&kp.to_pem().unwrap(), "test-issuer").unwrap();
        let (token, _fam) = issuer
            .issue_refresh_token("user-1", 7, Some(purpose::AUTH_CODE), 3600)
            .unwrap();
        let info = decode(&public_pem, &token).expect("tid=7 必须解析成功");
        assert_eq!(info.tid, 7);
        assert_eq!(info.purpose.as_deref(), Some(purpose::AUTH_CODE));
    }

    // --- T02: 缺少 tid → 401（fail closed，无默认租户回退） ---
    #[test]
    fn t02_decode_rejects_missing_tid() {
        let (kp, public_pem) = keypair();
        let token = mint_raw_refresh(&kp, serde_json::json!({"scope": "refresh"}));
        let err = decode(&public_pem, &token).expect_err("缺 tid 必须拒绝");
        assert_eq!(err, StatusCode::UNAUTHORIZED);
    }

    // --- T03: tid 为字符串 → 401 ---
    #[test]
    fn t03_decode_rejects_string_tid() {
        let (kp, public_pem) = keypair();
        let token = mint_raw_refresh(&kp, serde_json::json!({"scope": "refresh", "tid": "7"}));
        let err = decode(&public_pem, &token).expect_err("字符串 tid 必须拒绝");
        assert_eq!(err, StatusCode::UNAUTHORIZED);
    }

    // --- T04: tid 为 null → 401 ---
    #[test]
    fn t04_decode_rejects_null_tid() {
        let (kp, public_pem) = keypair();
        let token = mint_raw_refresh(&kp, serde_json::json!({"scope": "refresh", "tid": null}));
        let err = decode(&public_pem, &token).expect_err("null tid 必须拒绝");
        assert_eq!(err, StatusCode::UNAUTHORIZED);
    }

    // --- T05: tid 非法值（0 / 负数 / 浮点）→ 401 ---
    #[test]
    fn t05_decode_rejects_illegal_tid_values() {
        let (kp, public_pem) = keypair();
        for tid in [
            serde_json::json!(0),
            serde_json::json!(-5),
            serde_json::json!(1.5),
        ] {
            let custom = serde_json::json!({"scope": "refresh", "tid": tid});
            let token = mint_raw_refresh(&kp, custom);
            let err = decode(&public_pem, &token).expect_err("非法 tid 必须拒绝");
            assert_eq!(err, StatusCode::UNAUTHORIZED, "tid={tid} 必须拒绝");
        }
    }

    // --- T06: token tid 与 IAM tenant 一致 → 通过 ---
    #[test]
    fn t06_tenant_binding_accepts_match() {
        let claims = serde_json::json!({"tid": 7, "roles": [], "permissions": []});
        verify_tenant_binding(7, &claims).expect("一致必须通过");
    }

    // --- T07: token tid 与 IAM tenant 不一致 → 401（不静默切换租户） ---
    #[test]
    fn t07_tenant_binding_rejects_mismatch() {
        let claims = serde_json::json!({"tid": 8});
        let err = verify_tenant_binding(7, &claims).expect_err("不一致必须拒绝");
        assert_eq!(err, StatusCode::UNAUTHORIZED);
    }

    // --- T08: IAM 未返回 tenant / tenant 畸形 → 401 ---
    #[test]
    fn t08_tenant_binding_rejects_missing_or_bad_iam_tid() {
        for claims in [
            serde_json::json!({}),
            serde_json::json!({"tid": null}),
            serde_json::json!({"tid": "7"}),
            serde_json::json!({"tid": 0}),
        ] {
            let err = verify_tenant_binding(7, &claims).expect_err("IAM tid 缺失/畸形必须拒绝");
            assert_eq!(err, StatusCode::UNAUTHORIZED);
        }
    }

    // --- T10: purpose 语义保持——带/不带 purpose 的签发均不变 ---
    #[test]
    fn decode_reads_purpose_from_refresh_token() {
        let (kp, public_pem) = keypair();
        let issuer = crate::issuer::TokenIssuer::new(&kp.to_pem().unwrap(), "test-issuer").unwrap();
        let (token, _fam) = issuer
            .issue_refresh_token("user-1", 7, Some(purpose::AUTH_CODE), 3600)
            .unwrap();
        let info = decode(&public_pem, &token).expect("decode");
        assert_eq!(info.purpose.as_deref(), Some(purpose::AUTH_CODE));
    }

    #[test]
    fn decode_legacy_refresh_token_has_no_purpose() {
        let (kp, public_pem) = keypair();
        let issuer = crate::issuer::TokenIssuer::new(&kp.to_pem().unwrap(), "test-issuer").unwrap();
        let (token, _fam) = issuer.issue_refresh_token("user-1", 7, None, 3600).unwrap();
        let info = decode(&public_pem, &token).expect("decode");
        assert!(info.purpose.is_none(), "legacy refresh token 无 purpose");
    }
}
