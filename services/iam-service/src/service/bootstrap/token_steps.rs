//! Bootstrap 跨服务步骤（S05~S07）：IAM 对 Token Service 的内部初始化调用。
//!
//! 设计基线 Q12：内部服务身份与授权关系**完全由 LMMS 定义**——固定清单
//! 以代码形式落在 token-service 的 `SYSTEM_GRANTS`（单一真相源），AI-PM
//! 请求不得传入。IAM 通过 token-service 的内部 provisioning 端点做
//! Check / 幂等 ensure：
//!
//! - `GET  /internal/bootstrap/readiness`  → 必需身份 + 必需 Grant 的状态
//!   （无任何凭据材料）。
//! - `POST /internal/bootstrap/ensure-grants` → 幂等补插缺失的系统 Grant
//!   （system_managed = TRUE）；已存在但被禁用的行 → conflicts（不覆盖）。
//!
//! 鉴权复用现有服务间机制：service-jwt（`aud=token-service`），由
//! `ServiceJwtCache` 从 IAM 自己的 bootstrap token 换取——Bootstrap
//! Password **绝不**用于服务间认证。
//!
//! 幂等键 = (owner, audience)（grant 表主键）/ owner（身份表主键）；
//! 重试与恢复不会产生重复身份或重复 Grant。

use std::sync::Arc;
use std::time::Duration;

use idevance_common_jwt::ServiceJwtCache;
use serde::Deserialize;

use super::admin_steps::StepFailure;

/// LMMS 内部必需服务身份（与 token-service SYSTEM_GRANTS 的 owner 并集
/// 一致；token-service 对 iam-service 主体缺失时拒绝启动）。
pub const REQUIRED_IDENTITIES: [&str; 2] = ["iam-service", "notification-service"];
/// S06 对应的既有内部授权关系：iam-service → token-service（登录链）。
pub const GRANT_IAM_TO_TOKEN: (&str, &str) = ("iam-service", "token-service");
/// S07 对应的既有内部授权关系：notification-service → iam-service。
pub const GRANT_NTF_TO_IAM: (&str, &str) = ("notification-service", "iam-service");

/// 身份状态（无凭据材料）。
#[derive(Debug, Clone, Deserialize)]
pub struct IdentityState {
    pub owner: String,
    pub exists: bool,
    #[serde(default)]
    pub status: Option<String>,
}

/// Grant 状态（无凭据材料）。
#[derive(Debug, Clone, Deserialize)]
pub struct GrantState {
    pub owner: String,
    pub audience: String,
    pub exists: bool,
    #[serde(default)]
    pub status: Option<String>,
    #[serde(default)]
    pub system_managed: Option<bool>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct ReadinessResponse {
    pub identities: Vec<IdentityState>,
    pub grants: Vec<GrantState>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct EnsureGrantsResponse {
    #[serde(default)]
    pub ensured: Vec<GrantState>,
    #[serde(default)]
    pub conflicts: Vec<GrantState>,
}

/// token-service provisioning 调用错误。
#[derive(Debug)]
pub enum ProvisionError {
    /// 网络 / 超时 / 5xx——依赖暂不可用，可恢复。
    Unreachable(String),
    /// 服务端明确拒绝（鉴权等）。
    Rejected(u16),
    /// 响应不符合契约。
    Malformed(String),
}

/// IAM → token-service 的 Bootstrap provisioning 客户端。
pub struct BootstrapProvisioner {
    service_jwt: Arc<ServiceJwtCache>,
    token_service_url: String,
    http: reqwest::Client,
}

impl BootstrapProvisioner {
    pub fn new(service_jwt: Arc<ServiceJwtCache>, token_service_url: String) -> Self {
        Self {
            service_jwt,
            token_service_url,
            http: reqwest::Client::builder()
                .timeout(Duration::from_secs(5))
                .build()
                .expect("reqwest client"),
        }
    }

    fn map_err(e: reqwest::Error) -> ProvisionError {
        if e.is_timeout() || e.is_connect() || e.is_request() {
            ProvisionError::Unreachable(e.to_string())
        } else {
            ProvisionError::Unreachable(format!("token-service request failed: {e}"))
        }
    }

    async fn get(&self, path: &str) -> Result<reqwest::Response, ProvisionError> {
        let service_jwt = self.jwt_token().await?;
        let resp = self.send_get(path, &service_jwt).await?;
        // SJA-03 (OD-3): readiness GET — only an EXACT 401 from the token-service
        // auth middleware triggers the one-time recovery (conditional
        // invalidation + SJA-01 singleflight) and one replay; every other
        // status keeps its existing semantics. A second 401 is terminal.
        if resp.status() == reqwest::StatusCode::UNAUTHORIZED {
            let recovered = self.recover(service_jwt).await?;
            return self.send_get(path, &recovered).await;
        }
        Ok(resp)
    }

    async fn post(&self, path: &str) -> Result<reqwest::Response, ProvisionError> {
        let service_jwt = self.jwt_token().await?;
        let resp = self.send_post(path, &service_jwt).await?;
        // SJA-03 (OD-3): ensure-grants POST replay is allowed only because the
        // production route mounts `verify_aud_principal_middleware` as the
        // OUTERMOST layer (token-service/src/main.rs) before the caller
        // allowlist and handler — an exact 401 provably originates before the
        // handler ran — and the handler itself is an idempotent ensure keyed
        // by (owner, audience). One recovery, one identical-body replay; a
        // second 401 is terminal.
        if resp.status() == reqwest::StatusCode::UNAUTHORIZED {
            let recovered = self.recover(service_jwt).await?;
            return self.send_post(path, &recovered).await;
        }
        Ok(resp)
    }

    /// Service-JWT fetch for one attempt (cold cache / refresh window via
    /// `get()`); a mint failure here means the FIRST request is never sent.
    async fn jwt_token(&self) -> Result<String, ProvisionError> {
        self.service_jwt
            .get("token-service")
            .await
            .map_err(|e| ProvisionError::Unreachable(format!("service-jwt mint failed: {e}")))
    }

    /// SJA-03 one-time recovery after an exact 401: conditional invalidation
    /// of the rejected token + existing `get()` / SJA-01 singleflight. A
    /// recovery failure propagates as Unreachable (dependency unavailable)
    /// and the caller never replays the business request.
    async fn recover(&self, rejected: String) -> Result<String, ProvisionError> {
        self.service_jwt
            .recover_after_unauthorized("token-service", &rejected)
            .await
            .map_err(|e| ProvisionError::Unreachable(format!("service-jwt recovery failed: {e}")))
    }

    /// One GET attempt; the 401 replay reuses the exact same URL with only
    /// the Authorization header replaced.
    async fn send_get(&self, path: &str, token: &str) -> Result<reqwest::Response, ProvisionError> {
        let url = format!(
            "{}/internal/bootstrap{path}",
            self.token_service_url.trim_end_matches('/')
        );
        self.http
            .get(url)
            .bearer_auth(token)
            .send()
            .await
            .map_err(Self::map_err)
    }

    /// One POST attempt with the fixed `{}` body; the 401 replay reuses the
    /// exact same URL and body with only the Authorization header replaced.
    async fn send_post(
        &self,
        path: &str,
        token: &str,
    ) -> Result<reqwest::Response, ProvisionError> {
        let url = format!(
            "{}/internal/bootstrap{path}",
            self.token_service_url.trim_end_matches('/')
        );
        self.http
            .post(url)
            .bearer_auth(token)
            .json(&serde_json::json!({}))
            .send()
            .await
            .map_err(Self::map_err)
    }

    async fn parse<T: for<'de> Deserialize<'de>>(
        resp: reqwest::Response,
    ) -> Result<T, ProvisionError> {
        let status = resp.status();
        if !status.is_success() {
            return Err(if status.is_server_error() {
                ProvisionError::Unreachable(format!("token-service {status}"))
            } else {
                ProvisionError::Rejected(status.as_u16())
            });
        }
        resp.json::<T>()
            .await
            .map_err(|e| ProvisionError::Malformed(e.to_string()))
    }

    /// S05 数据源：必需身份 + 必需 Grant 状态（token-service 按自己的
    /// SYSTEM_GRANTS 清单计算，IAM 不传任何拓扑）。
    pub async fn readiness(&self) -> Result<ReadinessResponse, ProvisionError> {
        let resp = self.get("/readiness").await?;
        Self::parse(resp).await
    }

    /// S06/S07 数据源：幂等 ensure 全部系统 Grant（稳定幂等键 owner+audience）。
    pub async fn ensure_grants(&self) -> Result<EnsureGrantsResponse, ProvisionError> {
        let resp = self.post("/ensure-grants").await?;
        Self::parse(resp).await
    }
}

// ── S05：内部服务身份确认（Check-only）──────────────────────────────────

pub async fn run_internal_identities(
    provisioner: &BootstrapProvisioner,
) -> Result<(), StepFailure> {
    let readiness = match provisioner.readiness().await {
        Ok(r) => r,
        Err(ProvisionError::Unreachable(_)) | Err(ProvisionError::Rejected(_)) => {
            return Err(StepFailure::Dependency("token service unavailable"))
        }
        Err(ProvisionError::Malformed(_)) => {
            return Err(StepFailure::Dependency("token service response invalid"))
        }
    };
    for owner in REQUIRED_IDENTITIES {
        let ok = readiness
            .identities
            .iter()
            .any(|i| i.owner == owner && i.exists && i.status.as_deref() == Some("active"));
        if !ok {
            // 摘要不含服务名（不向调用方泄漏内部拓扑细节）。
            return Err(StepFailure::Failed("required service identity not ready"));
        }
    }
    Ok(())
}

// ── S06 / S07：内部授权关系 ensure（幂等 provisioning）──────────────────

pub async fn run_grant_iam_to_token(provisioner: &BootstrapProvisioner) -> Result<(), StepFailure> {
    ensure_single_grant(provisioner, GRANT_IAM_TO_TOKEN.0, GRANT_IAM_TO_TOKEN.1).await
}

pub async fn run_grant_ntf_to_iam(provisioner: &BootstrapProvisioner) -> Result<(), StepFailure> {
    ensure_single_grant(provisioner, GRANT_NTF_TO_IAM.0, GRANT_NTF_TO_IAM.1).await
}

async fn ensure_single_grant(
    provisioner: &BootstrapProvisioner,
    owner: &str,
    audience: &str,
) -> Result<(), StepFailure> {
    let resp = match provisioner.ensure_grants().await {
        Ok(r) => r,
        Err(ProvisionError::Unreachable(_)) | Err(ProvisionError::Rejected(_)) => {
            return Err(StepFailure::Dependency("token service unavailable"))
        }
        Err(ProvisionError::Malformed(_)) => {
            return Err(StepFailure::Dependency("token service response invalid"))
        }
    };
    // 已存在但被禁用 → 冲突（不覆盖既有授权）。
    if resp
        .conflicts
        .iter()
        .any(|c| c.owner == owner && c.audience == audience)
    {
        return Err(StepFailure::Conflict(
            "required internal grant exists but is disabled".into(),
        ));
    }
    let entry = resp
        .ensured
        .iter()
        .find(|g| g.owner == owner && g.audience == audience);
    match entry {
        Some(g) if g.exists && g.status.as_deref() == Some("active") => Ok(()),
        Some(_) => Err(StepFailure::Failed("required internal grant not active")),
        None => Err(StepFailure::Failed("required internal grant missing")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn required_identities_cover_known_topology() {
        assert_eq!(REQUIRED_IDENTITIES.len(), 2);
        assert!(REQUIRED_IDENTITIES.contains(&"iam-service"));
        assert!(REQUIRED_IDENTITIES.contains(&"notification-service"));
    }

    #[test]
    fn grant_pairs_match_design() {
        assert_eq!(GRANT_IAM_TO_TOKEN, ("iam-service", "token-service"));
        assert_eq!(GRANT_NTF_TO_IAM, ("notification-service", "iam-service"));
    }

    #[test]
    fn readiness_response_parses_minimal_json() {
        let raw = serde_json::json!({
            "identities": [{"owner": "iam-service", "exists": true, "status": "active"}],
            "grants": [{"owner": "iam-service", "audience": "token-service", "exists": true}]
        });
        let r: ReadinessResponse = serde_json::from_value(raw).expect("parse");
        assert_eq!(r.identities.len(), 1);
        assert_eq!(r.grants[0].system_managed, None);
    }

    #[test]
    fn ensure_response_defaults_empty() {
        let raw = serde_json::json!({});
        let r: EnsureGrantsResponse = serde_json::from_value(raw).expect("parse");
        assert!(r.ensured.is_empty());
        assert!(r.conflicts.is_empty());
    }
}

// ── SJA-03: one-time 401 recovery tests ────────────────────────────────────
//
// The OD-3 middleware-before-handler proof for both bootstrap endpoints
// lives in token-service (tests/sja03_post_401_before_handler_test.rs) with
// the REAL verify_aud + internal-bootstrap-caller stack. These in-crate
// tests pin the CLIENT behavior: one recovery mint, one identical replay,
// second-401 terminal, mint failure / 403 / 5xx never replay.

#[cfg(test)]
mod sja03_tests {
    use super::*;
    use idevance_common_jwt::ServiceJwtConfig;
    use wiremock::matchers::{body_json, header, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    const TEST_TOKEN_PRIVATE_PEM: &str =
        include_str!("../../../../token-service/tests/fixtures/test_token_private.pem");
    const READINESS_PATH: &str = "/internal/bootstrap/readiness";
    const ENSURE_PATH: &str = "/internal/bootstrap/ensure-grants";

    /// Provisioner whose cache is primed with a locally-signed T1 (the
    /// rejected token) and whose recovery mints hit the wiremock `token_uri`.
    async fn provisioner(base: String, token_uri: String) -> (BootstrapProvisioner, String) {
        let cache = Arc::new(ServiceJwtCache::new(
            ServiceJwtConfig {
                token_service_url: token_uri,
                bootstrap_token: "bt-test".into(),
                caller_service_name: "iam-service".into(),
                caller_tenant: 1,
                refresh_skew: Duration::from_secs(60),
                request_timeout: Duration::from_secs(5),
            },
            reqwest::Client::builder().no_proxy().build().unwrap(),
            TEST_TOKEN_PRIVATE_PEM.to_string(),
        ));
        let primed = cache
            .prime_cache("token-service", Duration::from_secs(300))
            .await
            .unwrap();
        (BootstrapProvisioner::new(cache, base), primed)
    }

    async fn mount_mint(server: &MockServer) {
        Mock::given(method("POST"))
            .and(path("/tokens/service-jwt"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!(
                {"access_token": "jwt-recovered", "expires_in": 3600}
            )))
            .mount(server)
            .await;
    }

    async fn request_count(server: &MockServer, p: &str) -> usize {
        server
            .received_requests()
            .await
            .unwrap_or_default()
            .iter()
            .filter(|req| req.url.path() == p)
            .count()
    }

    /// C-12: readiness GET — first attempt (T1) → 401; recovery mint (T2);
    /// replay (T2) → 200 and the response decodes.
    #[tokio::test]
    async fn readiness_recovers_once_after_401() {
        let token = MockServer::start().await;
        let base = MockServer::start().await;
        let (p, primed) = provisioner(base.uri(), token.uri()).await;

        mount_mint(&token).await;
        Mock::given(method("GET"))
            .and(path(READINESS_PATH))
            .and(header("authorization", format!("Bearer {primed}")))
            .respond_with(ResponseTemplate::new(401))
            .expect(1)
            .mount(&base)
            .await;
        Mock::given(method("GET"))
            .and(path(READINESS_PATH))
            .and(header("authorization", "Bearer jwt-recovered"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "identities": [
                    {"owner": "iam-service", "exists": true, "status": "active"}
                ],
                "grants": []
            })))
            .expect(1)
            .mount(&base)
            .await;

        let r = p.readiness().await.expect("recovery replay must succeed");
        assert_eq!(r.identities.len(), 1);
        assert_eq!(request_count(&base, READINESS_PATH).await, 2);
        assert_eq!(request_count(&token, "/tokens/service-jwt").await, 1);
    }

    /// C-12: ensure-grants POST — the replay carries the IDENTICAL `{}` body
    /// (the exact `body_json` matcher on the success mock proves it) and the
    /// new bearer.
    #[tokio::test]
    async fn ensure_grants_recovers_once_after_401_with_identical_body() {
        let token = MockServer::start().await;
        let base = MockServer::start().await;
        let (p, primed) = provisioner(base.uri(), token.uri()).await;

        mount_mint(&token).await;
        Mock::given(method("POST"))
            .and(path(ENSURE_PATH))
            .and(header("authorization", format!("Bearer {primed}")))
            .respond_with(ResponseTemplate::new(401))
            .expect(1)
            .mount(&base)
            .await;
        Mock::given(method("POST"))
            .and(path(ENSURE_PATH))
            .and(header("authorization", "Bearer jwt-recovered"))
            .and(body_json(serde_json::json!({})))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "ensured": [
                    {"owner": "iam-service", "audience": "token-service",
                     "exists": true, "status": "active", "system_managed": true}
                ],
                "conflicts": []
            })))
            .expect(1)
            .mount(&base)
            .await;

        let r = p
            .ensure_grants()
            .await
            .expect("recovery replay must succeed");
        assert_eq!(r.ensured.len(), 1);
        assert!(r.conflicts.is_empty());
        assert_eq!(request_count(&base, ENSURE_PATH).await, 2);
        assert_eq!(request_count(&token, "/tokens/service-jwt").await, 1);
    }

    /// C-09: the replayed ensure-grants POST also returns 401 → terminal
    /// (`Rejected(401)`); exactly two POSTs and one recovery mint.
    #[tokio::test]
    async fn ensure_grants_second_401_is_terminal() {
        let token = MockServer::start().await;
        let base = MockServer::start().await;
        let (p, _primed) = provisioner(base.uri(), token.uri()).await;

        mount_mint(&token).await;
        Mock::given(method("POST"))
            .and(path(ENSURE_PATH))
            .respond_with(ResponseTemplate::new(401))
            .mount(&base)
            .await;

        let err = p
            .ensure_grants()
            .await
            .expect_err("second 401 must be terminal");
        assert!(
            matches!(err, ProvisionError::Rejected(401)),
            "the replayed 401 must surface as Rejected(401), got: {err:?}"
        );
        assert_eq!(request_count(&base, ENSURE_PATH).await, 2);
        assert_eq!(request_count(&token, "/tokens/service-jwt").await, 1);
    }

    /// C-08: recovery mint fails (origin 500) → the business request is NOT
    /// replayed (exactly one GET) and the error classifies as Unreachable.
    #[tokio::test]
    async fn readiness_mint_failure_after_401_does_not_replay() {
        let token = MockServer::start().await;
        let base = MockServer::start().await;
        let (p, _primed) = provisioner(base.uri(), token.uri()).await;

        Mock::given(method("POST"))
            .and(path("/tokens/service-jwt"))
            .respond_with(ResponseTemplate::new(500))
            .mount(&token)
            .await;
        Mock::given(method("GET"))
            .and(path(READINESS_PATH))
            .respond_with(ResponseTemplate::new(401))
            .mount(&base)
            .await;

        let err = p
            .readiness()
            .await
            .expect_err("mint failure must fail the call");
        assert!(
            matches!(err, ProvisionError::Unreachable(ref m) if m.contains("recovery failed")),
            "the recovery mint failure must classify as Unreachable, got: {err:?}"
        );
        assert_eq!(request_count(&base, READINESS_PATH).await, 1);
        assert_eq!(request_count(&token, "/tokens/service-jwt").await, 1);
    }

    /// C-07: 403 (internal-bootstrap caller allowlist) never triggers the
    /// recovery — exactly one POST, zero mints.
    #[tokio::test]
    async fn ensure_grants_403_never_recovers() {
        let token = MockServer::start().await;
        let base = MockServer::start().await;
        let (p, _primed) = provisioner(base.uri(), token.uri()).await;

        Mock::given(method("POST"))
            .and(path(ENSURE_PATH))
            .respond_with(ResponseTemplate::new(403))
            .mount(&base)
            .await;

        let err = p
            .ensure_grants()
            .await
            .expect_err("403 must fail without recovery");
        assert!(matches!(err, ProvisionError::Rejected(403)), "got: {err:?}");
        assert_eq!(request_count(&base, ENSURE_PATH).await, 1);
        assert_eq!(request_count(&token, "/tokens/service-jwt").await, 0);
    }

    /// C-06: 5xx keeps its existing Unreachable semantics — exactly one
    /// GET, no recovery.
    #[tokio::test]
    async fn readiness_500_never_recovers() {
        let token = MockServer::start().await;
        let base = MockServer::start().await;
        let (p, _primed) = provisioner(base.uri(), token.uri()).await;

        Mock::given(method("GET"))
            .and(path(READINESS_PATH))
            .respond_with(ResponseTemplate::new(500))
            .mount(&base)
            .await;

        let err = p
            .readiness()
            .await
            .expect_err("500 must fail without recovery");
        assert!(
            matches!(err, ProvisionError::Unreachable(_)),
            "got: {err:?}"
        );
        assert_eq!(request_count(&base, READINESS_PATH).await, 1);
        assert_eq!(request_count(&token, "/tokens/service-jwt").await, 0);
    }
}
