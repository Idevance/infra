use idevance_common_jwt::{ServiceJwtCache, ServiceJwtError};
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use std::time::Duration;
use thiserror::Error;

#[derive(Debug, Serialize)]
struct UserJwtRequest {
    user_id: String,
    user_code: String,
    claims: serde_json::Value,
    ttl_secs: u64,
}

#[derive(Debug, Deserialize)]
struct UserJwtResponse {
    access_token: String,
    #[allow(dead_code)]
    expires_in: u64,
}

#[derive(Error, Debug)]
pub enum TokenForwardError {
    #[error("service-jwt mint failed: {0}")]
    ServiceJwt(#[from] ServiceJwtError),
    #[error("token-service http error: {0}")]
    Http(#[from] reqwest::Error),
    #[error("token-service rejected request: status={0}")]
    Rejected(u16),
}

/// Forwards user-JWT issuance to the token-service over the service mesh.
/// The call is gated by a service-jwt with `aud=token-service` minted from
/// our bootstrap token, so only services holding a bootstrap token can mint.
pub struct TokenForwardClient {
    service_jwt: Arc<ServiceJwtCache>,
    token_service_url: String,
    http: reqwest::Client,
}

impl TokenForwardClient {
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

    pub async fn issue_user_jwt(
        &self,
        user_id: &str,
        user_code: &str,
        claims: serde_json::Value,
        ttl_secs: u64,
    ) -> Result<String, TokenForwardError> {
        let service_jwt = self.service_jwt.get("token-service").await?;
        let url = format!(
            "{}/tokens/user-jwt",
            self.token_service_url.trim_end_matches('/')
        );
        let req = UserJwtRequest {
            user_id: user_id.to_string(),
            user_code: user_code.to_string(),
            claims,
            ttl_secs,
        };
        let resp = self.send_user_jwt(&url, &req, &service_jwt).await?;
        // SJA-03 (OD-3): 401 recovery for this audited POST path is allowed
        // only because the production route mounts `verify_aud_principal_middleware`
        // as the OUTERMOST layer (token-service/src/main.rs) and the handler
        // itself can only return 200/500 — an exact 401 therefore provably
        // originates from the auth middleware BEFORE the handler executed.
        // One conditional recovery, then one replay of the identical request
        // body with the recovered token; a second 401 (or any other status)
        // is returned untouched — no second recovery, no recursion.
        if resp.status() == reqwest::StatusCode::UNAUTHORIZED {
            let recovered = self
                .service_jwt
                .recover_after_unauthorized("token-service", &service_jwt)
                .await?;
            let resp = self.send_user_jwt(&url, &req, &recovered).await?;
            return Self::finish_user_jwt(resp).await;
        }
        Self::finish_user_jwt(resp).await
    }

    /// One user-jwt POST attempt with the given token; the 401 replay reuses
    /// the exact same URL and JSON body with only the Authorization header
    /// replaced.
    async fn send_user_jwt(
        &self,
        url: &str,
        req: &UserJwtRequest,
        token: &str,
    ) -> Result<reqwest::Response, TokenForwardError> {
        Ok(self
            .http
            .post(url)
            .timeout(Duration::from_secs(5))
            .bearer_auth(token)
            .json(req)
            .send()
            .await?)
    }

    /// Shared response handling for both attempts (non-success → Rejected,
    /// success → parsed access token). The second 401 lands here untouched.
    async fn finish_user_jwt(resp: reqwest::Response) -> Result<String, TokenForwardError> {
        let status = resp.status();
        if !status.is_success() {
            return Err(TokenForwardError::Rejected(status.as_u16()));
        }
        let parsed: UserJwtResponse = resp.json().await?;
        Ok(parsed.access_token)
    }
}

// ── SJA-03: one-time 401 recovery tests ────────────────────────────────────
//
// The OD-3 middleware-before-handler proof for this endpoint lives in
// token-service (tests/sja03_post_401_before_handler_test.rs) with the REAL
// verify_aud + caller-allowlist stack. These in-crate tests pin the CLIENT
// behavior: exactly one recovery mint, exactly one identical-body replay,
// second-401 terminal, mint failure / 403 / 5xx never replay.

#[cfg(test)]
mod sja03_tests {
    use super::*;
    use idevance_common_jwt::ServiceJwtConfig;
    use wiremock::matchers::{body_json, header, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    const TEST_TOKEN_PRIVATE_PEM: &str =
        include_str!("../../../token-service/tests/fixtures/test_token_private.pem");
    const USER_JWT_PATH: &str = "/tokens/user-jwt";

    fn test_request() -> UserJwtRequest {
        UserJwtRequest {
            user_id: "u-1".into(),
            user_code: "U1".into(),
            claims: serde_json::json!({"role": "admin"}),
            ttl_secs: 3600,
        }
    }

    /// Client whose cache is primed with a locally-signed T1 (the rejected
    /// token) and whose recovery mints hit the wiremock `token_uri`.
    async fn client(base: String, token_uri: String) -> (TokenForwardClient, String) {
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
        (TokenForwardClient::new(cache, base), primed)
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

    async fn post_count(server: &MockServer, p: &str) -> usize {
        server
            .received_requests()
            .await
            .unwrap_or_default()
            .iter()
            .filter(|req| req.url.path() == p)
            .count()
    }

    /// C-11 (client side): first POST (T1) → 401; recovery mint (T2); the
    /// replay POST carries the identical JSON body and the NEW bearer. The
    /// exact `body_json` matcher on the success mock PROVES body identity.
    #[tokio::test]
    async fn issue_user_jwt_recovers_once_after_401_with_identical_body() {
        let token = MockServer::start().await;
        let base = MockServer::start().await;
        let (c, primed) = client(base.uri(), token.uri()).await;

        mount_mint(&token).await;
        let req = test_request();
        let expected_body = serde_json::json!({
            "user_id": "u-1",
            "user_code": "U1",
            "claims": {"role": "admin"},
            "ttl_secs": 3600,
        });
        Mock::given(method("POST"))
            .and(path(USER_JWT_PATH))
            .and(header("authorization", format!("Bearer {primed}")))
            .respond_with(ResponseTemplate::new(401))
            .expect(1)
            .mount(&base)
            .await;
        Mock::given(method("POST"))
            .and(path(USER_JWT_PATH))
            .and(header("authorization", "Bearer jwt-recovered"))
            .and(body_json(expected_body))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!(
                {"access_token": "user-jwt-ok", "expires_in": 3600}
            )))
            .expect(1)
            .mount(&base)
            .await;

        let issued = c
            .issue_user_jwt(
                &req.user_id,
                &req.user_code,
                req.claims.clone(),
                req.ttl_secs,
            )
            .await
            .expect("recovery replay must succeed");
        assert_eq!(issued, "user-jwt-ok");
        assert_eq!(post_count(&base, USER_JWT_PATH).await, 2);
        assert_eq!(post_count(&token, "/tokens/service-jwt").await, 1);
    }

    /// C-09 (client side): the replay also returns 401 → terminal. Exactly
    /// two POSTs, one recovery mint, `Rejected(401)` surfaced.
    #[tokio::test]
    async fn issue_user_jwt_second_401_is_terminal() {
        let token = MockServer::start().await;
        let base = MockServer::start().await;
        let (c, _primed) = client(base.uri(), token.uri()).await;

        mount_mint(&token).await;
        Mock::given(method("POST"))
            .and(path(USER_JWT_PATH))
            .respond_with(ResponseTemplate::new(401))
            .mount(&base)
            .await;

        let err = c
            .issue_user_jwt("u-1", "U1", serde_json::json!({}), 3600)
            .await
            .expect_err("second 401 must be terminal");
        assert!(
            matches!(err, TokenForwardError::Rejected(401)),
            "the replayed 401 must surface as Rejected(401), got: {err}"
        );
        assert_eq!(post_count(&base, USER_JWT_PATH).await, 2);
        assert_eq!(post_count(&token, "/tokens/service-jwt").await, 1);
    }

    /// C-08: recovery mint fails (origin 500) → the business request is NOT
    /// replayed (exactly one POST) and the mint failure classification
    /// surfaces.
    #[tokio::test]
    async fn issue_user_jwt_mint_failure_after_401_does_not_replay() {
        let token = MockServer::start().await;
        let base = MockServer::start().await;
        let (c, _primed) = client(base.uri(), token.uri()).await;

        Mock::given(method("POST"))
            .and(path("/tokens/service-jwt"))
            .respond_with(ResponseTemplate::new(500))
            .mount(&token)
            .await;
        Mock::given(method("POST"))
            .and(path(USER_JWT_PATH))
            .respond_with(ResponseTemplate::new(401))
            .mount(&base)
            .await;

        let err = c
            .issue_user_jwt("u-1", "U1", serde_json::json!({}), 3600)
            .await
            .expect_err("mint failure must fail the call");
        assert!(
            matches!(
                err,
                TokenForwardError::ServiceJwt(ServiceJwtError::TokenServiceUnavailable(_))
            ),
            "the mint failure must surface as ServiceJwt, got: {err}"
        );
        assert_eq!(post_count(&base, USER_JWT_PATH).await, 1);
        assert_eq!(post_count(&token, "/tokens/service-jwt").await, 1);
    }

    /// C-07: 403 (caller allowlist) is authorization, not authentication —
    /// exactly one POST, no recovery mint.
    #[tokio::test]
    async fn issue_user_jwt_403_never_recovers() {
        let token = MockServer::start().await;
        let base = MockServer::start().await;
        let (c, _primed) = client(base.uri(), token.uri()).await;

        Mock::given(method("POST"))
            .and(path(USER_JWT_PATH))
            .respond_with(ResponseTemplate::new(403))
            .mount(&base)
            .await;

        let err = c
            .issue_user_jwt("u-1", "U1", serde_json::json!({}), 3600)
            .await
            .expect_err("403 must fail without recovery");
        assert!(
            matches!(err, TokenForwardError::Rejected(403)),
            "got: {err}"
        );
        assert_eq!(post_count(&base, USER_JWT_PATH).await, 1);
        assert_eq!(post_count(&token, "/tokens/service-jwt").await, 0);
    }

    /// C-06: 5xx keeps its existing semantics — exactly one POST, no
    /// recovery.
    #[tokio::test]
    async fn issue_user_jwt_500_never_recovers() {
        let token = MockServer::start().await;
        let base = MockServer::start().await;
        let (c, _primed) = client(base.uri(), token.uri()).await;

        Mock::given(method("POST"))
            .and(path(USER_JWT_PATH))
            .respond_with(ResponseTemplate::new(500))
            .mount(&base)
            .await;

        let err = c
            .issue_user_jwt("u-1", "U1", serde_json::json!({}), 3600)
            .await
            .expect_err("500 must fail without recovery");
        assert!(
            matches!(err, TokenForwardError::Rejected(500)),
            "got: {err}"
        );
        assert_eq!(post_count(&base, USER_JWT_PATH).await, 1);
        assert_eq!(post_count(&token, "/tokens/service-jwt").await, 0);
    }

    /// C-06 / OD-4: 429 is rate limiting, not authentication — exactly one
    /// POST, no recovery.
    #[tokio::test]
    async fn issue_user_jwt_429_never_recovers() {
        let token = MockServer::start().await;
        let base = MockServer::start().await;
        let (c, _primed) = client(base.uri(), token.uri()).await;

        Mock::given(method("POST"))
            .and(path(USER_JWT_PATH))
            .respond_with(ResponseTemplate::new(429))
            .mount(&base)
            .await;

        let err = c
            .issue_user_jwt("u-1", "U1", serde_json::json!({}), 3600)
            .await
            .expect_err("429 must fail without recovery");
        assert!(
            matches!(err, TokenForwardError::Rejected(429)),
            "got: {err}"
        );
        assert_eq!(post_count(&base, USER_JWT_PATH).await, 1);
        assert_eq!(post_count(&token, "/tokens/service-jwt").await, 0);
    }

    /// C-06 / OD-4: a transport failure carries no HTTP status at all — no
    /// recovery decision exists without a response; the transport error
    /// surfaces and no mint is attempted.
    #[tokio::test]
    async fn issue_user_jwt_transport_error_never_recovers() {
        let base = MockServer::start().await;
        // No token-service mock is reachable at all (unroutable port).
        let cache = Arc::new(ServiceJwtCache::new(
            ServiceJwtConfig {
                token_service_url: "http://127.0.0.1:1".into(),
                bootstrap_token: "bt-test".into(),
                caller_service_name: "iam-service".into(),
                caller_tenant: 1,
                refresh_skew: Duration::from_secs(60),
                request_timeout: Duration::from_secs(5),
            },
            reqwest::Client::builder().no_proxy().build().unwrap(),
            TEST_TOKEN_PRIVATE_PEM.to_string(),
        ));
        let c = TokenForwardClient::new(cache, base.uri());

        // The FIRST get() (transport failure) fails the call before any
        // request is sent — no business POST, no recovery path.
        let err = c
            .issue_user_jwt("u-1", "U1", serde_json::json!({}), 3600)
            .await
            .expect_err("transport failure must surface");
        assert!(
            matches!(
                err,
                TokenForwardError::ServiceJwt(ServiceJwtError::TokenServiceUnavailable(_))
            ),
            "the initial mint transport failure must surface, got: {err}"
        );
        assert_eq!(post_count(&base, USER_JWT_PATH).await, 0);
    }
}
