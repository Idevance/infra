//! WP-IAM-SECURITY-01 FIX-C (IAM-P0-5 & IAM-P0-8) Gateway security negative tests.
//!
//! Covers:
//! - Production route `/v1/tokens/revoke` is NOT public
//! - #6 Refresh token calling business API -> 401
//! - #8 Service JWT / Resource token calling gateway user API -> 401
//! - #17 Revoked token calling business API -> 401
//! - #10 Blacklist Redis outage -> 503 fail-closed

use api_gateway::{
    middleware::{auth_middleware, rate_limit::RouteLimiterSet},
    perm_epoch_cache::PermEpochCache,
    routes_loader::load_routes,
    AppState, RouteTable, RouterConfig,
};
use axum::{
    body::Body,
    http::{Request, StatusCode},
    middleware as axum_mw,
    routing::get,
    Router,
};
use idevance_common_cache::{MemoryCache, SharedRedisCache, TokenBlacklistService};
use idevance_common_jwt::{sign_token, JWKSCache};
use serde_json::json;
use std::collections::HashMap;
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc, RwLock,
};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpListener;
use tower::ServiceExt;

const TEST_PRIVATE_PEM: &str =
    include_str!("../../token-service/tests/fixtures/test_token_private.pem");
const TEST_PUBLIC_PEM: &str =
    include_str!("../../token-service/tests/fixtures/test_token_public.pem");

struct FakeRedis {
    url: String,
    fail_get: Arc<AtomicBool>,
}

impl FakeRedis {
    async fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let store: Arc<RwLock<HashMap<String, String>>> = Arc::new(RwLock::new(HashMap::new()));
        let fail_get = Arc::new(AtomicBool::new(false));
        let store_bg = store.clone();
        let fail_bg = fail_get.clone();

        tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let store = store_bg.clone();
                let fail = fail_bg.clone();
                tokio::spawn(async move {
                    let (rd, mut wr) = stream.into_split();
                    let mut reader = BufReader::new(rd);
                    loop {
                        let Ok(args) = read_resp_command(&mut reader).await else {
                            break;
                        };
                        if args.is_empty() {
                            break;
                        }
                        let cmd = args[0].to_ascii_uppercase();
                        let reply = match cmd.as_str() {
                            "PING" => "+PONG\r\n".to_string(),
                            "CLIENT" | "HELLO" => "+OK\r\n".to_string(),
                            "GET" => {
                                if fail.load(Ordering::SeqCst) {
                                    "-ERR simulated redis outage\r\n".to_string()
                                } else if let Some(key) = args.get(1) {
                                    match store.read().unwrap().get(key).cloned() {
                                        Some(v) => format!("${}\r\n{}\r\n", v.len(), v),
                                        None => "$-1\r\n".to_string(),
                                    }
                                } else {
                                    "$-1\r\n".to_string()
                                }
                            }
                            "SET" | "SETEX" | "PSETEX" => {
                                if args.len() >= 3 {
                                    let val = if cmd == "SET" { &args[2] } else { &args[3] };
                                    store.write().unwrap().insert(args[1].clone(), val.clone());
                                }
                                "+OK\r\n".to_string()
                            }
                            _ => "+OK\r\n".to_string(),
                        };
                        if wr.write_all(reply.as_bytes()).await.is_err() {
                            break;
                        }
                    }
                });
            }
        });

        Self {
            url: format!("redis://127.0.0.1:{}", addr.port()),
            fail_get,
        }
    }

    fn set_fail_get(&self, fail: bool) {
        self.fail_get.store(fail, Ordering::SeqCst);
    }
}

async fn read_resp_command<R: tokio::io::AsyncBufRead + Unpin>(
    reader: &mut R,
) -> std::io::Result<Vec<String>> {
    let mut line = String::new();
    let n = reader.read_line(&mut line).await?;
    if n == 0 {
        return Ok(Vec::new());
    }
    let trimmed = line.trim_end_matches(&['\r', '\n'][..]);
    let Some(count_str) = trimmed.strip_prefix('*') else {
        return Ok(trimmed.split_whitespace().map(|s| s.to_string()).collect());
    };
    let count: usize = count_str.parse().unwrap_or(0);
    let mut args = Vec::with_capacity(count);
    for _ in 0..count {
        let mut len_line = String::new();
        reader.read_line(&mut len_line).await?;
        let len: usize = len_line
            .trim_end_matches(&['\r', '\n'][..])
            .strip_prefix('$')
            .and_then(|s| s.parse().ok())
            .unwrap_or(0);
        let mut buf = vec![0u8; len + 2];
        reader.read_exact(&mut buf).await?;
        args.push(String::from_utf8_lossy(&buf[..len]).into_owned());
    }
    Ok(args)
}

fn now_unix_secs() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64
}

async fn build_app(redis_url: &str, use_redis_blacklist: bool) -> (Router, TokenBlacklistService) {
    let client = redis::Client::open(redis_url).expect("redis url");
    let redis_conn = client
        .get_multiplexed_async_connection()
        .await
        .expect("connect fake redis");
    let rl_conn = redis::aio::ConnectionManager::new(client)
        .await
        .expect("rl conn");
    let blacklist = if use_redis_blacklist {
        TokenBlacklistService::new(
            Arc::new(SharedRedisCache::new(redis_conn.clone())),
            "superpowers:",
        )
    } else {
        TokenBlacklistService::new(Arc::new(MemoryCache::new(1024)), "superpowers:")
    };
    let state = Arc::new(AppState {
        jwks_cache: Arc::new(JWKSCache::from_pem(TEST_PUBLIC_PEM).expect("jwks")),
        perm_epoch_cache: PermEpochCache::new(Duration::from_secs(5)),
        redis_conn,
        redis_prefix: "superpowers:".into(),
        blacklist: blacklist.clone(),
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
        .route("/v1/business/orders", get(|| async { StatusCode::OK }))
        .layer(axum_mw::from_fn_with_state(state.clone(), auth_middleware))
        .with_state(state);
    (app, blacklist)
}

async fn call_protected(app: &Router, token: &str) -> StatusCode {
    app.clone()
        .oneshot(
            Request::builder()
                .uri("/v1/business/orders")
                .header("Authorization", format!("Bearer {token}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap()
        .status()
}

#[test]
fn production_tokens_revoke_route_is_not_public() {
    let routes_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("config/routes");
    let table = load_routes(&routes_dir).expect("load gateway routes");
    let revoke = table
        .routes
        .iter()
        .find(|r| r.upstream == "/v1/tokens/revoke")
        .expect("/v1/tokens/revoke route must exist");
    assert!(
        !revoke.public,
        "WP-IAM-SECURITY-01 FIX-C: /v1/tokens/revoke must NOT be public"
    );
}

#[tokio::test]
async fn gateway_rejects_refresh_resource_and_service_tokens_and_enforces_revocation() {
    let fake_redis = FakeRedis::start().await;
    let (app, blacklist) = build_app(&fake_redis.url, false).await;
    let now = now_unix_secs();

    // #6 Refresh token -> 401
    let refresh_tok = sign_token(
        TEST_PRIVATE_PEM,
        &json!({
            "iss": "superpowers-token-service",
            "sub": "u-1",
            "tid": 1,
            "scope": "refresh",
            "jti": "jti-refresh-1",
            "iat": now,
            "exp": now + 3600,
        }),
        Duration::from_secs(3600),
    )
    .unwrap();
    assert_eq!(
        call_protected(&app, &refresh_tok).await,
        StatusCode::UNAUTHORIZED
    );

    // Resource token -> 401
    let resource_tok = sign_token(
        TEST_PRIVATE_PEM,
        &json!({
            "iss": "superpowers-token-service",
            "sub": "resource-service",
            "tid": 1,
            "scope": "resource",
            "jti": "jti-res-1",
            "iat": now,
            "exp": now + 3600,
        }),
        Duration::from_secs(3600),
    )
    .unwrap();
    assert_eq!(
        call_protected(&app, &resource_tok).await,
        StatusCode::UNAUTHORIZED
    );

    // #8 Service JWT -> 401 at gateway user API
    let service_tok = sign_token(
        TEST_PRIVATE_PEM,
        &json!({
            "iss": "token-service",
            "sub": "file-service",
            "aud": "file-service",
            "tid": 1,
            "ct": true,
            "roles": ["service"],
            "purpose": "service",
            "iat": now,
            "exp": now + 3600,
        }),
        Duration::from_secs(3600),
    )
    .unwrap();
    assert_eq!(
        call_protected(&app, &service_tok).await,
        StatusCode::UNAUTHORIZED
    );

    // Valid access token -> 200 before revoke, 401 after revoke (#17)
    let access_jti = "jti-access-revoke-test";
    let access_tok = sign_token(
        TEST_PRIVATE_PEM,
        &json!({
            "iss": "superpowers-token-service",
            "sub": "u-1",
            "tid": 1,
            "scope": "access",
            "jti": access_jti,
            "iat": now,
            "exp": now + 3600,
        }),
        Duration::from_secs(3600),
    )
    .unwrap();
    assert_eq!(call_protected(&app, &access_tok).await, StatusCode::OK);

    blacklist
        .revoke(access_jti, Duration::from_secs(600))
        .await
        .expect("revoke");
    assert_eq!(
        call_protected(&app, &access_tok).await,
        StatusCode::UNAUTHORIZED,
        "revoked access token must be rejected by gateway"
    );
}

#[tokio::test]
async fn gateway_blacklist_outage_fails_closed_with_503() {
    let fake_redis = FakeRedis::start().await;
    let (app, _blacklist) = build_app(&fake_redis.url, true).await;
    let now = now_unix_secs();

    let access_tok = sign_token(
        TEST_PRIVATE_PEM,
        &json!({
            "iss": "superpowers-token-service",
            "sub": "u-1",
            "tid": 1,
            "scope": "access",
            "jti": "jti-outage-1",
            "iat": now,
            "exp": now + 3600,
        }),
        Duration::from_secs(3600),
    )
    .unwrap();

    fake_redis.set_fail_get(true);
    assert_eq!(
        call_protected(&app, &access_tok).await,
        StatusCode::SERVICE_UNAVAILABLE,
        "Redis outage during blacklist check must fail closed (503)"
    );
}
