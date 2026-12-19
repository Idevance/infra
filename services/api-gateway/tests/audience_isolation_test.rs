//! WP-IAM-SECURITY-01 FIX-E (IAM-P1-1) Gateway audience isolation negative tests (PURE).
//!
//! Covers #14: token carrying wrong audience (e.g. `aud="file-service"`) or `purpose="service"`
//! calling a protected gateway endpoint -> 401 Unauthorized; valid `aud="coder-micro-services"`
//! passes (200).

use api_gateway::{
    middleware::{auth_middleware, rate_limit::RouteLimiterSet},
    perm_epoch_cache::PermEpochCache,
    AppState, RouteTable, RouterConfig,
};
use axum::{
    body::Body,
    http::{Request, StatusCode},
    middleware as axum_mw,
    routing::get,
    Router,
};
use idevance_common_cache::{MemoryCache, TokenBlacklistService};
use idevance_common_jwt::{sign_token, JWKSCache};
use serde_json::json;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpListener;
use tower::ServiceExt;

const TEST_PRIVATE_PEM: &str =
    include_str!("../../token-service/tests/fixtures/test_token_private.pem");
const TEST_PUBLIC_PEM: &str =
    include_str!("../../token-service/tests/fixtures/test_token_public.pem");

async fn start_noop_redis() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            tokio::spawn(async move {
                let (rd, mut wr) = stream.into_split();
                let mut reader = BufReader::new(rd);
                loop {
                    let mut line = String::new();
                    let Ok(n) = reader.read_line(&mut line).await else {
                        break;
                    };
                    if n == 0 {
                        break;
                    }
                    let trimmed = line.trim_end_matches(&['\r', '\n'][..]);
                    let args = if let Some(c) = trimmed.strip_prefix('*') {
                        let count: usize = c.parse().unwrap_or(0);
                        let mut v = Vec::with_capacity(count);
                        for _ in 0..count {
                            let mut ll = String::new();
                            if reader.read_line(&mut ll).await.is_err() {
                                break;
                            }
                            let len: usize = ll
                                .trim_end_matches(&['\r', '\n'][..])
                                .strip_prefix('$')
                                .and_then(|s| s.parse().ok())
                                .unwrap_or(0);
                            let mut buf = vec![0u8; len + 2];
                            if reader.read_exact(&mut buf).await.is_err() {
                                break;
                            }
                            v.push(String::from_utf8_lossy(&buf[..len]).into_owned());
                        }
                        v
                    } else {
                        trimmed.split_whitespace().map(|s| s.to_string()).collect()
                    };
                    if args.is_empty() {
                        break;
                    }
                    let reply = match args[0].to_ascii_uppercase().as_str() {
                        "PING" => "+PONG\r\n",
                        "GET" => "$-1\r\n",
                        _ => "+OK\r\n",
                    };
                    if wr.write_all(reply.as_bytes()).await.is_err() {
                        break;
                    }
                }
            });
        }
    });
    format!("redis://127.0.0.1:{}", addr.port())
}

#[tokio::test]
async fn gateway_rejects_wrong_audience_and_service_jwt() {
    let redis_url = start_noop_redis().await;
    let client = redis::Client::open(redis_url.as_str()).unwrap();
    let redis_conn = client.get_multiplexed_async_connection().await.unwrap();
    let rl_conn = redis::aio::ConnectionManager::new(client).await.unwrap();

    let state = Arc::new(AppState {
        jwks_cache: Arc::new(JWKSCache::from_pem(TEST_PUBLIC_PEM).unwrap()),
        perm_epoch_cache: PermEpochCache::new(Duration::from_secs(5)),
        redis_conn,
        redis_prefix: "superpowers:".into(),
        blacklist: TokenBlacklistService::new(Arc::new(MemoryCache::new(1024)), "superpowers:"),
        router_cfg: Arc::new(RouterConfig {
            resilient: Arc::new(idevance_common_http::ResilientClient::new(
                reqwest::Client::new(),
                idevance_common_http::ResilienceConfig::default(),
                Arc::new(idevance_common_http::NoopObserver),
            )),
            egress_map: Arc::new(HashMap::new()),
        }),
        route_table: Arc::new(arc_swap::ArcSwap::from_pointee(RouteTable::default())),
        route_limiters: RouteLimiterSet::new(rl_conn, &Default::default()),
    });
    let app = Router::new()
        .route("/v1/iam/users/me", get(|| async { StatusCode::OK }))
        .layer(axum_mw::from_fn_with_state(state.clone(), auth_middleware))
        .with_state(state);

    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64;

    // #14 Wrong audience -> 401
    let wrong_aud = sign_token(
        TEST_PRIVATE_PEM,
        &json!({
            "iss": "token-service",
            "sub": "u-1",
            "aud": "file-service",
            "tid": 1,
            "scope": "access",
            "jti": "j-wrong-aud",
            "iat": now,
            "exp": now + 600,
        }),
        Duration::from_secs(600),
    )
    .unwrap();
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/v1/iam/users/me")
                .header("Authorization", format!("Bearer {wrong_aud}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);

    // Service JWT -> 401 even if aud matches
    let svc_jwt = sign_token(
        TEST_PRIVATE_PEM,
        &json!({
            "iss": "token-service",
            "sub": "file-service",
            "aud": "coder-micro-services",
            "tid": 1,
            "ct": true,
            "roles": ["service"],
            "purpose": "service",
            "iat": now,
            "exp": now + 600,
        }),
        Duration::from_secs(600),
    )
    .unwrap();
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/v1/iam/users/me")
                .header("Authorization", format!("Bearer {svc_jwt}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);

    // Valid user JWT with aud=coder-micro-services -> 200
    let ok_jwt = sign_token(
        TEST_PRIVATE_PEM,
        &json!({
            "iss": "superpowers-token-service",
            "sub": "u-1",
            "aud": "coder-micro-services",
            "tid": 1,
            "scope": "access",
            "jti": "j-ok",
            "iat": now,
            "exp": now + 600,
        }),
        Duration::from_secs(600),
    )
    .unwrap();
    let resp = app
        .oneshot(
            Request::builder()
                .uri("/v1/iam/users/me")
                .header("Authorization", format!("Bearer {ok_jwt}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
}
