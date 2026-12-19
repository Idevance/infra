//! handler 级测试：走**真实** `rest::router` + `Principal` 验签 + 真库，
//! 覆盖 FIX-01（发布权限码）、FIX-02 / FIX-03（已读三态与过期 → 404）、
//! FIX2-02（未读数以 DB 为权威来源，Redis 的值/故障均不影响结果）。
//!
//! 库由 `common::spawn_db_env()` 选方言：设了 `TEST_PG_URL` 走 PG，否则走 MySQL。
//! 造数全程走生产 API，文件内没有方言 SQL。
//!
//! CI 覆盖（FIX2-01 起）：`dialect-matrix.yml` 的 MySQL job（`test-services`）
//! 与 PG job（`test-services-postgres (rest)`）都编译并运行本包，PG job 设
//! `TEST_PG_URL`（本文件走 PG），MySQL job 只设 `TEST_MYSQL_HOST/PORT`
//! （本文件走 MySQL）—— 两个 job 各用本方言把同一批用例跑一遍。
//!
//! Redis 用本地 **RESP2 假服务器**（[`FakeRedis`]）：未读数不再使用 Redis 后，
//! 它仍作为限流器的连接端点存在（限流对 Redis 错误 fail-open），同时被
//! stale/failing 用例用来证明 Redis 的任何值或故障都不影响未读数结果。
//! 假服务器对不认识的命令一律回错误；无需改动生产代码结构，
//! 也不依赖真实 Redis / testcontainers。

mod common;

use axum::body::Body;
use axum::http::{header, Request, StatusCode};
use axum::Router;
use idevance_common_http::{NoopObserver, ResilienceConfig, ResilientClient};
use idevance_common_jwt::{sign_token, JWKSCache, ServiceJwtCache, ServiceJwtConfig};
use idevance_common_ratelimit::RateLimiter;
use notification_service::db::Db;
use notification_service::iam_client::IamMemberClient;
use notification_service::models::{CreateAnnouncement, ScopeInput, ScopeType};
use notification_service::redis_cli::RedisCli;
use notification_service::rest::{self, RestState};
use serde_json::{json, Value};
use std::collections::HashSet;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};
use tower::ServiceExt;

// 与 `libs/common-jwt/tests/fixtures/test_private.pem` 是同一把私钥，
// 因此用其配套公钥做验签（`libs/jwt-ctx` 的测试同样跨 crate 引用该夹具）。
const TEST_PRIVATE_PEM: &str = include_str!("fixtures/test_private.pem");
const TEST_PUBLIC_PEM: &str =
    include_str!("../../../libs/common-jwt/tests/fixtures/test_public.pem");

const TENANT_A: i64 = 7;
const TENANT_B: i64 = 8;
const PUBLISH_PERM: &str = idevance_authz::perms::perms::NTF_ANNOUNCEMENT_PUBLISH;

// ── 假 Redis（RESP2 子集）─────────────────────────────────────────────────

/// `get = None` 注入读故障；`set_ok = false` 注入回填故障。
#[derive(Clone, Copy)]
struct RedisMode {
    get: Option<i64>,
    set_ok: bool,
}

struct FakeRedis {
    url: String,
    /// 收到的每条命令（参数列表），用于断言回填是否发生。
    log: Arc<Mutex<Vec<Vec<String>>>>,
}

impl FakeRedis {
    async fn start(mode: RedisMode) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("redis://{}", listener.local_addr().unwrap());
        let log = Arc::new(Mutex::new(Vec::new()));
        let server_log = log.clone();
        tokio::spawn(async move {
            // ConnectionManager 断线会重连，这里持续 accept。
            while let Ok((sock, _)) = listener.accept().await {
                let log = server_log.clone();
                tokio::spawn(async move {
                    let _ = serve_conn(sock, mode, log).await;
                });
            }
        });
        Self { url, log }
    }

    fn commands(&self) -> Vec<Vec<String>> {
        self.log.lock().unwrap().clone()
    }

    /// 名为 `name` 的命令的参数列表。
    fn commands_named(&self, name: &str) -> Vec<Vec<String>> {
        self.commands()
            .into_iter()
            .filter(|c| c.first().is_some_and(|s| s == name))
            .collect()
    }
}

async fn serve_conn(
    sock: TcpStream,
    mode: RedisMode,
    log: Arc<Mutex<Vec<Vec<String>>>>,
) -> std::io::Result<()> {
    sock.set_nodelay(true).ok();
    let (rd, mut wr) = sock.into_split();
    let mut rd = BufReader::new(rd);
    while let Some(args) = read_command(&mut rd).await? {
        log.lock().unwrap().push(args.clone());
        let name = args.first().map(String::as_str).unwrap_or("");
        let resp: String = match name {
            "GET" => match mode.get {
                Some(v) => format!(":{v}\r\n"),
                None => "-ERR forced GET failure\r\n".into(),
            },
            "SET" => {
                if mode.set_ok {
                    "+OK\r\n".into()
                } else {
                    "-ERR forced SET failure\r\n".into()
                }
            }
            "DECR" => ":0\r\n".into(),
            other => format!("-ERR fake redis: unsupported command {other}\r\n"),
        };
        wr.write_all(resp.as_bytes()).await?;
        wr.flush().await?;
    }
    Ok(())
}

/// 读取一条 RESP2 数组命令（`*N` + N 个 `$len` bulk string）。
async fn read_command<R: AsyncBufRead + Unpin>(r: &mut R) -> std::io::Result<Option<Vec<String>>> {
    let mut line = String::new();
    if r.read_line(&mut line).await? == 0 {
        return Ok(None); // 对端关闭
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
        let mut buf = vec![0u8; len + 2]; // payload + CRLF
        r.read_exact(&mut buf).await?;
        args.push(String::from_utf8_lossy(&buf[..len]).into_owned());
    }
    Ok(Some(args))
}

// ── 夹具 ─────────────────────────────────────────────────────────────────

/// `redis_url` 只用于**限流器**的连接（限流对 Redis 错误 fail-open，假服务器
/// 对 `EVALSHA` 回错也不影响被测路径）。未读数不再经过 Redis：
/// `unread_count` 直接查库（FIX2-02），下面的 stale/failing-Redis 用例正是
/// 用来证明 Redis 的任何值/故障都不影响接口结果。
async fn make_state(db: Db, redis_url: &str) -> RestState {
    let redis = RedisCli::connect(redis_url)
        .await
        .expect("connect fake redis");
    let http = Arc::new(ResilientClient::new(
        reqwest::Client::new(),
        ResilienceConfig::default(),
        Arc::new(NoopObserver),
    ));
    // 本文件的 handler 都不触达 IAM；给一个永不监听的地址即可。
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
    Router::new().nest("/notification", rest::router(state))
}

/// 签发一枚走真实 RS256 验签路径的用户 JWT。
fn token(sub: &str, tid: i64, roles: &[&str], permissions: &[&str]) -> String {
    sign_token(
        TEST_PRIVATE_PEM,
        &json!({ "sub": sub, "tid": tid, "roles": roles, "permissions": permissions }),
        Duration::from_secs(300),
    )
    .unwrap()
}

async fn call(app: &Router, method: &str, uri: &str, token: &str) -> (StatusCode, Value) {
    let req = Request::builder()
        .method(method)
        .uri(uri)
        .header(header::AUTHORIZATION, format!("Bearer {token}"))
        .body(Body::empty())
        .unwrap();
    let resp = app.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    let bytes = axum::body::to_bytes(resp.into_body(), 64 * 1024)
        .await
        .unwrap();
    let body = if bytes.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&bytes).expect("handler responds with JSON")
    };
    (status, body)
}

fn announcement(
    user: &str,
    publish_at: chrono::DateTime<chrono::Utc>,
    expire_at: Option<chrono::DateTime<chrono::Utc>>,
) -> CreateAnnouncement {
    CreateAnnouncement {
        title: "handler fixture".into(),
        body: "b".into(),
        publish_at,
        expire_at,
        pinned: false,
        popover: false,
        recipients: vec![ScopeInput {
            scope_type: ScopeType::User,
            scope_id: user.into(),
        }],
    }
}

/// 造一条**已发布**的公告（`expired` = 已过期 / 永不过期），并投递给 `user`。
async fn delivered(db: &Db, tenant: i64, user: &str, expired: bool) -> i64 {
    let now = chrono::Utc::now();
    let id = db
        .create_announcement(
            &announcement(
                user,
                now - chrono::Duration::days(2),
                expired.then(|| now - chrono::Duration::days(1)),
            ),
            tenant,
            "boss".into(),
        )
        .await
        .unwrap();
    deliver_to(db, id, user).await;
    id
}

async fn deliver_to(db: &Db, ann_id: i64, user: &str) {
    let mut users = HashSet::new();
    users.insert(user.to_string());
    db.insert_deliveries(ann_id, &users).await.unwrap();
}

fn read_uri(ann_id: i64) -> String {
    format!("/notification/announcements/{ann_id}/read")
}

// ── FIX-02 / FIX-03：read_one 三态与过期 ─────────────────────────────────

#[tokio::test]
async fn read_one_first_time_returns_changed_true() {
    let h = common::spawn_db_env().await;
    let redis = FakeRedis::start(RedisMode {
        get: None,
        set_ok: true,
    })
    .await;
    let app = app(make_state(h.db.clone(), &redis.url).await);
    let ann = delivered(&h.db, TENANT_A, "a1", false).await;

    let (status, body) = call(
        &app,
        "POST",
        &read_uri(ann),
        &token("a1", TENANT_A, &[], &[]),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body, json!({ "ok": true, "changed": true }));
}

#[tokio::test]
async fn read_one_repeat_is_idempotent_and_returns_changed_false() {
    let h = common::spawn_db_env().await;
    let redis = FakeRedis::start(RedisMode {
        get: None,
        set_ok: true,
    })
    .await;
    let app = app(make_state(h.db.clone(), &redis.url).await);
    let ann = delivered(&h.db, TENANT_A, "a1", false).await;
    let tok = token("a1", TENANT_A, &[], &[]);

    let (first_status, first) = call(&app, "POST", &read_uri(ann), &tok).await;
    assert_eq!(first_status, StatusCode::OK, "{first}");
    assert_eq!(first["changed"], true, "首次已读 changed=true");

    let (second_status, second) = call(&app, "POST", &read_uri(ann), &tok).await;
    assert_eq!(
        second_status,
        StatusCode::OK,
        "重复已读必须仍为 200，不得误判 404：{second}"
    );
    assert_eq!(second, json!({ "ok": true, "changed": false }));
}

#[tokio::test]
async fn read_one_undelivered_returns_404() {
    let h = common::spawn_db_env().await;
    let redis = FakeRedis::start(RedisMode {
        get: None,
        set_ok: true,
    })
    .await;
    let app = app(make_state(h.db.clone(), &redis.url).await);
    let ann = delivered(&h.db, TENANT_A, "a1", false).await;

    // 同租户、但公告未投递给 stranger
    let (status, body) = call(
        &app,
        "POST",
        &read_uri(ann),
        &token("stranger", TENANT_A, &[], &[]),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
}

#[tokio::test]
async fn read_one_cross_tenant_returns_404() {
    let h = common::spawn_db_env().await;
    let redis = FakeRedis::start(RedisMode {
        get: None,
        set_ok: true,
    })
    .await;
    let app = app(make_state(h.db.clone(), &redis.url).await);
    let ann = delivered(&h.db, TENANT_A, "a1", false).await;

    // 即便投递表里有 (公告, a1) 这一行，租户 B 的同名用户也不得访问
    let (status, body) = call(
        &app,
        "POST",
        &read_uri(ann),
        &token("a1", TENANT_B, &[], &[]),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
}

#[tokio::test]
async fn read_one_missing_announcement_returns_404() {
    let h = common::spawn_db_env().await;
    let redis = FakeRedis::start(RedisMode {
        get: None,
        set_ok: true,
    })
    .await;
    let app = app(make_state(h.db.clone(), &redis.url).await);

    let (status, body) = call(
        &app,
        "POST",
        &read_uri(999_999),
        &token("a1", TENANT_A, &[], &[]),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
}

#[tokio::test]
async fn read_one_expired_returns_404_and_writes_no_read_row() {
    let h = common::spawn_db_env().await;
    let redis = FakeRedis::start(RedisMode {
        get: None,
        set_ok: true,
    })
    .await;
    let app = app(make_state(h.db.clone(), &redis.url).await);
    let ann = delivered(&h.db, TENANT_A, "a1", true).await;

    let (status, body) = call(
        &app,
        "POST",
        &read_uri(ann),
        &token("a1", TENANT_A, &[], &[]),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::NOT_FOUND,
        "过期公告对用户统一表现为不可访问：{body}"
    );
    // 事实层面：过期公告不能新增已读记录（用可访问公告对照，排除"恒为 0"的假通过）
    assert_eq!(
        h.db.mark_delivered_read(ann, "a1", TENANT_A).await.unwrap(),
        notification_service::db::ReadOutcome::Inaccessible
    );
    let readable = delivered(&h.db, TENANT_A, "a1", false).await;
    assert_eq!(
        h.db.mark_delivered_read(readable, "a1", TENANT_A)
            .await
            .unwrap(),
        notification_service::db::ReadOutcome::NewlyRead,
        "同一用户对未过期公告可正常标记，证明上面的 Inaccessible 确由过期导致"
    );
}

// ── FIX-01：发布接口统一走权限码 ─────────────────────────────────────────

/// 造一条 scheduled 公告（publish_at 在未来），recipients 为 user scope `u`。
async fn scheduled(db: &Db, tenant: i64, user: &str) -> i64 {
    db.create_announcement(
        &announcement(user, chrono::Utc::now() + chrono::Duration::days(1), None),
        tenant,
        "boss".into(),
    )
    .await
    .unwrap()
}

fn publish_uri(ann_id: i64) -> String {
    format!("/notification/announcements/{ann_id}/publish")
}

#[test]
fn publish_permission_code_exists_in_generated_contract() {
    // 权限码三处一致性：生成常量 ↔ 字面值 ↔ 字典校验（contracts/permissions.yaml 经 contracts-gen 产出）。
    assert_eq!(PUBLISH_PERM, "NTF_ANNOUNCEMENT_PUBLISH");
    assert!(idevance_authz::perms::is_valid(PUBLISH_PERM));
}

#[tokio::test]
async fn publish_allowed_by_permission_code_without_admin_role() {
    let h = common::spawn_db_env().await;
    let redis = FakeRedis::start(RedisMode {
        get: None,
        set_ok: true,
    })
    .await;
    let app = app(make_state(h.db.clone(), &redis.url).await);
    let ann = scheduled(&h.db, TENANT_A, "a1").await;

    let tok = token("ops", TENANT_A, &[], &[PUBLISH_PERM]);
    let (status, body) = call(&app, "POST", &publish_uri(ann), &tok).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["status"], "published");
    assert_eq!(body["user_count"], 1, "user scope 直接解析为 a1");
}

#[tokio::test]
async fn publish_forbidden_without_permission_code_or_manage_role() {
    let h = common::spawn_db_env().await;
    let redis = FakeRedis::start(RedisMode {
        get: None,
        set_ok: true,
    })
    .await;
    let app = app(make_state(h.db.clone(), &redis.url).await);
    let ann = scheduled(&h.db, TENANT_A, "a1").await;

    // 普通用户：无角色、无权限
    let tok = token("member", TENANT_A, &["member"], &[]);
    let (status, body) = call(&app, "POST", &publish_uri(ann), &tok).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert_eq!(body, json!({ "error": "forbidden" }));

    // 权限码精确匹配：只有创建权限、没有发布权限同样 403
    let tok = token(
        "author",
        TENANT_A,
        &[],
        &[idevance_authz::perms::perms::NTF_ANNOUNCEMENT_CREATE],
    );
    let (status, body) = call(&app, "POST", &publish_uri(ann), &tok).await;
    assert_eq!(
        status,
        StatusCode::FORBIDDEN,
        "其它公告权限码不得隐含发布：{body}"
    );

    // 状态未被改动（403 发生在任何写入之前）
    let got =
        h.db.get_in_tenant(ann, &idevance_jwt_ctx::TenantScope::Single(TENANT_A))
            .await
            .unwrap()
            .unwrap();
    assert_eq!(got.status, notification_service::models::Status::Scheduled);
}

/// 现状记录（非缺陷）：内置管理角色是**有意的存量兼容通道** ——
/// `can_manage(perm) = has_permission(perm) || is_admin()`。`iam_permissions` 的 seed
/// 尚未覆盖全部权限码，存量 tenant_admin JWT 的 permissions 可能不含新码，因此角色
/// 仍可放行。待 IAM 权限码 seed 收敛后移除该回退，届时本用例应改为断言 403。
#[tokio::test]
async fn publish_legacy_admin_role_still_allowed_via_compatibility_path() {
    let h = common::spawn_db_env().await;
    let redis = FakeRedis::start(RedisMode {
        get: None,
        set_ok: true,
    })
    .await;
    let app = app(make_state(h.db.clone(), &redis.url).await);
    let ann = scheduled(&h.db, TENANT_A, "a1").await;

    let tok = token("admin", TENANT_A, &["tenant_admin"], &[]);
    let (status, body) = call(&app, "POST", &publish_uri(ann), &tok).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["status"], "published");
}

// ── FIX2-02：未读数以数据库为权威来源（不经 Redis）────────────────────────
//
// 旧实现是"Redis 缓存 + 读失败回退 DB"，但公告发布投递从不更新缓存，
// Redis 正常时可能返回陈旧的小数字。现改为 unread_count 直接查库，
// 这里用假 Redis 证明：无论 Redis 返回什么值或报什么错，接口结果都等于
// DB 真值。真实宕机场景（redis-rs 重连重试后才报错）不在此覆盖——
// handler 已无任何 Redis 未读代码路径，可用 grep 复核。

/// 造 2 条投递给 `u1` 的未读公告，并确认 DB 真值为 2。
async fn seed_two_unread(db: &Db) {
    delivered(db, TENANT_A, "u1", false).await;
    delivered(db, TENANT_A, "u1", false).await;
    assert_eq!(db.unread_count_db("u1", TENANT_A).await.unwrap(), 2);
}

/// 场景 2：DB 没有任何未读 → 0。
#[tokio::test]
async fn unread_count_zero_when_no_deliveries() {
    let h = common::spawn_db_env().await;
    let redis = FakeRedis::start(RedisMode {
        get: Some(99),
        set_ok: true,
    })
    .await;
    let app = app(make_state(h.db.clone(), &redis.url).await);

    // 同租户但没有投递记录的用户；Redis 里的 99 也不得泄漏成结果。
    let (status, body) = call(
        &app,
        "GET",
        "/notification/unread-count",
        &token("nobody", TENANT_A, &[], &[]),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body, json!({ "count": 0 }));
}

/// 场景 5：公告**发布并产生投递**后，未读数立即反映新投递（走真实
/// publish_announcement 投递路径，不经任何缓存刷新步骤）。
#[tokio::test]
async fn unread_count_reflects_publish_delivery_immediately() {
    let h = common::spawn_db_env().await;
    let redis = FakeRedis::start(RedisMode {
        get: Some(0),
        set_ok: true,
    })
    .await;
    let app = app(make_state(h.db.clone(), &redis.url).await);

    // 先确认初始为 0（Redis 里也故意放了 0）
    let (status, body) = call(
        &app,
        "GET",
        "/notification/unread-count",
        &token("a1", TENANT_A, &[], &[]),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body, json!({ "count": 0 }));

    // scheduled 公告 → 走生产 publish_announcement（创建 deliveries）→ 立即查询
    let ann = scheduled(&h.db, TENANT_A, "a1").await;
    let users =
        h.db.publish_announcement(ann, &idevance_jwt_ctx::TenantScope::Single(TENANT_A))
            .await
            .unwrap();
    assert_eq!(users.len(), 1, "user scope 解析出 a1");

    let (status, body) = call(
        &app,
        "GET",
        "/notification/unread-count",
        &token("a1", TENANT_A, &[], &[]),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        body,
        json!({ "count": 1 }),
        "发布投递后未读数必须立即反映 DB（Redis 里是旧值 0）"
    );
}

/// 场景 4：Redis 正常但值陈旧（7 ≠ DB 的 2）→ 返回 DB 真值；
/// 同时断言不再有任何未读缓存写入（SET 仅可能来自旧逻辑）。
#[tokio::test]
async fn unread_count_ignores_stale_redis_value() {
    let h = common::spawn_db_env().await;
    seed_two_unread(&h.db).await;
    let redis = FakeRedis::start(RedisMode {
        get: Some(7),
        set_ok: true,
    })
    .await;
    let app = app(make_state(h.db.clone(), &redis.url).await);

    let (status, body) = call(
        &app,
        "GET",
        "/notification/unread-count",
        &token("u1", TENANT_A, &[], &[]),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        body,
        json!({ "count": 2 }),
        "Redis 的陈旧值 7 不得影响结果（DB 真值 2）"
    );
    assert!(
        redis.commands_named("SET").is_empty(),
        "未读数不再写缓存：{:?}",
        redis.commands()
    );
}

/// 场景 3：Redis 对 GET/SET 全部报错 → 未读数仍然正确。
/// （真实宕机时 redis-rs 先重连重试再报错，表现为同样的命令错误，
/// 只是多一段延迟；handler 对错误的处理路径与此处相同。）
#[tokio::test]
async fn unread_count_correct_when_redis_errors() {
    let h = common::spawn_db_env().await;
    seed_two_unread(&h.db).await;
    let redis = FakeRedis::start(RedisMode {
        get: None,
        set_ok: false,
    })
    .await;
    let app = app(make_state(h.db.clone(), &redis.url).await);

    let (status, body) = call(
        &app,
        "GET",
        "/notification/unread-count",
        &token("u1", TENANT_A, &[], &[]),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body, json!({ "count": 2 }));
    assert_eq!(redis.commands_named("SET").len(), 0, "不尝试写缓存");
}

/// 场景 6：read_one（首次）后未读数减少。
#[tokio::test]
async fn read_one_decreases_unread_count() {
    let h = common::spawn_db_env().await;
    seed_two_unread(&h.db).await;
    let redis = FakeRedis::start(RedisMode {
        get: None,
        set_ok: true,
    })
    .await;
    let app = app(make_state(h.db.clone(), &redis.url).await);
    let ann =
        h.db.create_announcement(
            &announcement("u1", chrono::Utc::now() - chrono::Duration::days(2), None),
            TENANT_A,
            "boss".into(),
        )
        .await
        .unwrap();
    deliver_to(&h.db, ann, "u1").await;

    let tok = token("u1", TENANT_A, &[], &[]);
    let (st, body) = call(&app, "GET", "/notification/unread-count", &tok).await;
    assert_eq!(st, StatusCode::OK, "{body}");
    assert_eq!(body, json!({ "count": 3 }));

    let (st, body) = call(&app, "POST", &read_uri(ann), &tok).await;
    assert_eq!(st, StatusCode::OK, "{body}");
    assert_eq!(body["changed"], true);

    let (st, body) = call(&app, "GET", "/notification/unread-count", &tok).await;
    assert_eq!(st, StatusCode::OK, "{body}");
    assert_eq!(body, json!({ "count": 2 }), "首次已读后未读数 -1");
}

/// 场景 7：read_all 后未读数归零。
#[tokio::test]
async fn read_all_zeros_unread_count() {
    let h = common::spawn_db_env().await;
    seed_two_unread(&h.db).await;
    let redis = FakeRedis::start(RedisMode {
        get: None,
        set_ok: true,
    })
    .await;
    let app = app(make_state(h.db.clone(), &redis.url).await);
    let tok = token("u1", TENANT_A, &[], &[]);

    let (st, body) = call(&app, "POST", "/notification/announcements/read-all", &tok).await;
    assert_eq!(st, StatusCode::OK, "{body}");

    let (st, body) = call(&app, "GET", "/notification/unread-count", &tok).await;
    assert_eq!(st, StatusCode::OK, "{body}");
    assert_eq!(body, json!({ "count": 0 }), "read_all 后未读数归零");
}

/// 场景 8：跨租户隔离——同名用户在租户 B 看不到租户 A 的未读。
#[tokio::test]
async fn unread_count_is_tenant_isolated() {
    let h = common::spawn_db_env().await;
    seed_two_unread(&h.db).await;
    let redis = FakeRedis::start(RedisMode {
        get: None,
        set_ok: true,
    })
    .await;
    let app = app(make_state(h.db.clone(), &redis.url).await);

    let (status, body) = call(
        &app,
        "GET",
        "/notification/unread-count",
        &token("u1", TENANT_B, &[], &[]),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        body,
        json!({ "count": 0 }),
        "租户 B 的同名用户不得看到租户 A 的未读"
    );
}
