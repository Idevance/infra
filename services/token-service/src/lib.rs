use crate::db::DbPool;
use idevance_common_http::ResilientClient;

use reqwest::{
    header::{HeaderMap, HeaderValue, AUTHORIZATION},
    Method,
};
use std::sync::Arc;

// 显式引用（匿名 use）：本 crate 的方言 feature 需要转发 `idevance_common` 的
// 同名 feature（见 Cargo.toml `[features]`），而 cargo 的 unused_dependencies
// lint 不把 feature 转发计为使用，需在代码里留一个真实引用点。
use idevance_common as _;

/// Fetch JSON from iam-service via ResilientClient (timeout/retry/breaker).
/// `user_jwt` is the original `Authorization: Bearer <jwt>` value from the
/// inbound request (if any). Phase 5-A-2 dephase: forwarded as-is to the
/// upstream, replacing the previous sidecar mTLS service-identity.
pub async fn fetch_json(
    client: &ResilientClient,
    service: &str,
    url: &str,
    user_jwt: Option<&str>,
) -> Result<serde_json::Value, String> {
    let mut headers = HeaderMap::new();
    if let Some(bearer) = user_jwt {
        if let Ok(v) = HeaderValue::from_str(&format!("Bearer {bearer}")) {
            headers.insert(AUTHORIZATION, v);
        }
    }
    let resp = client
        .call(service, Method::GET, url, &headers, bytes::Bytes::new())
        .await
        .map_err(|e| format!("{:?}", e))?;
    if !resp.status.is_success() {
        return Err(format!("HTTP {}", resp.status));
    }
    serde_json::from_slice(&resp.body).map_err(|e| e.to_string())
}

/// 2026-11-05 review (P0-3): mint a short-lived self-signed service-jwt for
/// token-service's own outbound `/internal` calls (e.g. iam user claims).
/// Downstream internal endpoints enforce `aud == <target>` via
/// `verify_aud_principal_middleware`, so calls must carry a service-jwt
/// instead of a user-jwt (or nothing at all).
/// Legacy helper: signs with the legacy "default" kid. Kept for tests and
/// tooling; request-path callers must use `mint_service_bearer_for_state`
/// so the header kid matches the active keystore key (kid-strict verifiers).
pub fn mint_service_bearer(
    private_key_pem: &str,
    aud: &str,
    ttl_secs: i64,
) -> Result<String, String> {
    mint_service_bearer_with_kid(private_key_pem, crate::issuer::JWT_KEY_ID, aud, ttl_secs)
}

/// Mint an outbound service-jwt signed by the ACTIVE keystore key with its
/// real kid — downstream verifiers are kid-strict, so after a rotation the
/// header kid must equal the active key's JWKS kid.
pub fn mint_service_bearer_for_state(
    state: &TokenServerState,
    aud: &str,
    ttl_secs: i64,
) -> Result<String, String> {
    let (pem, kid) = {
        let ks = state.keys.read().expect("keystore lock poisoned");
        (ks.active().private_pem.clone(), ks.active().kid.clone())
    };
    mint_service_bearer_with_kid(&pem, &kid, aud, ttl_secs)
}

pub fn mint_service_bearer_with_kid(
    private_key_pem: &str,
    kid: &str,
    aud: &str,
    ttl_secs: i64,
) -> Result<String, String> {
    let now = chrono::Utc::now().timestamp();
    let claims = serde_json::json!({
        "iss": "token-service",
        "sub": "token-service",
        "aud": aud,
        "tid": 0,
        "iat": now,
        "exp": now + ttl_secs,
        "roles": ["service"],
        "purpose": crate::issuer::purpose::SERVICE,
    });
    idevance_common_jwt::sign_token_with_kid(
        private_key_pem,
        kid,
        &claims,
        std::time::Duration::from_secs(ttl_secs.max(1) as u64),
    )
    .map_err(|e| format!("mint service token: {}", e))
}

#[derive(Clone)]
pub struct TokenServerState {
    pub db: DbPool,
    pub issuer: Arc<crate::issuer::TokenIssuer>,
    pub issuer_str: String,
    pub default_resource_ttl_sec: i64,
    pub http_client: Arc<ResilientClient>,
    pub user_service_url: String,
    /// 2026-11-23 keystore: single source of truth for all signing keys
    /// (active + retiring + retired). Replaces the old `jwt_public_key` /
    /// `private_key_pem` string fields, which went stale after rotation.
    pub keys: Arc<std::sync::RwLock<crate::keystore::KeyStore>>,
    /// Phase 5-B: JWKS cache for verifying inbound tokens.
    pub jwks: Arc<idevance_common_jwt::JWKSCache>,
    /// WP-LMMS-SERVICE-JWT-AUDIENCE-ADMIN-02 (P1-01): 可调用
    /// `/admin/service-jwt-grants*` 管理面的 service-jwt 主体清单
    /// （canonical bootstrap owner）。来自 `TOKEN_SERVICE_JWT_GRANT_ADMINS`
    /// / yaml `service_jwt_grant_admins`；**空 = fail-closed**（任何
    /// service-jwt 都被 403），不因缺配置而放权。
    pub service_jwt_grant_admins: Arc<Vec<String>>,
    /// WP-LMMS-SERVICE-AUTH-FIX1: 可调用 `/admin/bootstrap-tokens*` 管理面的
    /// service-jwt 主体清单（canonical bootstrap owner）。来自
    /// `TOKEN_SERVICE_BOOTSTRAP_TOKEN_ADMINS` / yaml
    /// `service_jwt_bootstrap_token_admins`；与 grant 清单**完全独立**
    /// （能管 grant ≠ 能管服务身份凭据）。**空 = fail-closed**。
    pub service_jwt_bootstrap_token_admins: Arc<Vec<String>>,
    /// WP-IAM-SECURITY-01 FIX-E (IAM-P1-2): fail-closed allowlists for high-risk admin/mint routes.
    pub key_admins: Arc<Vec<String>>,
    pub oauth_client_admins: Arc<Vec<String>>,
    pub user_jwt_callers: Arc<Vec<String>>,
    pub internal_bootstrap_callers: Arc<Vec<String>>,
    /// WP-IAM-SECURITY-01 FIX-E (IAM-P1-1): callers permitted to request `ct=true` on `/tokens/service-jwt`.
    pub cross_tenant_service_callers: Arc<Vec<String>>,
    /// Ephemeral token state (revoked JTIs / refresh markers / auth codes).
    /// Production wires `SqlTokenStore`; tests inject `InMemoryTokenStore` to
    /// run the HTTP layer without a database. SQL fidelity is owned by the
    /// store contract suite, not by the HTTP tests.
    pub token_store: Arc<dyn crate::store::TokenStore>,
    /// OAuth client registry (`token_oauth_clients`), same injection model.
    pub oauth_client_store: Arc<dyn crate::store::OAuthClientStore>,
    /// WP-IAM-SECURITY-01 FIX-C (IAM-P0-8): shared token revocation blacklist
    /// (`{prefix}blacklist:{jti}`) matching `api-gateway` & `iam-service`.
    /// When `None`, `/tokens/revoke` fails closed (503) so revocation never pretends to succeed.
    pub blacklist: Option<idevance_common_cache::TokenBlacklistService>,
}

impl TokenServerState {
    /// PEM of the active signing key (service-jwt minting, outbound iam
    /// bearer). Kept as a helper so call sites stay short.
    pub fn active_private_pem(&self) -> String {
        self.keys
            .read()
            .expect("keystore lock poisoned")
            .active()
            .private_pem
            .clone()
    }

    /// P1-01：判定 service-jwt 主体（验签后的 `sub`，即 canonical bootstrap
    /// owner）是否具备 grant 管理权限。清单比对前双方都做 canonical 归一
    ///（strip 宽限期 `#old` 后缀），宽限 token 与正式 token 等价。
    pub fn is_service_jwt_grant_admin(&self, subject: &str) -> bool {
        let canonical = crate::models::service_jwt_grant::canonical_owner(subject);
        self.service_jwt_grant_admins
            .iter()
            .any(|a| crate::models::service_jwt_grant::canonical_owner(a) == canonical)
    }

    /// AUTH-FIX1：判定 service-jwt 主体（验签后的 `sub`）是否具备
    /// Bootstrap Token 管理权限。语义与 [`Self::is_service_jwt_grant_admin`]
    /// 相同（canonical 归一比对，宽限 token 与正式 token 等价），但清单
    /// **独立**——本方法只读
    /// `service_jwt_bootstrap_token_admins`，绝不回退到 grant 清单。
    pub fn is_service_jwt_bootstrap_token_admin(&self, subject: &str) -> bool {
        let canonical = crate::models::service_jwt_grant::canonical_owner(subject);
        self.service_jwt_bootstrap_token_admins
            .iter()
            .any(|a| crate::models::service_jwt_grant::canonical_owner(a) == canonical)
    }

    fn subject_in_list(list: &[String], subject: &str) -> bool {
        let canonical = crate::models::service_jwt_grant::canonical_owner(subject);
        list.iter()
            .any(|a| crate::models::service_jwt_grant::canonical_owner(a) == canonical)
    }

    pub fn is_key_admin(&self, subject: &str) -> bool {
        Self::subject_in_list(&self.key_admins, subject)
    }

    pub fn is_oauth_client_admin(&self, subject: &str) -> bool {
        Self::subject_in_list(&self.oauth_client_admins, subject)
    }

    pub fn is_user_jwt_caller(&self, subject: &str) -> bool {
        Self::subject_in_list(&self.user_jwt_callers, subject)
    }

    pub fn is_internal_bootstrap_caller(&self, subject: &str) -> bool {
        Self::subject_in_list(&self.internal_bootstrap_callers, subject)
    }

    pub fn is_cross_tenant_service_caller(&self, subject: &str) -> bool {
        Self::subject_in_list(&self.cross_tenant_service_callers, subject)
    }
}

/// Fail-closed caller allowlist middleware mounted INSIDE `verify_aud_principal_middleware`.
/// Rejects authenticated `aud=token-service` callers whose `sub` is not in the given allowlist (403).
pub async fn require_key_admin_middleware(
    axum::extract::State(state): axum::extract::State<TokenServerState>,
    principal: idevance_jwt_ctx::Principal,
    req: axum::extract::Request,
    next: axum::middleware::Next,
) -> axum::response::Response {
    use axum::response::IntoResponse;
    if !state.is_key_admin(&principal.user_id) {
        tracing::warn!(sub = %principal.user_id, "denied /admin/keys access: caller not in key_admins");
        return (
            axum::http::StatusCode::FORBIDDEN,
            "caller not in key_admins",
        )
            .into_response();
    }
    next.run(req).await
}

pub async fn require_oauth_client_admin_middleware(
    axum::extract::State(state): axum::extract::State<TokenServerState>,
    principal: idevance_jwt_ctx::Principal,
    req: axum::extract::Request,
    next: axum::middleware::Next,
) -> axum::response::Response {
    use axum::response::IntoResponse;
    if !state.is_oauth_client_admin(&principal.user_id) {
        tracing::warn!(sub = %principal.user_id, "denied admin/client/resource access: caller not in oauth_client_admins");
        return (
            axum::http::StatusCode::FORBIDDEN,
            "caller not in oauth_client_admins",
        )
            .into_response();
    }
    next.run(req).await
}

pub async fn require_user_jwt_caller_middleware(
    axum::extract::State(state): axum::extract::State<TokenServerState>,
    principal: idevance_jwt_ctx::Principal,
    req: axum::extract::Request,
    next: axum::middleware::Next,
) -> axum::response::Response {
    use axum::response::IntoResponse;
    if !state.is_user_jwt_caller(&principal.user_id) {
        tracing::warn!(sub = %principal.user_id, "denied /tokens/user-jwt access: caller not in user_jwt_callers");
        return (
            axum::http::StatusCode::FORBIDDEN,
            "caller not in user_jwt_callers",
        )
            .into_response();
    }
    next.run(req).await
}

pub async fn require_internal_bootstrap_caller_middleware(
    axum::extract::State(state): axum::extract::State<TokenServerState>,
    principal: idevance_jwt_ctx::Principal,
    req: axum::extract::Request,
    next: axum::middleware::Next,
) -> axum::response::Response {
    use axum::response::IntoResponse;
    if !state.is_internal_bootstrap_caller(&principal.user_id) {
        tracing::warn!(sub = %principal.user_id, "denied /internal/bootstrap access: caller not in internal_bootstrap_callers");
        return (
            axum::http::StatusCode::FORBIDDEN,
            "caller not in internal_bootstrap_callers",
        )
            .into_response();
    }
    next.run(req).await
}

impl idevance_jwt_ctx::PrincipalStateProvider for TokenServerState {
    fn jwks(&self) -> Arc<idevance_common_jwt::JWKSCache> {
        self.jwks.clone()
    }
}

pub mod audit;
pub mod config;
pub mod db;
pub mod issuer;
pub mod keystore;
pub mod models;
pub mod openapi;
pub mod routes;
pub mod secret;
pub mod service;
pub mod store;

pub use config::{
    apply_env_overrides, load_config, load_config_with_env, validate_all_fields_present,
    Config as TokenServerConfig, DatabaseCfg, DbType, DEFAULT_CONFIG_PATH,
};
pub use idevance_common_jwt;
pub use issuer::TokenIssuer;
pub use routes::service_jwt::{
    handle_service_jwt, routes as service_jwt_routes, ServiceJwtRequest, ServiceJwtResponse,
};
