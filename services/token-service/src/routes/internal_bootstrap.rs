//! LMMS Bootstrap provisioning 端点（WP-BS-01 / WP-01D）。
//!
//! IAM 平台初始化（Bootstrap）流程对 token-service 的内部调用面：
//!
//! | 路由 | 鉴权 | 语义 |
//! |---|---|---|
//! | `GET /internal/bootstrap/readiness` | service-jwt（`aud=token-service`） | 必需服务身份 + 必需系统 Grant 状态（无凭据材料） |
//! | `POST /internal/bootstrap/ensure-grants` | 同上 | 幂等补插缺失的 code-owned 系统 Grant（`system_managed = TRUE`） |
//!
//! 设计基线：docs/superpowers/specs/2026-11-28-bootstrap-concurrency-control-design.md
//! Q12——内部服务身份与授权关系**完全由 LMMS（本服务）定义**：必需集合
//! 直接取自 `service_jwt_grant::SYSTEM_GRANTS`（单一真相源），请求方
//! （iam-service）不传任何拓扑；响应不含任何凭据材料。
//!
//! 幂等键 = (owner, audience) 主键：重试 / 恢复不产生重复 Grant；已存在
//! 但被人工禁用的行**不覆盖**，作为 conflict 上报（fail-closed，与
//! `ensure_system_grants` "只补缺失行、不复活显式撤销授权" 语义一致）。
//! ensure-grants 的 Check/Insert/Verify 在**单个普通事务**内完成：
//! 任意一条失败整体回滚，不出现"第一条插入成功、第二条失败"的部分状态
//!（conflict 是正常业务结果，不触发回滚）。插入后的事务内 Verify 必须成立
//!（读回的行存在且 active），否则同样回滚、不上报成功。事务内不吞唯一
//! 约束冲突：并发窗口下本次请求失败，调用方重试即命中 Check-first 幂等。

use axum::{extract::State, http::StatusCode, routing::get, Json, Router};
use idevance_common_db::Transaction;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use crate::models::{bootstrap_token as bt, service_jwt_grant as grant};
use crate::TokenServerState;

/// 数据库错误 → 500（响应体为错误文本；grant 数据不含凭据材料）。
fn internal(e: sqlx::Error) -> (StatusCode, String) {
    (StatusCode::INTERNAL_SERVER_ERROR, e.to_string())
}

/// 必需服务身份状态（LMMS 内部清单 = SYSTEM_GRANTS owner 并集）。
#[derive(Debug, Serialize, ToSchema)]
pub struct InternalIdentityState {
    pub owner: String,
    pub exists: bool,
    pub status: Option<String>,
}

/// 必需系统 Grant 状态（无凭据材料）。
#[derive(Debug, Serialize, ToSchema)]
pub struct InternalGrantState {
    pub owner: String,
    pub audience: String,
    pub exists: bool,
    pub status: Option<String>,
    pub system_managed: Option<bool>,
}

/// GET /internal/bootstrap/readiness 响应。
#[derive(Debug, Serialize, ToSchema)]
pub struct ReadinessResponse {
    pub identities: Vec<InternalIdentityState>,
    pub grants: Vec<InternalGrantState>,
}

/// POST /internal/bootstrap/ensure-grants 响应。
#[derive(Debug, Serialize, ToSchema)]
pub struct EnsureGrantsResponse {
    /// ensure 后处于 active 的系统 Grant（含本次补插与既有）。
    pub ensured: Vec<InternalGrantState>,
    /// 已存在但被禁用的系统 Grant（不覆盖，fail-closed 上报）。
    pub conflicts: Vec<InternalGrantState>,
}

/// ensure-grants 请求体（预留；当前无参数——必需集合 code-owned）。
#[derive(Debug, Deserialize, ToSchema, Default)]
pub struct EnsureGrantsRequest {}

/// 已存在 grant 行的状态视图（owner / audience 取自行本身）。
fn existing_view(r: grant::ServiceJwtGrantRow) -> InternalGrantState {
    InternalGrantState {
        owner: r.owner,
        audience: r.audience,
        exists: true,
        status: Some(r.status),
        system_managed: Some(r.system_managed),
    }
}

fn grant_state(row: Option<grant::ServiceJwtGrantRow>) -> InternalGrantState {
    match row {
        Some(r) => existing_view(r),
        None => InternalGrantState {
            owner: String::new(),
            audience: String::new(),
            exists: false,
            status: None,
            system_managed: None,
        },
    }
}

async fn identity_state(
    pool: &crate::db::DbPool,
    owner: &str,
) -> Result<InternalIdentityState, (StatusCode, String)> {
    let row = bt::find_by_owner(pool, owner)
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    Ok(match row {
        Some(r) => InternalIdentityState {
            owner: r.owner,
            exists: true,
            status: Some(r.status),
        },
        None => InternalIdentityState {
            owner: owner.to_string(),
            exists: false,
            status: None,
        },
    })
}

#[utoipa::path(
    get,
    path = "/internal/bootstrap/readiness",
    responses(
        (status = 200, body = ReadinessResponse),
        (status = 500, description = "database error"),
    ),
    security(("bearer_auth" = [])),
    tag = "internal-bootstrap"
)]
pub async fn handle_readiness(
    State(state): State<TokenServerState>,
) -> Result<Json<ReadinessResponse>, (StatusCode, String)> {
    let pool = &state.db;

    // 必需身份：SYSTEM_GRANTS 的 owner 并集（LMMS 内部定义，请求不传）。
    let mut owners: Vec<&str> = grant::SYSTEM_GRANTS.iter().map(|(o, _)| *o).collect();
    owners.sort_unstable();
    owners.dedup();

    let mut identities = Vec::with_capacity(owners.len());
    for owner in owners {
        identities.push(identity_state(pool, owner).await?);
    }

    let mut grants = Vec::with_capacity(grant::SYSTEM_GRANTS.len());
    for (owner, audience) in grant::SYSTEM_GRANTS {
        let row = grant::find_by_owner_and_audience(pool, owner, audience)
            .await
            .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
        let mut g = grant_state(row);
        g.owner = (*owner).to_string();
        g.audience = (*audience).to_string();
        grants.push(g);
    }

    Ok(Json(ReadinessResponse { identities, grants }))
}

#[utoipa::path(
    post,
    path = "/internal/bootstrap/ensure-grants",
    request_body = EnsureGrantsRequest,
    responses(
        (status = 200, body = EnsureGrantsResponse),
        (status = 500, description = "database error"),
    ),
    security(("bearer_auth" = [])),
    tag = "internal-bootstrap"
)]
pub async fn handle_ensure_grants(
    State(state): State<TokenServerState>,
    Json(_req): Json<EnsureGrantsRequest>,
) -> Result<Json<EnsureGrantsResponse>, (StatusCode, String)> {
    // P2-01：整个 SYSTEM_GRANTS 集合的 Check/Insert/Verify 在同一普通事务
    // 内完成——任意一条检查、写入或 Verify 失败整体回滚，不留部分成功的
    // 数据。conflict（已存在但 disabled，不复活）是正常业务结果，不触发回滚。
    let mut tx = state.db.begin().await.map_err(internal)?;
    match ensure_all_grants(&mut tx).await {
        Ok(resp) => {
            // 全部 Grant 处理成功才提交。COMMIT 结果不明确时（连接中断等）
            // 不假定成败——下一次调用走同样的 Check-first 逻辑核实。
            tx.commit().await.map_err(internal)?;
            Ok(Json(resp))
        }
        Err(e) => {
            // 显式回滚，让回滚自身的错误进入日志；向上返回的仍是导致
            // 失败的原因。
            if let Err(rb) = tx.rollback().await {
                tracing::error!(
                    error = %rb,
                    "bootstrap ensure-grants: transaction rollback failed"
                );
            }
            Err(e)
        }
    }
}

/// 事务体：逐条 Check → 已存在则归类 / 不存在则 Insert + Verify。
async fn ensure_all_grants(
    tx: &mut Transaction<'_>,
) -> Result<EnsureGrantsResponse, (StatusCode, String)> {
    let mut ensured = Vec::with_capacity(grant::SYSTEM_GRANTS.len());
    let mut conflicts = Vec::new();

    for (owner, audience) in grant::SYSTEM_GRANTS {
        let existing = grant::find_by_owner_and_audience_in_tx(tx, owner, audience)
            .await
            .map_err(internal)?;
        let row = match existing {
            // 已存在：不产生任何写入（active 保持原样，非 active 不复活）。
            Some(row) => row,
            None => {
                // 幂等补插（主键唯一约束兜底并发竞态，system_managed=TRUE）。
                let inserted = grant::provision_system_grant_tx(tx, owner, audience)
                    .await
                    .map_err(internal)?;
                // 事务内 Verify：读回刚写入的行，必须存在且 active、插入恰
                // 1 行。不满足即本次批量操作失败、整体回滚——不把未经核实
                // 的写入上报为成功。
                let verified = grant::find_by_owner_and_audience_in_tx(tx, owner, audience)
                    .await
                    .map_err(internal)?;
                match verified {
                    Some(row) if inserted == 1 && row.status == "active" => row,
                    other => {
                        tracing::error!(
                            owner,
                            audience,
                            inserted,
                            verified_status = other
                                .as_ref()
                                .map(|r| r.status.as_str())
                                .unwrap_or("<missing>"),
                            "bootstrap ensure-grants: inserted grant failed in-transaction verification"
                        );
                        return Err((
                            StatusCode::INTERNAL_SERVER_ERROR,
                            format!(
                                "grant verify failed after insert: owner={owner} audience={audience}"
                            ),
                        ));
                    }
                }
            }
        };
        if row.status == "active" {
            ensured.push(existing_view(row));
        } else {
            conflicts.push(existing_view(row));
        }
    }

    Ok(EnsureGrantsResponse { ensured, conflicts })
}

pub fn routes(state: TokenServerState) -> Router {
    Router::new()
        .route("/internal/bootstrap/readiness", get(handle_readiness))
        .route(
            "/internal/bootstrap/ensure-grants",
            axum::routing::post(handle_ensure_grants),
        )
        .with_state(state)
}
