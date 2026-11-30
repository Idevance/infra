use crate::auth::{AdminCheck, Identity};
use crate::db::{Db, ReadOutcome};
use crate::error::{AppError, AppResult};
use crate::iam_client::IamMemberClient;
use crate::models::*;
use crate::redis_cli::RedisCli;
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::routing::{get, post};
use axum::{Json, Router};
// 生成的 perms.rs 是 module_inception 结构（`perms.rs` 内再套 `pub mod perms`），
// 与 token-service bootstrap_token_web.rs 同款引用方式。
use digua_authz::perms::perms;
use digua_common_jwt::JWKSCache;
use digua_common_ratelimit::{rate_limit_middleware, Limit, RateLimiter};
use digua_jwt_ctx::{PrincipalStateProvider, TenantScope};
use serde::Deserialize;
use std::sync::Arc;

/// `size` 分页上限（与列表查询语义统一：默认 20，最大 100）。
const MAX_PAGE_SIZE: u32 = 100;
const DEFAULT_PAGE_SIZE: u32 = 20;

#[derive(Clone)]
pub struct RestState {
    pub db: Db,
    pub redis: RedisCli,
    pub rate_limiter: RateLimiter,
    pub iam_client: Arc<IamMemberClient>,
    /// Phase 5-B: JWKS cache for verifying inbound user-jwt.
    pub jwks: Arc<JWKSCache>,
}

impl PrincipalStateProvider for RestState {
    fn jwks(&self) -> Arc<JWKSCache> {
        self.jwks.clone()
    }
}

/// Route-key constants for rate limit table.
/// These match the actual HTTP method + path that middleware sees.
const RL_CREATE_ANNOUNCEMENT: &str = "POST /notification/announcements";
const RL_PUBLISH_ANNOUNCEMENT: &str = "POST /notification/announcements/{id}/publish";
const RL_REVOKE_ANNOUNCEMENT: &str = "POST /notification/announcements/{id}/revoke";
const RL_LIST_MINE: &str = "GET /notification/announcements";
const RL_GET_ANNOUNCEMENT: &str = "GET /notification/announcements/{id}";
const RL_READ_ONE: &str = "POST /notification/announcements/{id}/read";
const RL_UNREAD_COUNT: &str = "GET /notification/unread-count";

/// Notification-service rate limit table.
///
/// Composes with gateway's route-level limits (P3.2):
/// - Gateway: ~100 rps per route per identity
/// - This: business-logic limits (e.g. 5 announcements per admin per minute)
///
/// Use `service:ratelimit:enabled=false` env to disable all service-side limits.
///
/// Read endpoints (list_mine / detail / read_one / unread-count) get
/// generous limits so dashboards / polling clients don't trip the
/// fallback DEFAULT_LIMIT (60 req/min — see common-ratelimit).
pub fn default_limits() -> Vec<Limit> {
    vec![
        // Anti-spam: max 5 announcements per admin per minute
        Limit::new(RL_CREATE_ANNOUNCEMENT, 5, 60),
        // Reasonable rate for publish/revoke operations
        Limit::new(RL_PUBLISH_ANNOUNCEMENT, 10, 60),
        Limit::new(RL_REVOKE_ANNOUNCEMENT, 10, 60),
        // Read endpoints — explicit generous limits; without these they fall
        // back to the default 60/60 and starve any client polling list_mine.
        Limit::new(RL_LIST_MINE, 200, 60),
        Limit::new(RL_GET_ANNOUNCEMENT, 200, 60),
        Limit::new(RL_READ_ONE, 100, 60),
        Limit::new(RL_UNREAD_COUNT, 200, 60),
    ]
}

pub fn router(state: RestState) -> Router {
    let rl = state.rate_limiter.clone();
    Router::new()
        .route("/announcements", post(create).get(list_mine))
        .route("/announcements/{id}", get(detail))
        .route("/announcements/manage", get(list_all))
        .route("/announcements/{id}/publish", post(publish))
        .route("/announcements/{id}/revoke", post(revoke))
        .route("/announcements/{id}/read", post(read_one))
        .route("/announcements/read-all", post(read_all))
        .route("/unread-count", get(unread_count))
        .with_state(state)
        .route_layer(axum::middleware::from_fn_with_state(
            rl,
            rate_limit_middleware,
        ))
}

#[utoipa::path(
    post,
    path = "/notification/announcements",
    summary = "Create announcement",
    request_body = CreateAnnouncement,
    responses(
        (status = 201, description = "创建成功", body = serde_json::Value),
        (status = 403, description = "无权限"),
    ),
    tag = "announcements"
)]
pub async fn create(
    State(s): State<RestState>,
    me: Identity,
    scope: TenantScope,
    Json(body): Json<CreateAnnouncement>,
) -> AppResult<(StatusCode, Json<serde_json::Value>)> {
    if !me.can_manage(perms::NTF_ANNOUNCEMENT_CREATE) {
        return Err(AppError::Forbidden);
    }
    if body.title.is_empty() || body.recipients.is_empty() {
        return Err(AppError::BadRequest("title and recipients required".into()));
    }
    // tenant_id 只来自已验证的 TenantScope，不允许依赖 DB DEFAULT；
    // CrossTenant 写入必须有明确目标租户 —— 当前创建接口不提供该通道，显式拒绝
    // （跨租户运维操作将来走独立授权端点 + 指定 tenant_id 参数）。
    let tenant_id = match scope {
        TenantScope::Single(tid) => tid,
        TenantScope::CrossTenant => {
            return Err(AppError::BadRequest(
                "cross-tenant announcement create requires an explicit tenant context".into(),
            ))
        }
    };
    let id =
        s.db.create_announcement(&body, tenant_id, me.user_id)
            .await?;
    Ok((StatusCode::CREATED, Json(serde_json::json!({ "id": id }))))
}

#[utoipa::path(
    post,
    path = "/notification/announcements/{id}/publish",
    summary = "Publish announcement",
    params(("id" = u64, Path, description = "公告ID")),
    responses(
        (status = 200, description = "发布成功", body = serde_json::Value),
        (status = 403, description = "无权限"),
    ),
    tag = "announcements"
)]
// check-tenant-scope: delegated
pub async fn publish(
    State(s): State<RestState>,
    me: Identity,
    scope: TenantScope,
    // 全链路 i64（S1 清单）：utoipa `params` 声明保留 `u64` 使 openapi.yaml 零 diff
    // （id 恒非负，minimum: 0 语义仍成立）。
    Path(id): Path<i64>,
) -> AppResult<Json<serde_json::Value>> {
    if !me.can_manage(perms::NTF_ANNOUNCEMENT_PUBLISH) {
        return Err(AppError::Forbidden);
    }
    let user_ids = s.db.publish_announcement(id, &scope).await?;
    Ok(Json(
        serde_json::json!({ "id": id, "status": "published", "user_count": user_ids.len() }),
    ))
}

#[utoipa::path(
    post,
    path = "/notification/announcements/{id}/revoke",
    summary = "Revoke announcement",
    params(("id" = u64, Path, description = "公告ID")),
    responses(
        (status = 200, description = "撤销成功", body = serde_json::Value),
        (status = 403, description = "无权限"),
    ),
    tag = "announcements"
)]
// check-tenant-scope: delegated — UPDATE 的 id+tenant 双条件过滤在
// `db.revoke_in_tenant` 内经 QueryBuilder::and_tenant 完成。
pub async fn revoke(
    State(s): State<RestState>,
    me: Identity,
    scope: TenantScope,
    Path(id): Path<i64>,
) -> AppResult<Json<serde_json::Value>> {
    if !me.can_manage(perms::NTF_ANNOUNCEMENT_REVOKE) {
        return Err(AppError::Forbidden);
    }
    // UPDATE 同时限定 id + 租户：普通租户管理员枚举他租户公告 ID 无法撤销。
    // 受影响 0 行 → 视为不存在（404），不泄露跨租户存在性。
    let affected = s.db.revoke_in_tenant(id, &scope).await?;
    if affected == 0 {
        return Err(AppError::NotFound);
    }
    Ok(Json(serde_json::json!({ "id": id, "status": "revoked" })))
}

#[utoipa::path(
    get,
    path = "/notification/announcements/{id}",
    summary = "Get announcement detail",
    params(("id" = u64, Path, description = "公告ID")),
    responses(
        (status = 200, description = "获取成功", body = Announcement),
        (status = 404, description = "公告不存在"),
    ),
    tag = "announcements"
)]
pub async fn detail(
    State(s): State<RestState>,
    me: Identity,
    scope: TenantScope,
    Path(id): Path<i64>,
) -> AppResult<Json<Announcement>> {
    // 管理者：本租户管理范围内任意状态可见（不能跨租户；跨租户走独立运维授权）。
    if me.can_manage(perms::NTF_ANNOUNCEMENT_MANAGE_READ) {
        return s
            .db
            .get_in_tenant(id, &scope)
            .await?
            .map(Json)
            .ok_or(AppError::NotFound);
    }
    // 普通用户：必须已发布、未过期、属于其租户且已投递给本人 —— 否则一律 404，
    // 不通过响应差异泄露其他租户 / 未发布公告的存在性。
    s.db.get_delivered(id, me.tenant_id, &me.user_id)
        .await?
        .map(Json)
        .ok_or(AppError::NotFound)
}

#[derive(Deserialize, utoipa::IntoParams, utoipa::ToSchema)]
pub struct ListQuery {
    /// 精确过滤置顶标记；缺省 = 不过滤。
    #[param(default)]
    pinned: Option<bool>,
    /// `true` = 仅当前有效（未过期）；缺省或 `false` = 含已过期历史。
    /// scheduled / draft / revoked 对普通用户恒不可见。
    #[param(default)]
    active: Option<bool>,
    /// 页码，1 起（与平台分页语义一致）。
    #[param(default)]
    page: Option<u32>,
    /// 每页条数，默认 20，上限 100。
    #[param(default)]
    size: Option<u32>,
}

#[utoipa::path(
    get,
    path = "/notification/announcements",
    summary = "List announcements delivered to the current user",
    params(ListQuery),
    responses(
        (status = 200, description = "获取成功", body = PagedAnnouncements),
    ),
    tag = "announcements"
)]
pub async fn list_mine(
    State(s): State<RestState>,
    me: Identity,
    q: Query<ListQuery>,
) -> AppResult<Json<PagedAnnouncements>> {
    let page = q.page.unwrap_or(1).max(1);
    let size = q.size.unwrap_or(DEFAULT_PAGE_SIZE).clamp(1, MAX_PAGE_SIZE);
    let (items, total) =
        s.db.list_for_user(
            &me.user_id,
            me.tenant_id,
            q.pinned,
            q.active.unwrap_or(false),
            page,
            size,
        )
        .await?;
    Ok(Json(PagedAnnouncements {
        items,
        total,
        page,
        size,
    }))
}

#[utoipa::path(
    get,
    path = "/notification/announcements/manage",
    summary = "List all announcements in the tenant (admin)",
    responses(
        (status = 200, description = "获取成功", body = Vec<Announcement>),
        (status = 403, description = "无权限"),
    ),
    tag = "announcements"
)]
pub async fn list_all(
    State(s): State<RestState>,
    me: Identity,
) -> AppResult<Json<Vec<Announcement>>> {
    if !me.can_manage(perms::NTF_ANNOUNCEMENT_MANAGE_READ) {
        return Err(AppError::Forbidden);
    }
    Ok(Json(s.db.list_all_for_tenant(me.tenant_id).await?))
}

#[utoipa::path(
    post,
    path = "/notification/announcements/{id}/read",
    summary = "Mark announcement as read",
    params(("id" = u64, Path, description = "公告ID")),
    responses(
        (status = 200, description = "标记成功（幂等）：`changed=true` 表示本次新增已读记录，`changed=false` 表示此前已标记", body = serde_json::Value),
        (status = 404, description = "公告不存在，或未投递给当前用户 / 跨租户 / 未发布 / 已撤销 / 已过期"),
    ),
    tag = "notifications"
)]
pub async fn read_one(
    State(s): State<RestState>,
    me: Identity,
    Path(id): Path<i64>,
) -> AppResult<Json<serde_json::Value>> {
    // 仅当公告已投递给本人（且 published、未过期、本租户）才允许创建 read 记录，
    // 杜绝为任意公告 ID 伪造已读。三态由 `mark_delivered_read` 区分：
    //   首次已读   → 200 changed=true（并递减未读缓存）
    //   重复已读   → 200 changed=false（幂等，不误判为 404）
    //   不可访问   → 404（不存在 / 未投递 / 跨租户 / 未发布 / 已撤销 / 已过期，
    //                统一 404 不泄露存在性，与 detail 的约定一致）
    let changed = match s
        .db
        .mark_delivered_read(id, &me.user_id, me.tenant_id)
        .await?
    {
        ReadOutcome::NewlyRead => {
            s.redis.decr_unread_floor0(me.user_id).await.ok();
            true
        }
        ReadOutcome::AlreadyRead => false,
        ReadOutcome::Inaccessible => return Err(AppError::NotFound),
    };
    Ok(Json(serde_json::json!({ "ok": true, "changed": changed })))
}

#[utoipa::path(
    get,
    path = "/notification/unread-count",
    summary = "Get unread notification count",
    responses(
        (status = 200, description = "获取未读数", body = serde_json::Value),
    ),
    tag = "notifications"
)]
pub async fn unread_count(
    State(s): State<RestState>,
    me: Identity,
) -> AppResult<Json<serde_json::Value>> {
    // Redis 是缓存不是事实源：读失败时回退数据库真值并尽力回填缓存，
    // 不允许短暂 Redis 故障把未读数伪装成 0。
    let count = match s.redis.get_unread(me.user_id.clone()).await {
        Ok(c) => c,
        Err(e) => {
            tracing::warn!(error = %e, user_id = %me.user_id, "unread redis read failed, falling back to db");
            let db_count = s.db.unread_count_db(&me.user_id, me.tenant_id).await?;
            s.redis.set_unread(me.user_id.clone(), db_count).await.ok();
            db_count
        }
    };
    Ok(Json(serde_json::json!({ "count": count })))
}
#[utoipa::path(
    post,
    path = "/notification/announcements/read-all",
    summary = "Mark all visible announcements as read",
    responses(
        (status = 200, description = "全部标记已读", body = serde_json::Value),
    ),
    tag = "notifications"
)]
pub async fn read_all(
    State(s): State<RestState>,
    me: Identity,
) -> AppResult<Json<serde_json::Value>> {
    // 严格限定：本人已投递 + published + 未过期 + **本租户**。
    let changed = s.db.mark_all_read(&me.user_id, me.tenant_id).await?;
    s.redis.set_unread(me.user_id, 0).await.ok();
    Ok(Json(serde_json::json!({ "ok": true, "changed": changed })))
}
