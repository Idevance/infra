//! WP-IAM-SECURITY-01 FIX-B (IAM-P0-4) end-to-end auth_middleware tests with an
//! in-process fake RESP Redis server (zero external infra).
//!
//! Proves:
//! 1. Distinct non-numeric nanoid user IDs never collide on Key-0 in PermEpochCache:
//!    - Normal user A's cached `None` never bypasses revoked user B's `perm_epoch`.
//!    - Revoked user B's cached `Some(T)` never causes collateral 401 DoS for normal user A.
//! 2. Redis failure during `perm_epoch` lookup fails closed (503 Service Unavailable)
//!    and never writes a poison `None` entry into `PermEpochCache`.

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

/// Minimal in-process RESP2 Redis server supporting PING, CLIENT, GET.
struct FakeRedis {
    url: String,
    store: Arc<RwLock<HashMap<String, String>>>,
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
                                    let val = store.read().unwrap().get(key).cloned();
                                    match val {
                                        Some(v) => format!("${}\r\n{}\r\n", v.len(), v),
                                        None => "$-1\r\n".to_string(),
                                    }
                                } else {
                                    "$-1\r\n".to_string()
                                }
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
            store,
            fail_get,
        }
    }

    fn set(&self, key: &str, val: &str) {
        self.store
            .write()
            .unwrap()
            .insert(key.to_string(), val.to_string());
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
        let len_trimmed = len_line.trim_end_matches(&['\r', '\n'][..]);
        let len: usize = len_trimmed
            .strip_prefix('$')
            .and_then(|s| s.parse().ok())
            .unwrap_or(0);
        let mut buf = vec![0u8; len + 2];
        reader.read_exact(&mut buf).await?;
        args.push(String::from_utf8_lossy(&buf[..len]).into_owned());
    }
    Ok(args)
}

fn sign_jwt(sub: &str, iat: i64) -> String {
    let claims = json!({
        "iss": "superpowers-token-service",
        "sub": sub,
        "tid": 1,
        "jti": uuid::Uuid::new_v4().to_string(),
        "scope": "access",
        "iat": iat,
        "exp": iat + 3600,
    });
    sign_token(TEST_PRIVATE_PEM, &claims, Duration::from_secs(3600)).expect("sign jwt")
}

async fn build_gateway_app(redis_url: &str) -> (Router, Arc<AppState>) {
    let client = redis::Client::open(redis_url).expect("redis url");
    let redis_conn = client
        .get_multiplexed_async_connection()
        .await
        .expect("connect fake redis");
    let rl_conn = redis::aio::ConnectionManager::new(client)
        .await
        .expect("connect rate limiter");
    let state = Arc::new(AppState {
        jwks_cache: Arc::new(JWKSCache::from_pem(TEST_PUBLIC_PEM).expect("jwks")),
        perm_epoch_cache: PermEpochCache::new(Duration::from_secs(30)),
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
        .route("/v1/protected", get(|| async { StatusCode::OK }))
        .layer(axum_mw::from_fn_with_state(state.clone(), auth_middleware))
        .with_state(state.clone());
    (app, state)
}

fn now_unix_secs() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64
}

#[tokio::test]
async fn distinct_nanoid_users_have_zero_key0_collision_in_auth_middleware() {
    let fake_redis = FakeRedis::start().await;
    let now = now_unix_secs();

    let normal_user = "V1StGXR8_Z5jdHi6B-myT";
    let revoked_user = "k9LmNpQrStUvWxYz01234";

    // Only revoked_user has a perm_epoch newer than their token iat.
    fake_redis.set(
        &format!("superpowers:perm_epoch:{revoked_user}"),
        &(now + 10).to_string(),
    );

    let (app, _state) = build_gateway_app(&fake_redis.url).await;

    let normal_tok = sign_jwt(normal_user, now);
    let revoked_tok = sign_jwt(revoked_user, now);

    // 1. Normal user hits gateway first -> caches (normal_user -> None).
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/v1/protected")
                .header("Authorization", format!("Bearer {normal_tok}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);

    // 2. Revoked user immediately sends request -> MUST NOT hit Key-0=None; MUST get 401!
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/v1/protected")
                .header("Authorization", format!("Bearer {revoked_tok}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(
        resp.status(),
        StatusCode::UNAUTHORIZED,
        "revoked nanoid user must NOT bypass perm_epoch via Key-0 collision"
    );

    // 3. Normal user sends request again -> MUST NOT suffer collateral 401 DoS from revoked_user!
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/v1/protected")
                .header("Authorization", format!("Bearer {normal_tok}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(
        resp.status(),
        StatusCode::OK,
        "normal nanoid user must NOT suffer collateral 401 DoS from another user's perm_epoch"
    );
}

#[tokio::test]
async fn perm_epoch_redis_error_fails_closed_and_does_not_negative_cache() {
    let fake_redis = FakeRedis::start().await;
    let now = now_unix_secs();
    let user = "nanoid_fail_closed_user";

    fake_redis.set(
        &format!("superpowers:perm_epoch:{user}"),
        &(now + 10).to_string(),
    );
    fake_redis.set_fail_get(true);

    let (app, state) = build_gateway_app(&fake_redis.url).await;
    let tok = sign_jwt(user, now);

    // During Redis outage, gateway must fail closed with 503 (never 200).
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/v1/protected")
                .header("Authorization", format!("Bearer {tok}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(
        resp.status(),
        StatusCode::SERVICE_UNAVAILABLE,
        "Redis error during perm_epoch lookup must fail closed (503)"
    );
    assert_eq!(
        state.perm_epoch_cache.get(user),
        (None, false),
        "Redis error must NOT write a negative cache entry"
    );

    // Once Redis recovers, the revoked token must immediately get 401.
    fake_redis.set_fail_get(false);
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/v1/protected")
                .header("Authorization", format!("Bearer {tok}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
}
