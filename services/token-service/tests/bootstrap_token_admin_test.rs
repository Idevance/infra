//! Phase 3: `/admin/bootstrap-tokens*` 管理端点集成测试。
//!
//! 覆盖：list / get / create / rotate / set_status / delete + 两层鉴权。
//! 鉴权第一层走 `verify_aud_principal_middleware("token-service")` —— 必须携带
//! `aud=token-service` 的 service-jwt，用 `token_service::mint_service_bearer` 签；
//! 第二层（WP-LMMS-SERVICE-AUTH-FIX1）走 handler 内
//! `require_bootstrap_token_admin`——JWT `sub` 必须命中
//! `TOKEN_SERVICE_BOOTSTRAP_TOKEN_ADMINS` 部署清单（空清单 fail-closed）。
//!
//! 本文件同时覆盖 AUTH-FIX1 的验收矩阵：权限控制（6 端点全 403）、管理员
//! 完整操作流、URL/请求体参数不可越权、`#old` canonical 等价、fail-closed、
//! 未授权请求零业务副作用、审计落行且不含凭据材料。

use axum::{
    body::Body,
    http::{header, Request, StatusCode},
};
use idevance_common_db::{db_execute, db_fetch_all};
use serde_json::{json, Value};
use tower::ServiceExt;

mod common;

use common::{build_state, build_state_with_bootstrap_admins, TEST_PRIVATE_PEM};

/// 构造带鉴权 + 管理员清单（`token-service` + `ops-service`）的 admin router
///（与 main.rs 挂载方式一致；admin_bearer 的 sub 是 token-service，
/// AUTH-FIX1 正向用例的管理主体是 ops-service）。
fn admin_app(pool: token_service::db::DbPool) -> axum::Router {
    token_service::routes::bootstrap_token_admin::routes(build_state_with_bootstrap_admins(
        pool,
        Vec::new(),
        vec!["token-service", "ops-service"],
    ))
}

/// AUTH-FIX1 fail-closed 对照 app：Bootstrap Token 管理员清单为空 →
/// 任何 service-jwt 主体都被 403。
fn admin_app_no_admins(pool: token_service::db::DbPool) -> axum::Router {
    token_service::routes::bootstrap_token_admin::routes(build_state(pool))
}

/// 签一个 aud=token-service 的 service-jwt（sub=token-service，管理员）。
fn admin_bearer() -> String {
    token_service::mint_service_bearer(TEST_PRIVATE_PEM, "token-service", 3600)
        .expect("mint service bearer")
}

/// 签 aud=token-service、sub=<subject> 的 service-jwt——模拟"拥有
/// token-service 访问授权的普通业务服务"（AUTH-FIX1 测试用）。
fn subject_bearer(subject: &str) -> String {
    let now = chrono::Utc::now().timestamp();
    let claims = json!({
        "iss": "test-issuer",
        "sub": subject,
        "aud": "token-service",
        "tid": 0,
        "iat": now,
        "exp": now + 3600,
        "roles": ["service"],
    });
    idevance_common_jwt::sign_token_with_kid(
        TEST_PRIVATE_PEM,
        "default",
        &claims,
        std::time::Duration::from_secs(3600),
    )
    .expect("sign service jwt with subject")
}

/// 签 aud=<其他服务> 的 service-jwt（应被 aud 中间件拒绝）。
fn wrong_aud_bearer() -> String {
    token_service::mint_service_bearer(TEST_PRIVATE_PEM, "iam-service", 3600).unwrap()
}

/// 往表里插一行。
async fn insert(pool: &token_service::db::DbPool, owner: &str, token: &str, status: &str) {
    db_execute!(
        pool,
        "INSERT INTO token_bootstrap_tokens (owner, token_hash, status) VALUES (?, ?, ?)",
        owner,
        token,
        status
    )
    .expect("insert bootstrap token");
}

/// 读回全部 owner 行（owner + token_hash + status），用于副作用断言。
#[derive(Debug, sqlx::FromRow)]
struct OwnerRow {
    owner: String,
    token_hash: String,
    status: String,
}

async fn all_rows(pool: &token_service::db::DbPool) -> Vec<OwnerRow> {
    db_fetch_all!(
        pool,
        OwnerRow,
        "SELECT owner, token_hash, status FROM token_bootstrap_tokens ORDER BY owner"
    )
    .expect("fetch bootstrap token rows")
}

fn req(method: &str, uri: &str, bearer: Option<&str>, body: Option<Value>) -> Request<Body> {
    req_with_headers(method, uri, bearer, body, &[])
}

/// 同 [`req`]，额外附带自定义 header（X-Request-Id 关联测试用）。
fn req_with_headers(
    method: &str,
    uri: &str,
    bearer: Option<&str>,
    body: Option<Value>,
    extra: &[(&str, &str)],
) -> Request<Body> {
    let mut b = Request::builder()
        .method(method)
        .uri(uri)
        .header(header::CONTENT_TYPE, "application/json");
    if let Some(t) = bearer {
        b = b.header(header::AUTHORIZATION, format!("Bearer {t}"));
    }
    for (k, v) in extra {
        b = b.header(*k, *v);
    }
    b.body(match body {
        Some(v) => Body::from(v.to_string()),
        None => Body::empty(),
    })
    .expect("build request")
}

async fn json_body(resp: axum::response::Response) -> Value {
    let bytes = axum::body::to_bytes(resp.into_body(), 64 * 1024)
        .await
        .expect("read body");
    serde_json::from_slice(&bytes).unwrap_or(Value::Null)
}

// ── 身份认证（第一层：service-jwt + aud）─────────────────────────────────────

#[tokio::test]
async fn list_requires_service_jwt() {
    let pool = crate::common::spawn_mysql().await;
    let app = admin_app(pool);
    let resp = app
        .oneshot(req("GET", "/admin/bootstrap-tokens", None, None))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn list_rejects_wrong_audience() {
    let pool = crate::common::spawn_mysql().await;
    let app = admin_app(pool);
    // aud=iam-service 的 token 不能访问 aud=token-service 的端点
    let wrong = wrong_aud_bearer();
    let resp = app
        .oneshot(req("GET", "/admin/bootstrap-tokens", Some(&wrong), None))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
}

// ── 权限控制（第二层：管理员清单，AUTH-FIX1）────────────────────────────────

/// 普通服务身份（payment-service）对**全部 6 个**管理端点都必须 403——
/// 查询所有服务身份信息与写操作同属管理权限。
#[tokio::test]
async fn non_admin_subject_gets_403_on_all_six_endpoints() {
    let pool = crate::common::spawn_mysql().await;
    insert(&pool, "iam-service", "bt-iam", "active").await;
    let app = admin_app(pool);
    let bearer = subject_bearer("payment-service");

    let cases: [(&str, &str, Option<Value>); 6] = [
        ("GET", "/admin/bootstrap-tokens", None),
        ("GET", "/admin/bootstrap-tokens/iam-service", None),
        (
            "POST",
            "/admin/bootstrap-tokens",
            Some(json!({"owner": "new-svc"})),
        ),
        ("POST", "/admin/bootstrap-tokens/iam-service/rotate", None),
        (
            "PUT",
            "/admin/bootstrap-tokens/iam-service/status",
            Some(json!({"status": "disabled"})),
        ),
        ("DELETE", "/admin/bootstrap-tokens/iam-service", None),
    ];
    for (method, uri, body) in cases {
        let resp = app
            .clone()
            .oneshot(req(method, uri, Some(&bearer), body))
            .await
            .unwrap();
        assert_eq!(
            resp.status(),
            StatusCode::FORBIDDEN,
            "{method} {uri} must be denied for non-admin subject"
        );
    }
}

/// 有效 audience 但清单为空 → 全部管理请求 403（fail-closed，管理员也不例外——
/// 空清单表示没有任何主体拥有该权限）。
#[tokio::test]
async fn empty_admin_list_fails_closed() {
    let pool = crate::common::spawn_mysql().await;
    insert(&pool, "iam-service", "bt-iam", "active").await;
    let app = admin_app_no_admins(pool);
    let bearer = admin_bearer();

    let cases: [(&str, &str, Option<Value>); 6] = [
        ("GET", "/admin/bootstrap-tokens", None),
        ("GET", "/admin/bootstrap-tokens/iam-service", None),
        (
            "POST",
            "/admin/bootstrap-tokens",
            Some(json!({"owner": "new-svc"})),
        ),
        ("POST", "/admin/bootstrap-tokens/iam-service/rotate", None),
        (
            "PUT",
            "/admin/bootstrap-tokens/iam-service/status",
            Some(json!({"status": "disabled"})),
        ),
        ("DELETE", "/admin/bootstrap-tokens/iam-service", None),
    ];
    for (method, uri, body) in cases {
        let resp = app
            .clone()
            .oneshot(req(method, uri, Some(&bearer), body))
            .await
            .unwrap();
        assert_eq!(
            resp.status(),
            StatusCode::FORBIDDEN,
            "{method} {uri} must be denied under empty admin list"
        );
    }
}

/// grant 管理员清单**不能**当作 Bootstrap Token 管理依据（两份清单独立，
/// 互不回退）。
#[tokio::test]
async fn grant_admin_list_does_not_authorize_bootstrap_admin() {
    let pool = crate::common::spawn_mysql().await;
    // grant 清单里有 token-service，Bootstrap Token 清单为空。
    let app = token_service::routes::bootstrap_token_admin::routes(
        build_state_with_bootstrap_admins(pool, vec!["token-service"], Vec::new()),
    );
    let resp = app
        .oneshot(req(
            "GET",
            "/admin/bootstrap-tokens",
            Some(&admin_bearer()),
            None,
        ))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);
}

// ── 管理员权限（AUTH-FIX1 正向路径）─────────────────────────────────────────

/// 管理员（ops-service 在清单）可执行完整管理操作生命周期。
#[tokio::test]
async fn admin_can_run_full_lifecycle() {
    let pool = crate::common::spawn_mysql().await;
    let app = admin_app(pool.clone());
    let bearer = subject_bearer("ops-service");

    // create
    let resp = app
        .clone()
        .oneshot(req(
            "POST",
            "/admin/bootstrap-tokens",
            Some(&bearer),
            Some(json!({"owner": "svc-a"})),
        ))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK, "admin can create");
    let created = json_body(resp).await;
    assert_eq!(created["owner"], "svc-a");
    let token = created["token"].as_str().expect("token").to_string();
    assert_eq!(token.len(), 40);

    // get
    let resp = app
        .clone()
        .oneshot(req(
            "GET",
            "/admin/bootstrap-tokens/svc-a",
            Some(&bearer),
            None,
        ))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(json_body(resp).await["status"], "active");

    // list
    let resp = app
        .clone()
        .oneshot(req("GET", "/admin/bootstrap-tokens", Some(&bearer), None))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(json_body(resp).await["total"], 1);

    // rotate（带宽限期）
    let resp = app
        .clone()
        .oneshot(req(
            "POST",
            "/admin/bootstrap-tokens/svc-a/rotate?grace_period_sec=300",
            Some(&bearer),
            None,
        ))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let rotated = json_body(resp).await;
    assert_ne!(rotated["token"].as_str().expect("token"), token);
    assert!(!rotated["old_token_expires_at"].is_null());

    // disable → enable
    for status in ["disabled", "active"] {
        let resp = app
            .clone()
            .oneshot(req(
                "PUT",
                "/admin/bootstrap-tokens/svc-a/status",
                Some(&bearer),
                Some(json!({ "status": status })),
            ))
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        assert_eq!(json_body(resp).await["status"], status);
    }

    // delete
    let resp = app
        .clone()
        .oneshot(req(
            "DELETE",
            "/admin/bootstrap-tokens/svc-a",
            Some(&bearer),
            None,
        ))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::NO_CONTENT);
    assert!(all_rows(&pool).await.is_empty());
}

/// 权限判定只看 JWT `sub`：普通服务改 **URL owner**（指向管理员自己的
/// owner）不获得任何权限。
#[tokio::test]
async fn url_owner_manipulation_cannot_escalate() {
    let pool = crate::common::spawn_mysql().await;
    insert(&pool, "ops-service", "bt-ops", "active").await;
    let app = admin_app(pool);
    let bearer = subject_bearer("payment-service");

    // URL owner = ops-service（清单里的管理员主体）也不行
    for (method, uri, body) in [
        ("GET", "/admin/bootstrap-tokens/ops-service", None),
        ("POST", "/admin/bootstrap-tokens/ops-service/rotate", None),
        (
            "PUT",
            "/admin/bootstrap-tokens/ops-service/status",
            Some(json!({"status": "disabled"})),
        ),
        ("DELETE", "/admin/bootstrap-tokens/ops-service", None),
    ] {
        let resp = app
            .clone()
            .oneshot(req(method, uri, Some(&bearer), body))
            .await
            .unwrap();
        assert_eq!(
            resp.status(),
            StatusCode::FORBIDDEN,
            "{method} {uri} must stay denied even with admin owner in URL"
        );
    }
}

/// 权限判定只看 JWT `sub`：普通服务改 **请求体 owner** 不获得任何权限，
/// 也不会创建凭据。
#[tokio::test]
async fn body_owner_manipulation_cannot_escalate() {
    let pool = crate::common::spawn_mysql().await;
    let app = admin_app(pool.clone());
    let bearer = subject_bearer("payment-service");

    for owner in ["ops-service", "token-service", "iam-service"] {
        let resp = app
            .clone()
            .oneshot(req(
                "POST",
                "/admin/bootstrap-tokens",
                Some(&bearer),
                Some(json!({ "owner": owner })),
            ))
            .await
            .unwrap();
        assert_eq!(
            resp.status(),
            StatusCode::FORBIDDEN,
            "create with body owner={owner} must be denied"
        );
    }
    assert!(
        all_rows(&pool).await.is_empty(),
        "denied creates must not leave any row behind"
    );
}

/// `ops-service#old`（rotate 宽限期遗留主体）与 `ops-service` 按 canonical
/// owner 规则等价——双向。
#[tokio::test]
async fn grace_subject_is_canonical_equivalent_to_admin() {
    let pool = crate::common::spawn_mysql().await;

    // 方向一：清单 ["ops-service"]，sub="ops-service#old"（宽限 token）→ 放行。
    let app = token_service::routes::bootstrap_token_admin::routes(
        build_state_with_bootstrap_admins(pool.clone(), Vec::new(), vec!["ops-service"]),
    );
    let resp = app
        .oneshot(req(
            "GET",
            "/admin/bootstrap-tokens",
            Some(&subject_bearer("ops-service#old")),
            None,
        ))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK, "grace subject must pass");

    // 方向二：清单写的是 "ops-service#old"（解析时归一），sub="ops-service" → 放行。
    let app = token_service::routes::bootstrap_token_admin::routes(
        build_state_with_bootstrap_admins(pool, Vec::new(), vec!["ops-service#old"]),
    );
    let resp = app
        .oneshot(req(
            "GET",
            "/admin/bootstrap-tokens",
            Some(&subject_bearer("ops-service")),
            None,
        ))
        .await
        .unwrap();
    assert_eq!(
        resp.status(),
        StatusCode::OK,
        "admin list entry with #old suffix must match canonical subject"
    );
}

/// 数据库不可用时权限检查照常执行（检查在任何 DB 访问之前）：清单外主体
/// 仍 403；管理员通过检查后 DB 失败 → 500，绝不因 DB 异常放行。
#[tokio::test]
async fn db_unavailability_does_not_bypass_permission_check() {
    // 连接到必然失败的地址（lazy pool），显式收紧 acquire_timeout。
    let bad = sqlx::mysql::MySqlPoolOptions::new()
        .acquire_timeout(std::time::Duration::from_secs(1))
        .connect_lazy("mysql://127.0.0.1:1/none")
        .expect("lazy pool");
    let pool = token_service::db::DbPool::from(bad);

    let app = token_service::routes::bootstrap_token_admin::routes(
        build_state_with_bootstrap_admins(pool.clone(), Vec::new(), vec!["ops-service"]),
    );

    // 清单外主体：403（权限检查不依赖 DB，也绝不因 DB 异常放行）
    let resp = app
        .clone()
        .oneshot(req(
            "GET",
            "/admin/bootstrap-tokens",
            Some(&subject_bearer("payment-service")),
            None,
        ))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);

    // 管理员：通过权限门后 DB 失败 → 500（fail-closed，不放行）
    let resp = app
        .oneshot(req(
            "GET",
            "/admin/bootstrap-tokens",
            Some(&subject_bearer("ops-service")),
            None,
        ))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::INTERNAL_SERVER_ERROR);
}

// ── 数据完整性 + 审计 ────────────────────────────────────────────────────────

/// 未授权请求零业务副作用 + denied 审计按约定落行（不含任何凭据材料）。
#[tokio::test]
async fn denied_requests_have_no_side_effects_and_leave_denied_audit() {
    let pool = crate::common::spawn_mysql().await;
    insert(&pool, "iam-service", "bt-iam-secret", "active").await;
    let before = all_rows(&pool).await;

    let app = admin_app(pool.clone());
    let bearer = subject_bearer("payment-service");

    for (method, uri, body) in [
        (
            "POST",
            "/admin/bootstrap-tokens",
            Some(json!({"owner": "fresh-svc"})),
        ),
        ("POST", "/admin/bootstrap-tokens/iam-service/rotate", None),
        (
            "PUT",
            "/admin/bootstrap-tokens/iam-service/status",
            Some(json!({"status": "disabled"})),
        ),
        ("DELETE", "/admin/bootstrap-tokens/iam-service", None),
    ] {
        let resp = app
            .clone()
            .oneshot(req(method, uri, Some(&bearer), body))
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::FORBIDDEN, "{method} {uri}");
    }

    // 行集完全不变：没有创建 / rotate / 状态变化 / 删除。
    let after = all_rows(&pool).await;
    assert_eq!(after.len(), before.len(), "row count must not change");
    assert_eq!(after[0].owner, "iam-service");
    assert_eq!(after[0].token_hash, "bt-iam-secret", "token must be intact");
    assert_eq!(after[0].status, "active", "status must be intact");

    // 变更类拒绝各留一行 denied 审计（读拒绝不审计，与 grant 管理面约定一致）。
    let audits = token_service::models::bootstrap_token::list_audit(&pool, None, 50)
        .await
        .expect("list audit");
    let denied: Vec<_> = audits
        .iter()
        .filter(|r| r.result == "denied" && r.actor_id == "payment-service")
        .collect();
    let actions: Vec<&str> = denied.iter().map(|r| r.action.as_str()).collect();
    assert!(actions.contains(&"create"), "denied actions: {actions:?}");
    assert!(actions.contains(&"rotate"), "denied actions: {actions:?}");
    assert!(actions.contains(&"disable"), "denied actions: {actions:?}");
    assert!(actions.contains(&"delete"), "denied actions: {actions:?}");
    for r in &denied {
        assert_eq!(r.detail, "permission denied");
        assert_eq!(r.actor_type, "service");
        assert!(
            !r.request_id.is_empty(),
            "audit row must carry a request id"
        );
    }

    // 审计里绝不能出现凭据材料。
    for r in &audits {
        for field in [
            r.actor_id.as_str(),
            r.owner.as_str(),
            r.action.as_str(),
            r.detail.as_str(),
            r.result.as_str(),
        ] {
            assert!(
                !field.contains("bt-iam-secret"),
                "audit must never contain token material: {field}"
            );
        }
    }
}

/// 管理员的每个变更操作都留下 success 审计（与业务变更同事务提交），
/// 审计内容不含凭据材料；X-Request-Id 关联进审计行。
#[tokio::test]
async fn admin_success_operations_are_audited() {
    let pool = crate::common::spawn_mysql().await;
    let app = admin_app(pool.clone());
    let bearer = subject_bearer("ops-service");
    let req_id = "0b4f9c5a-1f2e-3d4c-5b6a-7c8d9e0f1a2b";

    // create → rotate → disable → enable → delete（create 带显式 X-Request-Id）
    let resp = app
        .clone()
        .oneshot(req_with_headers(
            "POST",
            "/admin/bootstrap-tokens",
            Some(&bearer),
            Some(json!({"owner": "svc-audit"})),
            &[("X-Request-Id", req_id)],
        ))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let token = json_body(resp).await["token"].as_str().unwrap().to_string();

    let resp = app
        .clone()
        .oneshot(req(
            "POST",
            "/admin/bootstrap-tokens/svc-audit/rotate",
            Some(&bearer),
            None,
        ))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);

    let resp = app
        .clone()
        .oneshot(req(
            "PUT",
            "/admin/bootstrap-tokens/svc-audit/status",
            Some(&bearer),
            Some(json!({"status": "disabled"})),
        ))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);

    let resp = app
        .clone()
        .oneshot(req(
            "PUT",
            "/admin/bootstrap-tokens/svc-audit/status",
            Some(&bearer),
            Some(json!({"status": "active"})),
        ))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);

    let resp = app
        .clone()
        .oneshot(req(
            "DELETE",
            "/admin/bootstrap-tokens/svc-audit",
            Some(&bearer),
            None,
        ))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::NO_CONTENT);

    let audits = token_service::models::bootstrap_token::list_audit(&pool, Some("svc-audit"), 50)
        .await
        .expect("list audit");
    let success: Vec<&str> = audits
        .iter()
        .filter(|r| r.result == "success")
        .map(|r| r.action.as_str())
        .collect();
    assert_eq!(
        success,
        vec!["delete", "enable", "disable", "rotate", "create"],
        "five success audit rows expected, got {success:?}"
    );
    for r in &audits {
        assert_eq!(r.actor_id, "ops-service");
        assert_eq!(r.actor_type, "service");
        // create 行带显式 X-Request-Id；其余未带 → 服务端生成 UUID。
        if r.action == "create" {
            assert_eq!(
                r.request_id, req_id,
                "X-Request-Id must reach the audit row"
            );
        } else {
            assert!(uuid::Uuid::parse_str(&r.request_id).is_ok());
        }
        // 任何文本列都不得包含 token 明文。
        for field in [
            r.actor_id.as_str(),
            r.owner.as_str(),
            r.detail.as_str(),
            r.result.as_str(),
            r.before_status.as_deref().unwrap_or(""),
            r.after_status.as_deref().unwrap_or(""),
        ] {
            assert!(
                !field.contains(&token),
                "audit must never contain the minted token"
            );
        }
    }
}

/// set_status 幂等：已处于目标状态 → 200 返回当前行，不产生变更与审计
///（顺带回归 MySQL「值未变 affected=0 曾被误判 404」的问题）。
#[tokio::test]
async fn set_status_same_value_is_idempotent_without_audit() {
    let pool = crate::common::spawn_mysql().await;
    insert(&pool, "svc-idem", "bt-idem", "active").await;
    let app = admin_app(pool.clone());
    let bearer = subject_bearer("ops-service");

    let resp = app
        .clone()
        .oneshot(req(
            "PUT",
            "/admin/bootstrap-tokens/svc-idem/status",
            Some(&bearer),
            Some(json!({"status": "active"})),
        ))
        .await
        .unwrap();
    assert_eq!(
        resp.status(),
        StatusCode::OK,
        "same-status update must be idempotent 200 (not 404)"
    );
    assert_eq!(json_body(resp).await["status"], "active");

    let audits = token_service::models::bootstrap_token::list_audit(&pool, Some("svc-idem"), 10)
        .await
        .expect("list audit");
    assert!(
        audits.is_empty(),
        "idempotent no-op must not write audit rows: {audits:?}"
    );
    let rows = all_rows(&pool).await;
    assert_eq!(rows[0].token_hash, "bt-idem");
    assert_eq!(rows[0].status, "active");
}

// ── 原有 CRUD 语义（管理员路径下回归）────────────────────────────────────────

#[tokio::test]
async fn create_then_list_and_get() {
    let pool = crate::common::spawn_mysql().await;
    let app = admin_app(pool);
    let bearer = admin_bearer();

    // create
    let resp = app
        .clone()
        .oneshot(req(
            "POST",
            "/admin/bootstrap-tokens",
            Some(&bearer),
            Some(json!({"owner": "my-new-service"})),
        ))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let body = json_body(resp).await;
    assert_eq!(body["owner"], "my-new-service");
    let token = body["token"].as_str().expect("token").to_string();
    assert_eq!(token.len(), 40, "generated token should be 40 chars");

    // list —— 必须**不含**明文 token
    let resp = app
        .clone()
        .oneshot(req("GET", "/admin/bootstrap-tokens", Some(&bearer), None))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let body = json_body(resp).await;
    assert_eq!(body["total"], 1);
    let item = &body["items"][0];
    assert_eq!(item["owner"], "my-new-service");
    assert_eq!(item["status"], "active");
    assert_eq!(item["is_grace_row"], false);
    // 列表里不能出现 token 字段
    assert!(
        item.get("token").is_none(),
        "list must not leak plaintext token"
    );
    assert!(
        item.get("token_hash").is_none(),
        "list must not leak token_hash"
    );

    // get 单条
    let resp = app
        .clone()
        .oneshot(req(
            "GET",
            "/admin/bootstrap-tokens/my-new-service",
            Some(&bearer),
            None,
        ))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let body = json_body(resp).await;
    assert_eq!(body["owner"], "my-new-service");
    assert!(body.get("token").is_none());
}

#[tokio::test]
async fn create_rejects_duplicate_owner() {
    let pool = crate::common::spawn_mysql().await;
    insert(&pool, "iam-service", "bt-iam", "active").await;
    let app = admin_app(pool.clone());
    let bearer = admin_bearer();

    let resp = app
        .oneshot(req(
            "POST",
            "/admin/bootstrap-tokens",
            Some(&bearer),
            Some(json!({"owner": "iam-service"})),
        ))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::CONFLICT);

    // 重复创建无业务副作用（INSERT 已回滚），留一行 duplicate denied 审计。
    let audits = token_service::models::bootstrap_token::list_audit(&pool, Some("iam-service"), 10)
        .await
        .expect("list audit");
    assert!(
        audits
            .iter()
            .any(|r| r.result == "denied" && r.detail == "duplicate"),
        "duplicate create must leave a denied audit row: {audits:?}"
    );
}

#[tokio::test]
async fn create_rejects_invalid_owner() {
    let pool = crate::common::spawn_mysql().await;
    let app = admin_app(pool);
    let bearer = admin_bearer();

    for bad in ["", "has space", "has#hash", "has'quote"] {
        let resp = app
            .clone()
            .oneshot(req(
                "POST",
                "/admin/bootstrap-tokens",
                Some(&bearer),
                Some(json!({"owner": bad})),
            ))
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST, "owner={bad:?}");
    }
}

/// rotate 后旧 token 立即失效，新 token 可用。
#[tokio::test]
async fn rotate_without_grace_invalidates_old_token_immediately() {
    let pool = crate::common::spawn_mysql().await;
    insert(&pool, "iam-service", "old-token", "active").await;
    // WP-02：service-jwt 换取需要 grant；iam-service → token-service 为 P0 系统 grant
    token_service::models::service_jwt_grant::ensure_system_grants(&pool)
        .await
        .expect("ensure system grants");
    let app = admin_app(pool.clone());
    let bearer = admin_bearer();

    let resp = app
        .clone()
        .oneshot(req(
            "POST",
            "/admin/bootstrap-tokens/iam-service/rotate",
            Some(&bearer),
            None,
        ))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let body = json_body(resp).await;
    let new_token = body["token"].as_str().expect("token").to_string();
    assert_ne!(new_token, "old-token");
    assert!(
        body["old_token_expires_at"].is_null(),
        "no grace period -> old token expires immediately"
    );

    // 旧 token 不再能换到 service-jwt
    let resp = token_service::service_jwt_routes(build_state(pool.clone()))
        .oneshot(req(
            "POST",
            "/tokens/service-jwt",
            Some("old-token"),
            Some(json!({"aud": "token-service", "tid": 1})),
        ))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);

    // 新 token 可以
    let resp = token_service::service_jwt_routes(build_state(pool))
        .oneshot(req(
            "POST",
            "/tokens/service-jwt",
            Some(&new_token),
            Some(json!({"aud": "token-service", "tid": 1})),
        ))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
}

/// rotate 带宽限期：旧 token 在宽限期内仍可用。
#[tokio::test]
async fn rotate_with_grace_period_keeps_old_token_valid() {
    let pool = crate::common::spawn_mysql().await;
    insert(&pool, "iam-service", "old-token", "active").await;
    // WP-02：service-jwt 换取需要 grant；iam-service → token-service 为 P0 系统 grant
    token_service::models::service_jwt_grant::ensure_system_grants(&pool)
        .await
        .expect("ensure system grants");
    let app = admin_app(pool.clone());
    let bearer = admin_bearer();

    let resp = app
        .clone()
        .oneshot(req(
            "POST",
            "/admin/bootstrap-tokens/iam-service/rotate?grace_period_sec=300",
            Some(&bearer),
            None,
        ))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let body = json_body(resp).await;
    let new_token = body["token"].as_str().expect("token").to_string();
    assert!(
        !body["old_token_expires_at"].is_null(),
        "grace period -> old token has expiry"
    );

    // 旧 token 在宽限期内仍可换 service-jwt
    let resp = token_service::service_jwt_routes(build_state(pool.clone()))
        .oneshot(req(
            "POST",
            "/tokens/service-jwt",
            Some("old-token"),
            Some(json!({"aud": "token-service", "tid": 1})),
        ))
        .await
        .unwrap();
    assert_eq!(
        resp.status(),
        StatusCode::OK,
        "old token still valid in grace period"
    );

    // 新 token 也可换
    let resp = token_service::service_jwt_routes(build_state(pool))
        .oneshot(req(
            "POST",
            "/tokens/service-jwt",
            Some(&new_token),
            Some(json!({"aud": "token-service", "tid": 1})),
        ))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
}

#[tokio::test]
async fn rotate_404_when_owner_missing() {
    let pool = crate::common::spawn_mysql().await;
    let app = admin_app(pool.clone());
    let bearer = admin_bearer();
    let resp = app
        .oneshot(req(
            "POST",
            "/admin/bootstrap-tokens/ghost/rotate",
            Some(&bearer),
            None,
        ))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::NOT_FOUND);

    // 404 留 best-effort denied 审计（无业务变更）。
    let audits = token_service::models::bootstrap_token::list_audit(&pool, Some("ghost"), 10)
        .await
        .expect("list audit");
    assert!(
        audits
            .iter()
            .any(|r| r.result == "denied" && r.detail == "not found"),
        "404 rotate must leave a denied audit row: {audits:?}"
    );
}

/// 禁用后 token 立即不可用；启用后恢复。
#[tokio::test]
async fn set_status_disable_then_enable() {
    let pool = crate::common::spawn_mysql().await;
    insert(&pool, "iam-service", "bt-iam", "active").await;
    // WP-02：service-jwt 换取需要 grant；iam-service → token-service 为 P0 系统 grant
    token_service::models::service_jwt_grant::ensure_system_grants(&pool)
        .await
        .expect("ensure system grants");
    let app = admin_app(pool.clone());
    let bearer = admin_bearer();

    // disable
    let resp = app
        .clone()
        .oneshot(req(
            "PUT",
            "/admin/bootstrap-tokens/iam-service/status",
            Some(&bearer),
            Some(json!({"status": "disabled"})),
        ))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let body = json_body(resp).await;
    assert_eq!(body["status"], "disabled");

    // 禁用后不能换 service-jwt
    let resp = token_service::service_jwt_routes(build_state(pool.clone()))
        .oneshot(req(
            "POST",
            "/tokens/service-jwt",
            Some("bt-iam"),
            Some(json!({"aud": "token-service", "tid": 1})),
        ))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);

    // enable
    let resp = app
        .clone()
        .oneshot(req(
            "PUT",
            "/admin/bootstrap-tokens/iam-service/status",
            Some(&bearer),
            Some(json!({"status": "active"})),
        ))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(json_body(resp).await["status"], "active");

    // 恢复后可以换
    let resp = token_service::service_jwt_routes(build_state(pool))
        .oneshot(req(
            "POST",
            "/tokens/service-jwt",
            Some("bt-iam"),
            Some(json!({"aud": "token-service", "tid": 1})),
        ))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
}

#[tokio::test]
async fn set_status_rejects_invalid_status() {
    let pool = crate::common::spawn_mysql().await;
    insert(&pool, "iam-service", "bt-iam", "active").await;
    let app = admin_app(pool.clone());
    let bearer = admin_bearer();
    let resp = app
        .oneshot(req(
            "PUT",
            "/admin/bootstrap-tokens/iam-service/status",
            Some(&bearer),
            Some(json!({"status": "whatever"})),
        ))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn delete_removes_token() {
    let pool = crate::common::spawn_mysql().await;
    insert(&pool, "iam-service", "bt-iam", "active").await;
    let app = admin_app(pool.clone());
    let bearer = admin_bearer();

    let resp = app
        .clone()
        .oneshot(req(
            "DELETE",
            "/admin/bootstrap-tokens/iam-service",
            Some(&bearer),
            None,
        ))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::NO_CONTENT);

    // 删掉后不能换 service-jwt
    let resp = token_service::service_jwt_routes(build_state(pool))
        .oneshot(req(
            "POST",
            "/tokens/service-jwt",
            Some("bt-iam"),
            Some(json!({"aud": "iam-service", "tid": 1})),
        ))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn get_404_when_owner_missing() {
    let pool = crate::common::spawn_mysql().await;
    let app = admin_app(pool);
    let bearer = admin_bearer();
    let resp = app
        .oneshot(req(
            "GET",
            "/admin/bootstrap-tokens/ghost",
            Some(&bearer),
            None,
        ))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::NOT_FOUND);
}
