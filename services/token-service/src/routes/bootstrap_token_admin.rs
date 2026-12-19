//! Phase 3: `token_bootstrap_tokens` 的管理端点。
//!
//! 两套路由共用同一份业务逻辑（`ops` 模块）：
//!
//! | 路由 | 鉴权 | 用途 |
//! |---|---|---|
//! | `/admin/bootstrap-tokens*` | service-jwt（`aud=token-service`）+ **Bootstrap Token 管理员清单** | CI / 运维脚本 |
//! | `/v1/admin/bootstrap-tokens*` | user-jwt + 权限码 | Web UI（浏览器） |
//!
//! ⚠️ WP-LMMS-SERVICE-AUTH-FIX1：service 入口**不再**仅凭
//! `aud=token-service` 放行——`aud` 中间件只证明"有权访问 token-service"，
//! 管理其他服务的 Bootstrap Token（创建 / rotate / 禁用 / 删除 = 能冒充
//! 任意服务）是独立的更高权限。每个 handler 在任何业务读写之前执行
//! [`require_bootstrap_token_admin`]：验签后的 JWT `sub`（canonical
//! bootstrap owner，客户端不可伪造）必须命中
//! `TOKEN_SERVICE_BOOTSTRAP_TOKEN_ADMINS` 部署清单（**空清单 = fail-closed
//! 全拒**，与 `TOKEN_SERVICE_JWT_GRANT_ADMINS` 相互独立、互不回退）。
//! 请求体 / 路径参数（owner、status）只是操作目标，**不参与**权限判定。
//! Web UI 的 user-jwt + 权限码入口不受影响。
//!
//! ⚠️ 审计（同 grant 管理面 P1-02 契约）：变更操作与其 success 审计行
//! **同一事务提交**（`DbPool::begin` + `db_tx_*!` 宏）：审计失败 → 业务
//! 变更整体回滚 → 500，数据库不留"已变更但无审计"的状态。目标行先
//! `FOR UPDATE` 行锁读 before，判定（不存在 → 404 / 已是目标状态 → 幂等）
//! 在锁下完成。denied / 404 / 权限拒绝路径无业务变更，审计 best-effort
//!（失败只 log）。审计落 `token_bootstrap_token_audit`（V007），
//! **永不**携带 token 明文 / token_hash / Authorization header / JWT 全文。
//! ⚠️ 列表与查询**不返回明文 token**（当前实现里 `token_hash` 列存的就是
//! 明文，因此 DTO 里刻意不带该字段）。create / rotate 会在响应里返回一次
//! 明文，调用方需自行安全保存——明文只在那一刻可见，DB 里没有第二份，
//! 审计表里也没有任何一份。

use crate::models::bootstrap_token as bt;
use crate::models::bootstrap_token::AuditAction;
use crate::TokenServerState;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::Json;
use idevance_common_db::Transaction;
use serde::{Deserialize, Serialize};
use utoipa::{IntoParams, ToSchema};

fn internal(e: sqlx::Error) -> (StatusCode, &'static str) {
    tracing::error!(error = %e, "bootstrap token admin op failed");
    (StatusCode::INTERNAL_SERVER_ERROR, "internal error")
}

/// 显式回滚事务（错误仅 log——drop 未提交事务时 sqlx 连接层还会兜底回滚）。
async fn rollback_quiet(tx: Transaction<'_>) {
    if let Err(rb) = tx.rollback().await {
        tracing::error!(error = %rb, "bootstrap token tx explicit rollback failed; relying on drop-rollback");
    }
}

/// 回滚事务并把业务 SQL 错误映射 500。
async fn rollback_internal(tx: Transaction<'_>, e: sqlx::Error) -> (StatusCode, &'static str) {
    rollback_quiet(tx).await;
    internal(e)
}

/// AUTH-FIX1：service-jwt 管理面权限门。**必须在任何业务读写 / 审计之前
/// 调用**。
///
/// - 身份来源：验签后的 service-jwt `sub`（token-service 签发时从 DB
///   bootstrap owner 写入，RS256 + aud 中间件保护，客户端不可伪造）；
/// - 权限来源：`TOKEN_SERVICE_BOOTSTRAP_TOKEN_ADMINS` 部署清单
///   （空 = 全拒）；与 grant 管理清单相互独立、互不回退；
/// - 请求体 / 路径参数（owner、status）只是操作目标，**不参与**判定，
///   改参数无法越权。
fn require_bootstrap_token_admin(
    state: &TokenServerState,
    principal: &idevance_jwt_ctx::Principal,
) -> Result<(), (StatusCode, &'static str)> {
    if state.is_service_jwt_bootstrap_token_admin(&principal.user_id) {
        return Ok(());
    }
    tracing::warn!(
        subject = %principal.user_id,
        "service-jwt bootstrap token admin denied: subject not in TOKEN_SERVICE_BOOTSTRAP_TOKEN_ADMINS"
    );
    Err((
        StatusCode::FORBIDDEN,
        "bootstrap token admin permission denied",
    ))
}

/// 从 `X-Request-Id`（可选）解析请求关联 ID；复用 grant 管理面的同一实现
///（严格 UUID 校验，非法回退服务端新 UUID——客户端无法把自由文本带进审计表）。
pub fn request_id_from_headers(headers: &HeaderMap) -> String {
    crate::routes::service_jwt_grant_admin::request_id_from_headers(headers)
}

/// owner 的合法字符集：字母 / 数字 / `-` / `_`。
///
/// 排除 `#`（宽限期遗留行用的后缀）与空白，避免 owner 撞上内部行或注入 SQL 片段。
pub fn validate_owner(owner: &str) -> Result<(), (StatusCode, &'static str)> {
    if owner.is_empty() || owner.len() > 64 {
        return Err((StatusCode::BAD_REQUEST, "owner length must be 1..=64"));
    }
    if !owner
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        return Err((
            StatusCode::BAD_REQUEST,
            "owner may only contain [a-zA-Z0-9_-]",
        ));
    }
    Ok(())
}

// ── DTO ──────────────────────────────────────────────────────────────────────

/// 列表项：刻意**不含** token 明文。
#[derive(Debug, Serialize, ToSchema)]
pub struct BootstrapTokenDto {
    pub owner: String,
    pub status: String,
    pub expires_at: Option<chrono::DateTime<chrono::Utc>>,
    pub last_used_at: Option<chrono::DateTime<chrono::Utc>>,
    pub created_at: chrono::DateTime<chrono::Utc>,
    pub updated_at: chrono::DateTime<chrono::Utc>,
    /// true 表示这是 rotate 宽限期遗留的旧 token 行。
    pub is_grace_row: bool,
}

impl From<bt::BootstrapTokenRow> for BootstrapTokenDto {
    fn from(r: bt::BootstrapTokenRow) -> Self {
        Self {
            is_grace_row: r.owner.ends_with("#old"),
            owner: r.owner,
            status: r.status,
            expires_at: r.expires_at,
            last_used_at: r.last_used_at,
            created_at: r.created_at,
            updated_at: r.updated_at,
        }
    }
}

#[derive(Debug, Serialize, ToSchema)]
pub struct ListBootstrapTokensResponse {
    pub items: Vec<BootstrapTokenDto>,
    pub total: i64,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct CreateBootstrapTokenRequest {
    /// 服务名（`iam-service` 等），JWT 的 `sub` 即此值。
    pub owner: String,
    /// 过期时间（RFC3339）；缺省 = 不过期。
    #[serde(default)]
    pub expires_at: Option<String>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct BootstrapTokenCreated {
    pub owner: String,
    /// 明文 token——**仅此一次可见**，调用方需立刻保存。
    pub token: String,
}

#[derive(Debug, Deserialize, IntoParams)]
pub struct RotateQuery {
    /// 旧 token 的宽限期（秒）。0 = 立即失效；>0 = 新旧 token 并存到该时刻。
    #[serde(default)]
    pub grace_period_sec: Option<i64>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct RotateBootstrapTokenResponse {
    pub owner: String,
    /// 新 token 明文——**仅此一次可见**。
    pub token: String,
    /// 旧 token 的失效时间；None = 旧 token 已立即失效。
    pub old_token_expires_at: Option<chrono::DateTime<chrono::Utc>>,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct SetStatusRequest {
    /// `active` | `disabled`。
    pub status: String,
}

// ── 业务逻辑（两套路由共用）────────────────────────────────────────────────

/// 业务操作层：与鉴权无关，供 service-jwt / user-jwt 两套路由调用。
/// 变更操作与 success 审计**同一事务**（见模块头注释）。
pub mod ops {
    use super::*;

    /// 列出全部 bootstrap token（不含明文）。只读，不产生审计。
    pub async fn list(
        db: &crate::db::DbPool,
    ) -> Result<ListBootstrapTokensResponse, (StatusCode, &'static str)> {
        let rows = bt::list_all(db).await.map_err(internal)?;
        let total = rows.len() as i64;
        Ok(ListBootstrapTokensResponse {
            items: rows.into_iter().map(BootstrapTokenDto::from).collect(),
            total,
        })
    }

    /// 查单条（不含明文）。只读，不产生审计。
    pub async fn get(
        db: &crate::db::DbPool,
        owner: &str,
    ) -> Result<BootstrapTokenDto, (StatusCode, &'static str)> {
        validate_owner(owner)?;
        let row = bt::find_by_owner(db, owner)
            .await
            .map_err(internal)?
            .ok_or((StatusCode::NOT_FOUND, "owner not found"))?;
        Ok(BootstrapTokenDto::from(row))
    }

    /// 新建（返回明文一次）。INSERT 与 success 审计**同事务**：审计失败 →
    /// 整体回滚（owner 不存在）→ 500；owner 已存在（含并发双插判负）→
    /// 回滚后 best-effort 记 denied 审计 → 409。
    pub async fn create(
        db: &crate::db::DbPool,
        req: &CreateBootstrapTokenRequest,
        actor: &bt::Actor,
        request_id: &str,
    ) -> Result<BootstrapTokenCreated, (StatusCode, &'static str)> {
        validate_owner(&req.owner)?;
        let expires_at = match req.expires_at.as_deref() {
            None => None,
            Some(raw) => Some(
                chrono::DateTime::parse_from_rfc3339(raw)
                    .map_err(|_| (StatusCode::BAD_REQUEST, "invalid expires_at"))?
                    .with_timezone(&chrono::Utc),
            ),
        };
        let plain = bt::generate_token();
        let mut tx = db.begin().await.map_err(internal)?;
        let inserted = match bt::create_tx(&mut tx, &req.owner, &plain, expires_at).await {
            Ok(v) => v,
            Err(e) => return Err(rollback_internal(tx, e).await),
        };
        if !inserted {
            rollback_quiet(tx).await;
            audit_best_effort_denied(
                db,
                actor,
                &req.owner,
                AuditAction::Create,
                request_id,
                "duplicate",
            )
            .await;
            return Err((StatusCode::CONFLICT, "owner already exists"));
        }
        if let Err(e) = bt::record_audit_tx(
            &mut tx,
            actor,
            &req.owner,
            AuditAction::Create,
            None,
            Some(bt::STATUS_ACTIVE),
            request_id,
            "success",
            "bootstrap token created",
        )
        .await
        {
            tracing::error!(error = %e, "bootstrap token audit write failed; rolling back INSERT");
            rollback_quiet(tx).await;
            return Err((StatusCode::INTERNAL_SERVER_ERROR, "audit write failed"));
        }
        tx.commit().await.map_err(internal)?;
        tracing::info!("created bootstrap token owner={}", req.owner);
        Ok(BootstrapTokenCreated {
            owner: req.owner.clone(),
            token: plain,
        })
    }

    /// 换新 token（返回明文一次）。变更与 success 审计**同事务**；目标行
    /// `FOR UPDATE` 锁下判定（不存在 → 404 + best-effort denied 审计）。
    /// 审计只记动作与 owner，**新 token 明文不进审计**。
    pub async fn rotate(
        db: &crate::db::DbPool,
        owner: &str,
        grace_period_sec: i64,
        actor: &bt::Actor,
        request_id: &str,
    ) -> Result<RotateBootstrapTokenResponse, (StatusCode, &'static str)> {
        validate_owner(owner)?;
        let grace = grace_period_sec.max(0);
        let mut tx = db.begin().await.map_err(internal)?;
        match bt::find_by_owner_for_update(&mut tx, owner).await {
            Ok(Some(_)) => {}
            Ok(None) => {
                rollback_quiet(tx).await;
                audit_best_effort_denied(
                    db,
                    actor,
                    owner,
                    AuditAction::Rotate,
                    request_id,
                    "not found",
                )
                .await;
                return Err((StatusCode::NOT_FOUND, "owner not found"));
            }
            Err(e) => return Err(rollback_internal(tx, e).await),
        }
        let (plain, old_expiry) = match bt::rotate_tx(&mut tx, owner, grace).await {
            Ok(v) => v,
            Err(e) => return Err(rollback_internal(tx, e).await),
        };
        if let Err(e) = bt::record_audit_tx(
            &mut tx,
            actor,
            owner,
            AuditAction::Rotate,
            None,
            None,
            request_id,
            "success",
            "bootstrap token rotated",
        )
        .await
        {
            tracing::error!(error = %e, "bootstrap token audit write failed; rolling back rotate");
            rollback_quiet(tx).await;
            return Err((StatusCode::INTERNAL_SERVER_ERROR, "audit write failed"));
        }
        tx.commit().await.map_err(internal)?;
        tracing::info!(
            "rotated bootstrap token owner={} grace_period_sec={}",
            owner,
            grace
        );
        Ok(RotateBootstrapTokenResponse {
            owner: owner.to_string(),
            token: plain,
            old_token_expires_at: old_expiry,
        })
    }

    /// 启用 / 禁用。非法状态 400；行不存在 404（best-effort denied 审计）；
    /// 已处于目标状态 → 幂等返回当前行（无变更、无审计）。
    ///
    /// 目标行先 `FOR UPDATE` 行锁锁定再判定——顺带修掉旧实现的隐性问题：
    /// MySQL 里 UPDATE 值未变时 `affected=0`，曾会被误判成 404。
    /// 变更与 success 审计**同事务**（审计失败 → 回滚 → 500，状态保持原值）。
    pub async fn set_status(
        db: &crate::db::DbPool,
        owner: &str,
        status: &str,
        actor: &bt::Actor,
        request_id: &str,
    ) -> Result<BootstrapTokenDto, (StatusCode, &'static str)> {
        validate_owner(owner)?;
        let target = bt::parse_status(status)
            .ok_or((StatusCode::BAD_REQUEST, "status must be active|disabled"))?;
        let mut tx = db.begin().await.map_err(internal)?;
        let before = match bt::find_by_owner_for_update(&mut tx, owner).await {
            Ok(Some(row)) => row,
            Ok(None) => {
                rollback_quiet(tx).await;
                audit_best_effort_denied(
                    db,
                    actor,
                    owner,
                    status_action(target),
                    request_id,
                    "not found",
                )
                .await;
                return Err((StatusCode::NOT_FOUND, "owner not found"));
            }
            Err(e) => return Err(rollback_internal(tx, e).await),
        };
        if before.status == target {
            // 幂等：已处于目标状态，无业务变更、无审计，直接返回当前行。
            rollback_quiet(tx).await;
            return Ok(BootstrapTokenDto::from(before));
        }
        let affected = match bt::set_status_tx(&mut tx, owner, target).await {
            Ok(n) => n,
            Err(e) => return Err(rollback_internal(tx, e).await),
        };
        if affected == 0 {
            // 锁下不可达（before 已排除不存在 / 同状态）——视为内部一致性
            // 异常，fail-closed 回滚，不做幂等伪装。
            tracing::error!(
                "conditional bootstrap token UPDATE missed under FOR UPDATE lock; rolling back"
            );
            rollback_quiet(tx).await;
            return Err((StatusCode::INTERNAL_SERVER_ERROR, "internal error"));
        }
        if let Err(e) = bt::record_audit_tx(
            &mut tx,
            actor,
            owner,
            status_action(target),
            Some(&before.status),
            Some(target),
            request_id,
            "success",
            "status updated",
        )
        .await
        {
            tracing::error!(error = %e, "bootstrap token audit write failed; rolling back UPDATE");
            rollback_quiet(tx).await;
            return Err((StatusCode::INTERNAL_SERVER_ERROR, "audit write failed"));
        }
        tx.commit().await.map_err(internal)?;
        let row = bt::find_by_owner(db, owner)
            .await
            .map_err(internal)?
            .ok_or((StatusCode::NOT_FOUND, "owner not found"))?;
        tracing::info!("set bootstrap token owner={} status={}", owner, target);
        Ok(BootstrapTokenDto::from(row))
    }

    /// 删除（含宽限期遗留行）。行不存在 404（best-effort denied 审计）。
    /// DELETE 与 success 审计**同事务**（审计失败 → 回滚 → 500，行保留）。
    pub async fn delete(
        db: &crate::db::DbPool,
        owner: &str,
        actor: &bt::Actor,
        request_id: &str,
    ) -> Result<StatusCode, (StatusCode, &'static str)> {
        validate_owner(owner)?;
        let mut tx = db.begin().await.map_err(internal)?;
        let before = match bt::find_by_owner_for_update(&mut tx, owner).await {
            Ok(Some(row)) => row,
            Ok(None) => {
                rollback_quiet(tx).await;
                audit_best_effort_denied(
                    db,
                    actor,
                    owner,
                    AuditAction::Delete,
                    request_id,
                    "not found",
                )
                .await;
                return Err((StatusCode::NOT_FOUND, "owner not found"));
            }
            Err(e) => return Err(rollback_internal(tx, e).await),
        };
        let affected = match bt::delete_tx(&mut tx, owner).await {
            Ok(n) => n,
            Err(e) => return Err(rollback_internal(tx, e).await),
        };
        if affected == 0 {
            tracing::error!(
                "conditional bootstrap token DELETE missed under FOR UPDATE lock; rolling back"
            );
            rollback_quiet(tx).await;
            return Err((StatusCode::INTERNAL_SERVER_ERROR, "internal error"));
        }
        if let Err(e) = bt::record_audit_tx(
            &mut tx,
            actor,
            owner,
            AuditAction::Delete,
            Some(&before.status),
            None,
            request_id,
            "success",
            "bootstrap token deleted",
        )
        .await
        {
            tracing::error!(error = %e, "bootstrap token audit write failed; rolling back DELETE");
            rollback_quiet(tx).await;
            return Err((StatusCode::INTERNAL_SERVER_ERROR, "audit write failed"));
        }
        tx.commit().await.map_err(internal)?;
        tracing::info!("deleted bootstrap token owner={}", owner);
        Ok(StatusCode::NO_CONTENT)
    }

    // ── 内部 helper ──────────────────────────────────────────────────────

    fn status_action(target: &'static str) -> AuditAction {
        if target == bt::STATUS_ACTIVE {
            AuditAction::Enable
        } else {
            AuditAction::Disable
        }
    }

    /// best-effort denied 审计：失败只 log（denied 响应本身不受审计可用性
    /// 影响）。供 ops 内部与权限拒绝路径（handle_* 的 AUTH-FIX1 门）共用。
    pub(crate) async fn audit_best_effort_denied(
        db: &crate::db::DbPool,
        actor: &bt::Actor,
        owner: &str,
        action: AuditAction,
        request_id: &str,
        detail: &str,
    ) {
        if let Err(e) = bt::record_audit(
            db, actor, owner, action, None, None, request_id, "denied", detail,
        )
        .await
        {
            tracing::error!(error = %e, "bootstrap token denied-audit write failed");
        }
    }
}

// ── service-jwt 路由（CI / 运维脚本）─────────────────────────────────────────

/// GET /admin/bootstrap-tokens — 列出全部（不含明文）。
#[utoipa::path(
    get,
    path = "/admin/bootstrap-tokens",
    summary = "List bootstrap tokens (requires bootstrap token admin; no plaintext secrets)",
    responses(
        (status = 200, body = ListBootstrapTokensResponse),
        (status = 401, description = "missing or invalid service-jwt"),
        (status = 403, description = "subject not in TOKEN_SERVICE_BOOTSTRAP_TOKEN_ADMINS"),
    ),
    security(("bearer_auth" = [])),
    tag = "admin"
)]
pub async fn handle_list(
    State(state): State<TokenServerState>,
    principal: idevance_jwt_ctx::Principal,
) -> Result<Json<ListBootstrapTokensResponse>, (StatusCode, &'static str)> {
    require_bootstrap_token_admin(&state, &principal)?;
    Ok(Json(ops::list(&state.db).await?))
}

/// GET /admin/bootstrap-tokens/{owner} — 查单条（不含明文）。
#[utoipa::path(
    get,
    path = "/admin/bootstrap-tokens/{owner}",
    summary = "Get one bootstrap token metadata (requires bootstrap token admin)",
    params(("owner" = String, Path,)),
    responses(
        (status = 200, body = BootstrapTokenDto),
        (status = 401, description = "missing or invalid service-jwt"),
        (status = 403, description = "subject not in TOKEN_SERVICE_BOOTSTRAP_TOKEN_ADMINS"),
        (status = 404, description = "not found"),
    ),
    security(("bearer_auth" = [])),
    tag = "admin"
)]
pub async fn handle_get(
    State(state): State<TokenServerState>,
    principal: idevance_jwt_ctx::Principal,
    Path(owner): Path<String>,
) -> Result<Json<BootstrapTokenDto>, (StatusCode, &'static str)> {
    require_bootstrap_token_admin(&state, &principal)?;
    Ok(Json(ops::get(&state.db, &owner).await?))
}

/// POST /admin/bootstrap-tokens — 新建（返回明文一次）。
#[utoipa::path(
    post,
    path = "/admin/bootstrap-tokens",
    summary = "Create a bootstrap token (requires bootstrap token admin; returns plaintext once)",
    request_body = CreateBootstrapTokenRequest,
    responses(
        (status = 200, body = BootstrapTokenCreated),
        (status = 400, description = "bad request"),
        (status = 401, description = "missing or invalid service-jwt"),
        (status = 403, description = "subject not in TOKEN_SERVICE_BOOTSTRAP_TOKEN_ADMINS"),
        (status = 409, description = "owner already exists"),
    ),
    security(("bearer_auth" = [])),
    tag = "admin"
)]
pub async fn handle_create(
    State(state): State<TokenServerState>,
    headers: HeaderMap,
    principal: idevance_jwt_ctx::Principal,
    Json(req): Json<CreateBootstrapTokenRequest>,
) -> Result<Json<BootstrapTokenCreated>, (StatusCode, &'static str)> {
    let actor = bt::Actor::Service {
        subject: principal.user_id.clone(),
    };
    let request_id = request_id_from_headers(&headers);
    if let Err(denied) = require_bootstrap_token_admin(&state, &principal) {
        // 变更类权限拒绝：best-effort 记 denied 审计（owner 仅作为被拒目标
        // 记录，不参与权限判定——改参数无法越权）。
        ops::audit_best_effort_denied(
            &state.db,
            &actor,
            &req.owner,
            AuditAction::Create,
            &request_id,
            "permission denied",
        )
        .await;
        return Err(denied);
    }
    Ok(Json(
        ops::create(&state.db, &req, &actor, &request_id).await?,
    ))
}

/// POST /admin/bootstrap-tokens/{owner}/rotate — 换新 token（返回明文一次）。
#[utoipa::path(
    post,
    path = "/admin/bootstrap-tokens/{owner}/rotate",
    summary = "Rotate a bootstrap token (requires bootstrap token admin; returns new plaintext once)",
    params(("owner" = String, Path,), RotateQuery),
    responses(
        (status = 200, body = RotateBootstrapTokenResponse),
        (status = 401, description = "missing or invalid service-jwt"),
        (status = 403, description = "subject not in TOKEN_SERVICE_BOOTSTRAP_TOKEN_ADMINS"),
        (status = 404, description = "not found"),
    ),
    security(("bearer_auth" = [])),
    tag = "admin"
)]
pub async fn handle_rotate(
    State(state): State<TokenServerState>,
    headers: HeaderMap,
    principal: idevance_jwt_ctx::Principal,
    Path(owner): Path<String>,
    Query(q): Query<RotateQuery>,
) -> Result<Json<RotateBootstrapTokenResponse>, (StatusCode, &'static str)> {
    let actor = bt::Actor::Service {
        subject: principal.user_id.clone(),
    };
    let request_id = request_id_from_headers(&headers);
    if let Err(denied) = require_bootstrap_token_admin(&state, &principal) {
        ops::audit_best_effort_denied(
            &state.db,
            &actor,
            &owner,
            AuditAction::Rotate,
            &request_id,
            "permission denied",
        )
        .await;
        return Err(denied);
    }
    Ok(Json(
        ops::rotate(
            &state.db,
            &owner,
            q.grace_period_sec.unwrap_or(0),
            &actor,
            &request_id,
        )
        .await?,
    ))
}

/// PUT /admin/bootstrap-tokens/{owner}/status — 启用 / 禁用。
#[utoipa::path(
    put,
    path = "/admin/bootstrap-tokens/{owner}/status",
    summary = "Enable or disable a bootstrap token (requires bootstrap token admin)",
    params(("owner" = String, Path,)),
    request_body = SetStatusRequest,
    responses(
        (status = 200, body = BootstrapTokenDto),
        (status = 400, description = "bad request"),
        (status = 401, description = "missing or invalid service-jwt"),
        (status = 403, description = "subject not in TOKEN_SERVICE_BOOTSTRAP_TOKEN_ADMINS"),
        (status = 404, description = "not found"),
    ),
    security(("bearer_auth" = [])),
    tag = "admin"
)]
pub async fn handle_set_status(
    State(state): State<TokenServerState>,
    headers: HeaderMap,
    principal: idevance_jwt_ctx::Principal,
    Path(owner): Path<String>,
    Json(req): Json<SetStatusRequest>,
) -> Result<Json<BootstrapTokenDto>, (StatusCode, &'static str)> {
    let actor = bt::Actor::Service {
        subject: principal.user_id.clone(),
    };
    let request_id = request_id_from_headers(&headers);
    if let Err(denied) = require_bootstrap_token_admin(&state, &principal) {
        // 目标状态可解析则记 enable/disable，否则记 update（目标未知）。
        let action = match bt::parse_status(&req.status) {
            Some("active") => AuditAction::Enable,
            Some("disabled") => AuditAction::Disable,
            _ => AuditAction::Update,
        };
        ops::audit_best_effort_denied(
            &state.db,
            &actor,
            &owner,
            action,
            &request_id,
            "permission denied",
        )
        .await;
        return Err(denied);
    }
    Ok(Json(
        ops::set_status(&state.db, &owner, &req.status, &actor, &request_id).await?,
    ))
}

/// DELETE /admin/bootstrap-tokens/{owner} — 删除（含宽限期遗留行）。
#[utoipa::path(
    delete,
    path = "/admin/bootstrap-tokens/{owner}",
    summary = "Delete a bootstrap token (requires bootstrap token admin)",
    params(("owner" = String, Path,)),
    responses(
        (status = 204, description = "deleted"),
        (status = 401, description = "missing or invalid service-jwt"),
        (status = 403, description = "subject not in TOKEN_SERVICE_BOOTSTRAP_TOKEN_ADMINS"),
        (status = 404, description = "not found"),
    ),
    security(("bearer_auth" = [])),
    tag = "admin"
)]
pub async fn handle_delete(
    State(state): State<TokenServerState>,
    headers: HeaderMap,
    principal: idevance_jwt_ctx::Principal,
    Path(owner): Path<String>,
) -> Result<StatusCode, (StatusCode, &'static str)> {
    let actor = bt::Actor::Service {
        subject: principal.user_id.clone(),
    };
    let request_id = request_id_from_headers(&headers);
    if let Err(denied) = require_bootstrap_token_admin(&state, &principal) {
        ops::audit_best_effort_denied(
            &state.db,
            &actor,
            &owner,
            AuditAction::Delete,
            &request_id,
            "permission denied",
        )
        .await;
        return Err(denied);
    }
    ops::delete(&state.db, &owner, &actor, &request_id).await
}

/// `/admin/bootstrap-tokens*` 路由（service-jwt 验签 + aud=token-service
/// 中间件，handler 内再过 Bootstrap Token 管理员清单门——AUTH-FIX1 双层
/// 防线）。这是**凭据发放面**——能 rotate 就等于能冒充任意服务。
pub fn routes(state: crate::TokenServerState) -> axum::Router {
    use axum::routing::{get, post};

    axum::Router::new()
        .route(
            "/admin/bootstrap-tokens",
            get(handle_list).post(handle_create),
        )
        .route(
            "/admin/bootstrap-tokens/{owner}",
            get(handle_get).delete(handle_delete),
        )
        .route(
            "/admin/bootstrap-tokens/{owner}/rotate",
            post(handle_rotate),
        )
        .route(
            "/admin/bootstrap-tokens/{owner}/status",
            axum::routing::put(handle_set_status),
        )
        .route_layer(axum::middleware::from_fn_with_state(
            state.clone(),
            idevance_authz::verify_aud_principal_middleware::<crate::TokenServerState>(
                "token-service",
            ),
        ))
        .with_state(state)
}
