//! `POST /notification/internal/notifications` — AI-PM → notification-service
//! 内部投递端点（协议 `IVP-AI-PM-NOTIFICATION-001`）。
//!
//! - 鉴权：service-jwt（`aud=notification-service`，`purpose=service`，`roles` 含
//!   `service`，非跨租户）。用户 access token（`aud=coder-micro-services`）在验签
//!   阶段即因 aud 不匹配被拒（401）；签名有效但非 service 主体或跨租户令牌 → 403。
//! - 租户：只取自已验证令牌的 `tid` claim，请求体不携带也不接受 `tenant_id`。
//! - 成功语义：201 新建 / 200 幂等命中（`created=false`）；错误体统一为
//!   `{"error":{"code":"<稳定错误码>","message":"<人类可读>"}}`（仅本内部端点使用，
//!   不改既有用户面 `AppError` 的 `{"error":"..."}` 形状）。
//! - 网关隔离：`api-gateway` 的 `notification.router.toml` 以 `deny = true`
//!   路由拦截 `/v1/notification/internal` 与 `/v1/notification/internal/{rest}`。

use crate::rest::RestState;
use crate::service::internal_notification::{
    create_or_get_internal_notification, validate_internal_notification, InternalNotificationDraft,
    InternalNotificationOutcome, InternalNotificationStoreError, MAX_BODY_CHARS,
    MAX_CREATED_BY_CHARS, MAX_DEDUPE_KEY_CHARS, MAX_RECIPIENTS, MAX_TITLE_CHARS, MAX_USER_ID_CHARS,
};
use axum::extract::{DefaultBodyLimit, Extension, Request, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use axum::{Json, Router};
use chrono::{DateTime, Timelike, Utc};
use idevance_common_jwt::JWKSCache;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use utoipa::ToSchema;

/// 请求体上限：64 KiB（协议 §4 负载限制）。
pub const MAX_REQUEST_BODY_BYTES: usize = 64 * 1024;
/// 服务令牌的期望受众（token-service 签发 `aud=notification-service`）。
pub const SERVICE_AUDIENCE: &str = "notification-service";

// ── 错误体 ────────────────────────────────────────────────────────────────

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct InternalErrorDetail {
    /// 稳定错误码：INVALID_ARGUMENT / UNAUTHENTICATED / FORBIDDEN /
    /// DEDUPE_CONFLICT / INTERNAL / UNAVAILABLE。
    pub code: String,
    pub message: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct InternalErrorResponse {
    pub error: InternalErrorDetail,
}

#[derive(Debug)]
pub struct InternalApiError {
    pub status: StatusCode,
    pub code: &'static str,
    pub message: String,
}

impl InternalApiError {
    pub fn new(status: StatusCode, code: &'static str, message: impl Into<String>) -> Self {
        Self {
            status,
            code,
            message: message.into(),
        }
    }

    pub fn invalid_argument(message: impl Into<String>) -> Self {
        Self::new(StatusCode::BAD_REQUEST, "INVALID_ARGUMENT", message)
    }

    pub fn unauthenticated(message: impl Into<String>) -> Self {
        Self::new(StatusCode::UNAUTHORIZED, "UNAUTHENTICATED", message)
    }

    pub fn forbidden(message: impl Into<String>) -> Self {
        Self::new(StatusCode::FORBIDDEN, "FORBIDDEN", message)
    }

    pub fn conflict(message: impl Into<String>) -> Self {
        Self::new(StatusCode::CONFLICT, "DEDUPE_CONFLICT", message)
    }

    pub fn internal(message: impl Into<String>) -> Self {
        Self::new(StatusCode::INTERNAL_SERVER_ERROR, "INTERNAL", message)
    }

    pub fn unavailable(message: impl Into<String>) -> Self {
        Self::new(StatusCode::SERVICE_UNAVAILABLE, "UNAVAILABLE", message)
    }
}

impl IntoResponse for InternalApiError {
    fn into_response(self) -> Response {
        let body = InternalErrorResponse {
            error: InternalErrorDetail {
                code: self.code.to_string(),
                message: self.message,
            },
        };
        (self.status, Json(body)).into_response()
    }
}

// ── 请求 / 响应 DTO ───────────────────────────────────────────────────────

#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct InternalNotificationRecipient {
    /// 租户内 IAM 用户主体标识（JWT `sub`），1..=32 字符。
    pub user_id: String,
}

#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct InternalNotificationRequest {
    /// 生产者生成的幂等键，1..=200 字符，租户内唯一。
    pub dedupe_key: String,
    /// 纯文本标题，1..=200 字符。
    pub title: String,
    /// 纯文本正文，1..=4000 字符。
    pub body: String,
    /// 1..=500 项；v0.1 仅支持 user 收件人（重复项自动去重）。
    pub recipients: Vec<InternalNotificationRecipient>,
    /// 默认 false。
    #[serde(default)]
    pub pinned: bool,
    /// 默认 false。
    #[serde(default)]
    pub popover: bool,
    /// 生产者归因标识（服务名），缺省 `"system"`；用于公告来源展示/审计。
    #[serde(default)]
    pub created_by: Option<String>,
    /// RFC 3339；缺省或早于现在 = 立即发布；v0.1 不支持未来时间。
    #[serde(default)]
    pub publish_at: Option<DateTime<Utc>>,
    /// RFC 3339；必须晚于发布时间；null 表示不过期。
    #[serde(default)]
    pub expire_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct InternalNotificationResponse {
    /// 公告 id（`ntf_announcements.id`）。
    pub id: i64,
    /// 原样回显。
    pub dedupe_key: String,
    /// 201 时 true；200 幂等命中时 false。
    pub created: bool,
    /// v0.1 恒为 `"published"`。
    pub status: String,
    /// 实际生效发布时间（UTC，秒级 RFC 3339）。
    pub published_at: DateTime<Utc>,
    /// 本次生效的收件人数（去重后）。
    pub recipient_count: i64,
}

// ── 服务身份校验 ──────────────────────────────────────────────────────────

/// 经校验的 service-jwt 调用方身份。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServiceCaller {
    /// 调用方服务名（JWT `sub`，bootstrap owner，如 `pm-api`）。
    pub subject: String,
    /// 令牌锁定的租户（JWT `tid`）。
    pub tenant_id: i64,
}

fn bearer_token(headers: &HeaderMap) -> Option<&str> {
    headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .map(str::trim)
        .filter(|t| !t.is_empty())
}

/// 校验 service-jwt 并返回调用方身份。
///
/// 校验顺序：签名/有效期/aud（`aud != notification-service` → 401）→ 是否 service
/// 主体（`purpose == "service"` 且 `roles` 含 `service`，否则 403）→ 非跨租户
/// （`ct=true` → 403）→ `tid > 0`（否则 403）。
pub async fn verify_service_caller(
    headers: &HeaderMap,
    jwks: &JWKSCache,
) -> Result<ServiceCaller, InternalApiError> {
    let token = bearer_token(headers)
        .ok_or_else(|| InternalApiError::unauthenticated("missing bearer token"))?;
    let claims: Value = idevance_common_jwt::verify_token(token, jwks, Some(SERVICE_AUDIENCE))
        .await
        .map_err(|e| {
            tracing::warn!(error = %e, "internal notification: service-jwt verification failed");
            InternalApiError::unauthenticated("invalid or expired service token")
        })?;

    let purpose = claims.get("purpose").and_then(Value::as_str).unwrap_or("");
    let has_service_role = claims
        .get("roles")
        .and_then(Value::as_array)
        .map(|roles| roles.iter().any(|r| r.as_str() == Some("service")))
        .unwrap_or(false);
    if purpose != "service" || !has_service_role {
        return Err(InternalApiError::forbidden(
            "service principal required for internal notification delivery",
        ));
    }

    if claims.get("ct").and_then(Value::as_bool).unwrap_or(false) {
        return Err(InternalApiError::forbidden(
            "cross-tenant service token is not allowed",
        ));
    }

    let tenant_id = claims.get("tid").and_then(Value::as_i64).unwrap_or(0);
    if tenant_id <= 0 {
        return Err(InternalApiError::forbidden(
            "service token must carry a positive tenant id",
        ));
    }

    let subject = claims
        .get("sub")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| InternalApiError::unauthenticated("missing sub claim"))?;

    Ok(ServiceCaller {
        subject: subject.to_string(),
        tenant_id,
    })
}

/// 路由级鉴权中间件：先于请求体解析执行，未通过时直接返回协议错误体。
async fn require_service_caller(
    State(state): State<RestState>,
    mut req: Request,
    next: Next,
) -> Response {
    match verify_service_caller(req.headers(), &state.jwks).await {
        Ok(caller) => {
            req.extensions_mut().insert(caller);
            next.run(req).await
        }
        Err(e) => e.into_response(),
    }
}

// ── handler ───────────────────────────────────────────────────────────────

fn now_truncated_to_secs() -> DateTime<Utc> {
    let now = Utc::now();
    now.with_nanosecond(0).unwrap_or(now)
}

fn to_draft(req: InternalNotificationRequest) -> InternalNotificationDraft {
    InternalNotificationDraft {
        dedupe_key: req.dedupe_key,
        title: req.title,
        body: req.body,
        recipients: req.recipients.into_iter().map(|r| r.user_id).collect(),
        pinned: req.pinned,
        popover: req.popover,
        created_by: req.created_by,
        publish_at: req.publish_at,
        expire_at: req.expire_at,
    }
}

/// Core handler logic (separated for direct unit testing).
pub async fn handle_internal_notification(
    state: &RestState,
    caller: &ServiceCaller,
    body: Result<Json<InternalNotificationRequest>, axum::extract::rejection::JsonRejection>,
) -> Result<(StatusCode, Json<InternalNotificationResponse>), InternalApiError> {
    let Json(req) = body.map_err(|rej| {
        if rej.status() == StatusCode::PAYLOAD_TOO_LARGE {
            InternalApiError::invalid_argument(format!(
                "request body too large (max {MAX_REQUEST_BODY_BYTES} bytes)"
            ))
        } else {
            InternalApiError::invalid_argument(format!("invalid request body: {}", rej.body_text()))
        }
    })?;

    let now = now_truncated_to_secs();
    let dedupe_key = req.dedupe_key.clone();
    let input = validate_internal_notification(to_draft(req), now)
        .map_err(InternalApiError::invalid_argument)?;

    let outcome = create_or_get_internal_notification(
        &state.db.pool,
        state.db.outbox_repo.as_ref(),
        caller.tenant_id,
        &input,
        now,
    )
    .await
    .map_err(map_store_error)?;

    match outcome {
        InternalNotificationOutcome::Created {
            id,
            published_at,
            recipient_count,
        } => {
            tracing::info!(
                dedupe_key = %dedupe_key,
                ann_id = id,
                recipient_count,
                caller = %caller.subject,
                tid = caller.tenant_id,
                created = true,
                "internal notification delivered"
            );
            Ok((
                StatusCode::CREATED,
                Json(InternalNotificationResponse {
                    id,
                    dedupe_key,
                    created: true,
                    status: "published".into(),
                    published_at,
                    recipient_count,
                }),
            ))
        }
        InternalNotificationOutcome::Duplicate {
            id,
            published_at,
            recipient_count,
        } => {
            tracing::info!(
                dedupe_key = %dedupe_key,
                ann_id = id,
                recipient_count,
                caller = %caller.subject,
                tid = caller.tenant_id,
                created = false,
                "internal notification dedupe hit"
            );
            Ok((
                StatusCode::OK,
                Json(InternalNotificationResponse {
                    id,
                    dedupe_key,
                    created: false,
                    status: "published".into(),
                    published_at,
                    recipient_count,
                }),
            ))
        }
        InternalNotificationOutcome::Conflict => {
            tracing::warn!(
                dedupe_key = %dedupe_key,
                caller = %caller.subject,
                tid = caller.tenant_id,
                "internal notification dedupe conflict: payload fingerprint mismatch"
            );
            Err(InternalApiError::conflict(
                "dedupe_key already exists with a different payload",
            ))
        }
    }
}

fn map_store_error(err: InternalNotificationStoreError) -> InternalApiError {
    let unavailable = matches!(
        &err,
        InternalNotificationStoreError::Database(
            sqlx::Error::PoolTimedOut
                | sqlx::Error::PoolClosed
                | sqlx::Error::Io(_)
                | sqlx::Error::Tls(_)
        )
    );
    if unavailable {
        tracing::error!(error = %err, "internal notification store unavailable");
        return InternalApiError::unavailable("notification storage is temporarily unavailable");
    }
    tracing::error!(error = %err, "internal notification store failure");
    InternalApiError::internal("failed to persist internal notification")
}

#[utoipa::path(
    post,
    path = "/notification/internal/notifications",
    summary = "Create and publish an internal notification (service-to-service, idempotent)",
    description = "AI-PM outbox workers deliver business events as tenant announcements. Requires a service-jwt with aud=notification-service; tenant is taken from the token tid claim. Idempotent on (tenant, dedupe_key): 201 on create, 200 on identical replay, 409 when the payload fingerprint differs.",
    request_body = InternalNotificationRequest,
    responses(
        (status = 201, description = "Created and published", body = InternalNotificationResponse),
        (status = 200, description = "Idempotent replay of an existing dedupe_key with identical payload (created=false)", body = InternalNotificationResponse),
        (status = 400, description = "INVALID_ARGUMENT", body = InternalErrorResponse),
        (status = 401, description = "UNAUTHENTICATED", body = InternalErrorResponse),
        (status = 403, description = "FORBIDDEN", body = InternalErrorResponse),
        (status = 409, description = "DEDUPE_CONFLICT", body = InternalErrorResponse),
        (status = 500, description = "INTERNAL", body = InternalErrorResponse),
        (status = 503, description = "UNAVAILABLE", body = InternalErrorResponse),
    ),
    security(("bearer_auth" = [])),
    tag = "internal"
)]
pub async fn create_internal_notification(
    State(state): State<RestState>,
    Extension(caller): Extension<ServiceCaller>,
    body: Result<Json<InternalNotificationRequest>, axum::extract::rejection::JsonRejection>,
) -> Response {
    match handle_internal_notification(&state, &caller, body).await {
        Ok((status, json)) => (status, json).into_response(),
        Err(e) => e.into_response(),
    }
}

/// 内部投递路由（挂载在根路径，不走用户面 rate-limit 中间件：
/// 限流表按用户身份设计，服务间 outbox 流量不应落 60/min 默认桶）。
pub fn router(state: RestState) -> Router {
    Router::new()
        .route(
            "/notification/internal/notifications",
            post(create_internal_notification),
        )
        .layer(axum::middleware::from_fn_with_state(
            state.clone(),
            require_service_caller,
        ))
        .layer(DefaultBodyLimit::max(MAX_REQUEST_BODY_BYTES))
        .with_state(state)
}

// Compile-time guard: the DTO docs above quote these limits; keep constants in sync.
const _: () = {
    assert!(MAX_TITLE_CHARS == 200);
    assert!(MAX_BODY_CHARS == 4000);
    assert!(MAX_RECIPIENTS == 500);
    assert!(MAX_DEDUPE_KEY_CHARS == 200);
    assert!(MAX_USER_ID_CHARS == 32);
    assert!(MAX_CREATED_BY_CHARS == 32);
};
