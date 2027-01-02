//! `POST /notification/internal/notifications` handler 级集成测试：
//! 走**真实** `internal::router`（service-jwt 鉴权中间件 + 64KiB body 上限 + JSON 解析）
//! 与真库（`common::spawn_db_env()`：设了 `TEST_PG_URL` 走 PG，否则走 MySQL）。
//!
//! 覆盖：201 落库（公告 + recipients + deliveries + outbox 同事务）、200 幂等重放、
//! 409 载荷冲突、租户隔离、400 校验、401/403 鉴权、超限/坏 JSON、并发同键只建一次。
//! 断言用的计数 SQL 经 `db_fetch_optional!`（方言无关宏）。

mod common;

use axum::body::Body;
use axum::http::{header, Request, StatusCode};
use axum::Router;
use chrono::Utc;
use idevance_common_db::db_fetch_optional;
use idevance_common_http::{NoopObserver, ResilienceConfig, ResilientClient};
use idevance_common_jwt::{sign_token, JWKSCache, ServiceJwtCache, ServiceJwtConfig};
use idevance_common_ratelimit::RateLimiter;
use idevance_jwt_ctx::TenantScope;
use notification_service::db::Db;
use notification_service::iam_client::IamMemberClient;
use notification_service::internal;
use notification_service::redis_cli::RedisCli;
use notification_service::rest::{self, RestState};
use serde_json::{json, Value};
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};
use tower::ServiceExt;

const TEST_PRIVATE_PEM: &str = include_str!("fixtures/test_private.pem");
const TEST_PUBLIC_PEM: &str =
    include_str!("../../../libs/common-jwt/tests/fixtures/test_public.pem");
const URI: &str = "/notification/internal/notifications";
const TID: i64 = 7;
const OTHER_TID: i64 = 8;

// ── 假 Redis（仅用于构造 RestState 的限流器连接；内部端点不走限流）──────────

async fn spawn_fake_redis() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("redis://{}", listener.local_addr().unwrap());
    tokio::spawn(async move {
        while let Ok((sock, _)) = listener.accept().await {
            tokio::spawn(async move {
                let _ = serve_conn(sock).await;
            });
        }
    });
    url
}

async fn serve_conn(sock: TcpStream) -> std::io::Result<()> {
    sock.set_nodelay(true).ok();
    let (rd, mut wr) = sock.into_split();
    let mut rd = BufReader::new(rd);
    while let Some(args) = read_command(&mut rd).await? {
        let name = args.first().map(String::as_str).unwrap_or("");
        let resp: String = match name {
            "PING" => "+PONG\r\n".into(),
            "GET" => "$-1\r\n".into(),
            "SET" => "+OK\r\n".into(),
            other => format!("-ERR fake redis: unsupported command {other}\r\n"),
        };
        wr.write_all(resp.as_bytes()).await?;
        wr.flush().await?;
    }
    Ok(())
}

async fn read_command<R: AsyncBufRead + Unpin>(r: &mut R) -> std::io::Result<Option<Vec<String>>> {
    let mut line = String::new();
    if r.read_line(&mut line).await? == 0 {
        return Ok(None);
    }
    let Some(n) = line
        .strip_prefix('*')
        .and_then(|s| s.trim().parse::<usize>().ok())
    else {
        return Ok(None);
    };
    let mut args = Vec::with_capacity(n);
    for _ in 0..n {
        let mut hdr = String::new();
        if r.read_line(&mut hdr).await? == 0 {
            return Ok(None);
        }
        let Some(len) = hdr
            .strip_prefix('$')
            .and_then(|s| s.trim().parse::<usize>().ok())
        else {
            return Ok(None);
        };
        let mut buf = vec![0u8; len + 2];
        r.read_exact(&mut buf).await?;
        args.push(String::from_utf8_lossy(&buf[..len]).into_owned());
    }
    Ok(Some(args))
}

// ── 夹具 ─────────────────────────────────────────────────────────────────

async fn make_state(db: Db) -> RestState {
    let redis_url = spawn_fake_redis().await;
    let redis = RedisCli::connect(&redis_url)
        .await
        .expect("connect fake redis");
    let http = Arc::new(ResilientClient::new(
        reqwest::Client::new(),
        ResilienceConfig::default(),
        Arc::new(NoopObserver),
    ));
    let service_jwt = Arc::new(ServiceJwtCache::new(
        ServiceJwtConfig {
            token_service_url: "http://127.0.0.1:9".into(),
            bootstrap_token: "unused-in-handler-tests".into(),
            caller_service_name: "notification-service".into(),
            caller_tenant: 1,
            refresh_skew: Duration::from_secs(60),
            request_timeout: Duration::from_secs(1),
        },
        reqwest::Client::new(),
        String::new(),
    ));
    RestState {
        rate_limiter: RateLimiter::new(redis.conn.clone(), rest::default_limits()),
        iam_client: Arc::new(IamMemberClient::new(
            http,
            "http://127.0.0.1:9".into(),
            service_jwt,
        )),
        jwks: Arc::new(JWKSCache::from_pem(TEST_PUBLIC_PEM).unwrap()),
        db,
    }
}

fn app(state: RestState) -> Router {
    internal::router(state)
}

fn sign(claims: Value) -> String {
    sign_token(TEST_PRIVATE_PEM, &claims, Duration::from_secs(300)).unwrap()
}

fn service_token(sub: &str, tid: i64) -> String {
    sign(json!({
        "iss": "token-service",
        "sub": sub,
        "aud": "notification-service",
        "tid": tid,
        "roles": ["service"],
        "purpose": "service",
    }))
}

fn user_token(sub: &str, tid: i64) -> String {
    sign(json!({
        "iss": "token-service",
        "sub": sub,
        "aud": "coder-micro-services",
        "tid": tid,
        "scope": "access",
        "roles": ["admin"],
        "permissions": ["ntf:announcement:create"],
    }))
}

fn payload(dedupe_key: &str) -> Value {
    json!({
        "dedupe_key": dedupe_key,
        "title": "任务执行完成",
        "body": "项目 alpha 的 Run r-1 已完成。",
        "recipients": [
            {"user_id": "u-alice"},
            {"user_id": "u-bob"},
            {"user_id": "u-alice"},
        ],
        "created_by": "pm-api",
    })
}

async fn post_raw(app: &Router, token: Option<&str>, body: String) -> (StatusCode, Value) {
    let mut builder = Request::builder()
        .method("POST")
        .uri(URI)
        .header(header::CONTENT_TYPE, "application/json");
    if let Some(t) = token {
        builder = builder.header(header::AUTHORIZATION, format!("Bearer {t}"));
    }
    let req = builder.body(Body::from(body)).unwrap();
    let resp = app.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    let bytes = axum::body::to_bytes(resp.into_body(), 1024 * 1024)
        .await
        .unwrap();
    let body = if bytes.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&bytes).expect("handler responds with JSON")
    };
    (status, body)
}

async fn post(app: &Router, token: Option<&str>, body: &Value) -> (StatusCode, Value) {
    post_raw(app, token, body.to_string()).await
}

fn assert_error(status: StatusCode, body: &Value, expected_status: StatusCode, code: &str) {
    assert_eq!(status, expected_status, "body={body}");
    assert_eq!(
        body["error"]["code"], code,
        "expected stable error code {code}, body={body}"
    );
    assert!(
        body["error"]["message"]
            .as_str()
            .is_some_and(|m| !m.is_empty()),
        "error.message must be non-empty, body={body}"
    );
}

async fn count(db: &Db, sql: &str) -> i64 {
    let (n,): (i64,) = db_fetch_optional!(&db.pool, (i64,), sql)
        .expect("count query")
        .expect("COUNT returns one row");
    n
}

async fn announcement_count(db: &Db) -> i64 {
    count(db, "SELECT COUNT(*) FROM ntf_announcements").await
}

async fn outbox_count(db: &Db) -> i64 {
    count(
        db,
        "SELECT COUNT(*) FROM ntf_outbox_events WHERE event_type = 'notification.announcement.published'",
    )
    .await
}

async fn delivery_count(db: &Db) -> i64 {
    count(db, "SELECT COUNT(*) FROM ntf_announcement_deliveries").await
}

async fn recipient_scope_count(db: &Db) -> i64 {
    count(db, "SELECT COUNT(*) FROM ntf_announcement_recipients").await
}

// ── 用例 ─────────────────────────────────────────────────────────────────

#[tokio::test]
async fn create_persists_announcement_deliveries_and_outbox() {
    let h = common::spawn_db_env().await;
    let db = h.db;
    let app = app(make_state(db.clone()).await);
    let token = service_token("pm-api", TID);

    let (status, body) = post(&app, Some(&token), &payload("pm:notification:create-1")).await;
    assert_eq!(status, StatusCode::CREATED, "body={body}");
    assert_eq!(body["created"], true);
    assert_eq!(body["status"], "published");
    assert_eq!(body["dedupe_key"], "pm:notification:create-1");
    assert_eq!(body["recipient_count"], 2, "duplicate recipients collapse");
    let id = body["id"].as_i64().expect("id");
    assert!(id > 0);
    assert!(body["published_at"].as_str().is_some_and(|s| !s.is_empty()));

    assert_eq!(announcement_count(&db).await, 1);
    assert_eq!(outbox_count(&db).await, 1, "outbox event in same tx");
    assert_eq!(recipient_scope_count(&db).await, 2);
    assert_eq!(delivery_count(&db).await, 2, "deliveries deduped");

    // Stored announcement matches request (tenant from token, created_by attribution).
    let ann = db
        .get_in_tenant(id, &TenantScope::Single(TID))
        .await
        .unwrap()
        .expect("announcement persisted in token tenant");
    assert_eq!(ann.title, "任务执行完成");
    assert_eq!(ann.created_by, "pm-api");
    assert_eq!(ann.status, notification_service::models::Status::Published);

    // User-facing read paths see the delivered announcement.
    let (items, total) = db
        .list_for_user("u-alice", TID, None, true, 1, 20)
        .await
        .unwrap();
    assert_eq!(total, 1);
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].title, "任务执行完成");
    assert_eq!(db.unread_count_db("u-alice", TID).await.unwrap(), 1);
    assert_eq!(db.unread_count_db("u-bob", TID).await.unwrap(), 1);
    assert_eq!(db.unread_count_db("u-alice", OTHER_TID).await.unwrap(), 0);
}

#[tokio::test]
async fn default_created_by_is_system() {
    let h = common::spawn_db_env().await;
    let db = h.db;
    let app = app(make_state(db.clone()).await);
    let token = service_token("pm-api", TID);

    let mut p = payload("pm:notification:default-created-by");
    p.as_object_mut().unwrap().remove("created_by");
    let (status, body) = post(&app, Some(&token), &p).await;
    assert_eq!(status, StatusCode::CREATED, "body={body}");
    let id = body["id"].as_i64().unwrap();
    let ann = db
        .get_in_tenant(id, &TenantScope::Single(TID))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(ann.created_by, "system");
}

#[tokio::test]
async fn duplicate_delivery_is_idempotent() {
    let h = common::spawn_db_env().await;
    let db = h.db;
    let app = app(make_state(db.clone()).await);
    let token = service_token("pm-api", TID);
    let p = payload("pm:notification:dup-1");

    let (s1, b1) = post(&app, Some(&token), &p).await;
    assert_eq!(s1, StatusCode::CREATED, "body={b1}");
    let (s2, b2) = post(&app, Some(&token), &p).await;
    assert_eq!(s2, StatusCode::OK, "replay body={b2}");
    assert_eq!(b2["created"], false);
    assert_eq!(b2["id"], b1["id"]);
    assert_eq!(b2["recipient_count"], 2);
    assert_eq!(b2["published_at"], b1["published_at"]);
    assert_eq!(b2["dedupe_key"], "pm:notification:dup-1");

    assert_eq!(announcement_count(&db).await, 1, "no second announcement");
    assert_eq!(outbox_count(&db).await, 1, "no second outbox event");
    assert_eq!(delivery_count(&db).await, 2);
}

#[tokio::test]
async fn same_dedupe_key_different_payload_conflicts() {
    let h = common::spawn_db_env().await;
    let db = h.db;
    let app = app(make_state(db.clone()).await);
    let token = service_token("pm-api", TID);

    let (s1, b1) = post(&app, Some(&token), &payload("pm:notification:conflict-1")).await;
    assert_eq!(s1, StatusCode::CREATED, "body={b1}");

    let mut changed_title = payload("pm:notification:conflict-1");
    changed_title["title"] = json!("另一个标题");
    let (s2, b2) = post(&app, Some(&token), &changed_title).await;
    assert_error(s2, &b2, StatusCode::CONFLICT, "DEDUPE_CONFLICT");

    let mut changed_recipients = payload("pm:notification:conflict-1");
    changed_recipients["recipients"] = json!([{"user_id": "u-carol"}]);
    let (s3, b3) = post(&app, Some(&token), &changed_recipients).await;
    assert_error(s3, &b3, StatusCode::CONFLICT, "DEDUPE_CONFLICT");

    assert_eq!(announcement_count(&db).await, 1);
    assert_eq!(outbox_count(&db).await, 1);
}

#[tokio::test]
async fn dedupe_key_is_tenant_scoped() {
    let h = common::spawn_db_env().await;
    let db = h.db;
    let app = app(make_state(db.clone()).await);
    let p = payload("pm:notification:tenant-scope");

    let (s1, b1) = post(&app, Some(&service_token("pm-api", TID)), &p).await;
    assert_eq!(s1, StatusCode::CREATED, "body={b1}");
    let (s2, b2) = post(&app, Some(&service_token("pm-api", OTHER_TID)), &p).await;
    assert_eq!(
        s2,
        StatusCode::CREATED,
        "same dedupe_key in another tenant is independent, body={b2}"
    );
    assert_ne!(b1["id"], b2["id"]);
    assert_eq!(announcement_count(&db).await, 2);
    // Tenant isolation on read paths.
    assert_eq!(db.unread_count_db("u-alice", TID).await.unwrap(), 1);
    assert_eq!(db.unread_count_db("u-alice", OTHER_TID).await.unwrap(), 1);
}

#[tokio::test]
async fn validation_errors_return_400_invalid_argument_without_side_effects() {
    let h = common::spawn_db_env().await;
    let db = h.db;
    let app = app(make_state(db.clone()).await);
    let token = service_token("pm-api", TID);

    let mut cases: Vec<(&str, Value)> = Vec::new();
    let mut p = payload("k");
    p["title"] = json!("");
    cases.push(("empty title", p));
    let mut p = payload("k");
    p["title"] = json!("   ");
    cases.push(("blank title", p));
    let mut p = payload("k");
    p["title"] = json!("x".repeat(201));
    cases.push(("title too long", p));
    let mut p = payload("k");
    p["body"] = json!("");
    cases.push(("empty body", p));
    let mut p = payload("k");
    p["body"] = json!("x".repeat(4001));
    cases.push(("body too long", p));
    let mut p = payload("k");
    p["recipients"] = json!([]);
    cases.push(("no recipients", p));
    let many: Vec<Value> = (0..501)
        .map(|i| json!({"user_id": format!("u{i}")}))
        .collect();
    let mut p = payload("k");
    p["recipients"] = json!(many);
    cases.push(("too many recipients", p));
    let mut p = payload("k");
    p["recipients"] = json!([{"user_id": ""}]);
    cases.push(("empty user_id", p));
    let mut p = payload("k");
    p["recipients"] = json!([{"user_id": "u".repeat(33)}]);
    cases.push(("user_id too long", p));
    let mut p = payload("k");
    p["dedupe_key"] = json!("");
    cases.push(("empty dedupe_key", p));
    let mut p = payload("k");
    p["dedupe_key"] = json!("k".repeat(201));
    cases.push(("dedupe_key too long", p));
    let mut p = payload("k");
    p["created_by"] = json!("");
    cases.push(("empty created_by", p));
    let mut p = payload("k");
    p["created_by"] = json!("c".repeat(33));
    cases.push(("created_by too long", p));
    let future = (Utc::now() + chrono::Duration::hours(1)).to_rfc3339();
    let mut p = payload("k");
    p["publish_at"] = json!(future);
    cases.push(("future publish_at", p));
    let past = (Utc::now() - chrono::Duration::seconds(60)).to_rfc3339();
    let mut p = payload("k");
    p["expire_at"] = json!(past);
    cases.push(("expire_at in past", p));

    for (name, body) in cases {
        let (status, resp) = post(&app, Some(&token), &body).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "case={name} resp={resp}");
        assert_eq!(
            resp["error"]["code"], "INVALID_ARGUMENT",
            "case={name} resp={resp}"
        );
    }
    assert_eq!(
        announcement_count(&db).await,
        0,
        "invalid requests have no side effects"
    );
    assert_eq!(outbox_count(&db).await, 0);
}

#[tokio::test]
async fn auth_failures_are_rejected_before_body_processing() {
    let h = common::spawn_db_env().await;
    let db = h.db;
    let app = app(make_state(db.clone()).await);
    let body = payload("pm:notification:auth-1");

    // 1. Missing token → 401 UNAUTHENTICATED.
    let (s, b) = post(&app, None, &body).await;
    assert_error(s, &b, StatusCode::UNAUTHORIZED, "UNAUTHENTICATED");

    // Missing token + malformed body still 401 (auth runs before JSON parsing).
    let (s, b) = post_raw(&app, None, "{not-json".to_string()).await;
    assert_error(s, &b, StatusCode::UNAUTHORIZED, "UNAUTHENTICATED");

    // 2. Garbage token → 401.
    let (s, b) = post(&app, Some("not.a.jwt"), &body).await;
    assert_error(s, &b, StatusCode::UNAUTHORIZED, "UNAUTHENTICATED");

    // 3. Regular user access token (aud=coder-micro-services) → 401 (aud mismatch).
    let user = user_token("u-admin", TID);
    let (s, b) = post(&app, Some(&user), &body).await;
    assert_error(s, &b, StatusCode::UNAUTHORIZED, "UNAUTHENTICATED");

    // 4. Valid aud but not a service principal (no purpose/roles=service) → 403.
    let not_service = sign(json!({
        "sub": "pm-api", "aud": "notification-service", "tid": TID, "roles": ["admin"],
    }));
    let (s, b) = post(&app, Some(&not_service), &body).await;
    assert_error(s, &b, StatusCode::FORBIDDEN, "FORBIDDEN");

    // 5. purpose=service but roles lacks "service" → 403.
    let missing_role = sign(json!({
        "sub": "pm-api", "aud": "notification-service", "tid": TID,
        "roles": ["admin"], "purpose": "service",
    }));
    let (s, b) = post(&app, Some(&missing_role), &body).await;
    assert_error(s, &b, StatusCode::FORBIDDEN, "FORBIDDEN");

    // 6. Cross-tenant service token (ct=true) → 403.
    let cross_tenant = sign(json!({
        "sub": "pm-api", "aud": "notification-service", "tid": TID,
        "roles": ["service"], "purpose": "service", "ct": true,
    }));
    let (s, b) = post(&app, Some(&cross_tenant), &body).await;
    assert_error(s, &b, StatusCode::FORBIDDEN, "FORBIDDEN");

    // 7. tid=0 service token → 403.
    let zero_tid = service_token("pm-api", 0);
    let (s, b) = post(&app, Some(&zero_tid), &body).await;
    assert_error(s, &b, StatusCode::FORBIDDEN, "FORBIDDEN");

    // 8. Token for a different audience → 401.
    let wrong_aud = sign(json!({
        "sub": "pm-api", "aud": "file-service", "tid": TID,
        "roles": ["service"], "purpose": "service",
    }));
    let (s, b) = post(&app, Some(&wrong_aud), &body).await;
    assert_error(s, &b, StatusCode::UNAUTHORIZED, "UNAUTHENTICATED");

    assert_eq!(
        announcement_count(&db).await,
        0,
        "rejected requests create nothing"
    );
}

#[tokio::test]
async fn malformed_json_and_oversized_body_return_400_invalid_argument() {
    let h = common::spawn_db_env().await;
    let db = h.db;
    let app = app(make_state(db.clone()).await);
    let token = service_token("pm-api", TID);

    let (s, b) = post_raw(&app, Some(&token), "{not-json".to_string()).await;
    assert_error(s, &b, StatusCode::BAD_REQUEST, "INVALID_ARGUMENT");

    // Missing required field → 400 INVALID_ARGUMENT.
    let (s, b) = post(
        &app,
        Some(&token),
        &json!({"dedupe_key": "k", "title": "t"}),
    )
    .await;
    assert_error(s, &b, StatusCode::BAD_REQUEST, "INVALID_ARGUMENT");

    // > 64 KiB body → 400 INVALID_ARGUMENT (payload too large).
    let huge = format!(
        r#"{{"dedupe_key":"k","title":"t","body":"b","recipients":[{{"user_id":"u1"}}],"pad":"{}"}}"#,
        "x".repeat(70 * 1024)
    );
    let (s, b) = post_raw(&app, Some(&token), huge).await;
    assert_error(s, &b, StatusCode::BAD_REQUEST, "INVALID_ARGUMENT");
    assert!(
        b["error"]["message"]
            .as_str()
            .is_some_and(|m| m.contains("too large")),
        "expected too-large message, body={b}"
    );

    assert_eq!(announcement_count(&db).await, 0);
}

#[tokio::test]
async fn body_tenant_id_is_ignored_and_token_tenant_is_authoritative() {
    let h = common::spawn_db_env().await;
    let db = h.db;
    let app = app(make_state(db.clone()).await);
    let token = service_token("pm-api", TID);

    let mut p = payload("pm:notification:tenant-override");
    p["tenant_id"] = json!(999);
    let (s, b) = post(&app, Some(&token), &p).await;
    assert_eq!(s, StatusCode::CREATED, "body={b}");
    assert_eq!(announcement_count(&db).await, 1);
    assert_eq!(db.unread_count_db("u-alice", 999).await.unwrap(), 0);
    assert_eq!(db.unread_count_db("u-alice", TID).await.unwrap(), 1);
}

#[tokio::test]
async fn concurrent_same_dedupe_key_creates_exactly_once() {
    let h = common::spawn_db_env().await;
    let db = h.db;
    let app = app(make_state(db.clone()).await);
    let token = service_token("pm-api", TID);
    let p = payload("pm:notification:concurrent-1");

    let (r1, r2) = tokio::join!(post(&app, Some(&token), &p), post(&app, Some(&token), &p));
    let mut statuses = [r1.0, r2.0];
    statuses.sort_by_key(|s| s.as_u16());
    assert_eq!(
        statuses,
        [StatusCode::OK, StatusCode::CREATED],
        "exactly one create + one idempotent replay: r1={r1:?} r2={r2:?}"
    );
    assert_eq!(
        r1.1["id"], r2.1["id"],
        "both callers see the same announcement id"
    );
    let created_flags = [
        r1.1["created"].as_bool().unwrap(),
        r2.1["created"].as_bool().unwrap(),
    ];
    assert_eq!(created_flags.iter().filter(|c| **c).count(), 1);

    assert_eq!(announcement_count(&db).await, 1);
    assert_eq!(outbox_count(&db).await, 1);
    assert_eq!(delivery_count(&db).await, 2);
}
