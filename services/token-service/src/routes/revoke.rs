use crate::service::revoke_svc;
use crate::TokenServerState;
use axum::extract::State;
use axum::http::StatusCode;
use axum::Json;
use idevance_jwt_ctx::Principal;
use serde::{Deserialize, Serialize};
use std::time::Duration;
use utoipa::ToSchema;

#[derive(Debug, Deserialize, ToSchema)]
pub struct RevokeRequest {
    pub token_jti: String,
    pub expires_in: i64,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct RevokeResponse {
    pub success: bool,
}

fn is_authorized_to_revoke(
    state: &TokenServerState,
    principal: &Principal,
    target_jti: &str,
) -> bool {
    if target_jti.trim().is_empty() {
        return false;
    }
    // 1. Self-revocation: caller revokes their own active token JTI.
    if !principal.jti.is_empty() && principal.jti == target_jti {
        return true;
    }
    // 2. Trusted platform administrator in platform tenant 1.
    if principal.cross_tenant && principal.tenant_id == 1 && principal.has_role("platform_admin") {
        return true;
    }
    // 3. Trusted internal service caller (`iam-service` or explicitly configured admin service).
    if principal.has_role("service") {
        let canonical = crate::models::service_jwt_grant::canonical_owner(&principal.user_id);
        if canonical == "iam-service" || state.is_service_jwt_grant_admin(&principal.user_id) {
            return true;
        }
    }
    false
}

#[utoipa::path(
    post,
    path = "/tokens/revoke",
    summary = "Revoke token (authenticated; writes both DB and shared gateway blacklist)",
    request_body = RevokeRequest,
    responses(
        (status = 200, description = "revoked", body = RevokeResponse),
        (status = 400, description = "invalid jti"),
        (status = 401, description = "unauthorized"),
        (status = 403, description = "forbidden"),
        (status = 503, description = "revocation backend unavailable"),
    ),
    security(("bearer_auth" = [])),
    tag = "tokens"
)]
pub async fn handle_revoke(
    State(state): State<TokenServerState>,
    principal: Principal,
    Json(req): Json<RevokeRequest>,
) -> Result<Json<RevokeResponse>, (StatusCode, &'static str)> {
    if req.token_jti.trim().is_empty() {
        return Err((StatusCode::BAD_REQUEST, "token_jti must not be empty"));
    }
    if !is_authorized_to_revoke(&state, &principal, &req.token_jti) {
        return Err((StatusCode::FORBIDDEN, "forbidden"));
    }

    let ttl_sec = req.expires_in.max(1);

    // 1. Require live shared gateway blacklist so revocation actually blocks active JWTs
    //    on api-gateway (fail-closed 503 rather than pretending revocation succeeded).
    let Some(ref blacklist) = state.blacklist else {
        tracing::error!(jti = %req.token_jti, "revocation blacklist backend not configured (503)");
        return Err((
            StatusCode::SERVICE_UNAVAILABLE,
            "revocation backend unavailable",
        ));
    };

    // 2. Persist in token_revoked_jtis (checked by /tokens/refresh).
    revoke_svc::revoke_with_store(state.token_store.as_ref(), &req.token_jti, ttl_sec)
        .await
        .map_err(|e| {
            tracing::error!(error = %e, jti = %req.token_jti, "failed to persist token revocation");
            (
                StatusCode::SERVICE_UNAVAILABLE,
                "revocation store unavailable",
            )
        })?;

    // 3. Propagate into shared Redis blacklist (checked by api-gateway auth_middleware).
    blacklist
        .revoke(&req.token_jti, Duration::from_secs(ttl_sec as u64))
        .await
        .map_err(|e| {
            tracing::error!(error = %e, jti = %req.token_jti, "failed to write token revocation to gateway blacklist");
            (StatusCode::SERVICE_UNAVAILABLE, "revocation blacklist unavailable")
        })?;

    tracing::info!(
        actor = %principal.user_id,
        jti = %req.token_jti,
        "revoked token in DB and shared blacklist"
    );
    Ok(Json(RevokeResponse { success: true }))
}
