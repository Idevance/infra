//! WP-IAM-SECURITY-01 FIX-C (IAM-P0-5): Principal must reject refresh and resource tokens.

use idevance_common_jwt::{sign_token, JWKSCache};
use idevance_jwt_ctx::{Principal, PrincipalError, PrincipalVerifyError};
use serde_json::json;
use std::time::Duration;

const TEST_PRIVATE_PEM: &str =
    include_str!("../../../services/token-service/tests/fixtures/test_token_private.pem");
const TEST_PUBLIC_PEM: &str =
    include_str!("../../../services/token-service/tests/fixtures/test_token_public.pem");

fn sign_with_scope(scope: &str) -> String {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64;
    let claims = json!({
        "iss": "test-issuer",
        "sub": "user-1",
        "tid": 1,
        "scope": scope,
        "jti": "jti-scope-test",
        "iat": now,
        "exp": now + 3600,
    });
    sign_token(TEST_PRIVATE_PEM, &claims, Duration::from_secs(3600)).expect("sign")
}

#[tokio::test]
async fn principal_rejects_refresh_and_resource_tokens() {
    let cache = JWKSCache::from_pem(TEST_PUBLIC_PEM).expect("jwks");

    let refresh_tok = sign_with_scope("refresh");
    let err = Principal::from_token(&refresh_tok, &cache, None)
        .await
        .unwrap_err();
    assert!(
        matches!(err, PrincipalVerifyError::InvalidTokenType),
        "refresh token must be rejected by Principal::from_token, got {err:?}"
    );
    #[allow(deprecated)]
    let err_decode = Principal::from_jwt_payload(&refresh_tok).unwrap_err();
    assert!(matches!(err_decode, PrincipalError::InvalidTokenType));

    let resource_tok = sign_with_scope("resource");
    let err = Principal::from_token(&resource_tok, &cache, None)
        .await
        .unwrap_err();
    assert!(
        matches!(err, PrincipalVerifyError::InvalidTokenType),
        "resource token must be rejected by Principal::from_token, got {err:?}"
    );

    let access_tok = sign_with_scope("access");
    let p = Principal::from_token(&access_tok, &cache, None)
        .await
        .expect("access token must succeed");
    assert_eq!(p.user_id, "user-1");
}
