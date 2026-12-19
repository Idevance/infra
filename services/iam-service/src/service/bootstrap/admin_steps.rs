//! Bootstrap IAM 本地步骤（S01~S04）：默认租户校验 + 首管理员及其双角色
//! 绑定（WP-BOOTSTRAP-01 / SIMPLIFY）。
//!
//! Bootstrap 按**单实例、单请求、顺序执行**实现。每个 Step 遵循统一的
//! 简单业务语义：
//!
//! `Check（对象是否已存在）→ Insert（不存在时）→ Verify（核对关键属性）
//! → Commit → Persist Step Completed`
//!
//! - 单个数据库事务尽量短；跨服务调用（token-service）在事务之外
//!   （见 `token_steps`）。
//! - 对象已存在且属性一致 → 视为幂等恢复成功；属性不一致 → 报告冲突，
//!   **不得静默覆盖**；唯一约束兜底业务数据重复。
//! - 首管理员认领（`admin_user_id` 单值列 + V012 唯一索引）在 S02 事务
//!   内完成；S03/S04 按持久化的认领绑定（无凭据恢复：S02 完成后恢复
//!   请求无需重新提交凭据）。
//! - 数据库原生锁等待/语句超时（MySQL 1205、PG 55P03/57014）映射为
//!   可重试 `Timeout`（不写入 failed 状态）。

use chrono::Utc;
use idevance_common_db::{
    db_fetch_optional, db_tx_execute, db_tx_fetch_all, db_tx_fetch_optional, DbPool, Transaction,
};
use idevance_common_event::events::IamUserCreated;
use idevance_common_event::AnyTx;
use idevance_common_event::{Envelope, OutboxRepo};

use crate::dto::BootstrapRequest;
use crate::error::IamError;
use crate::state::AppState;

use super::executor;

/// 默认租户 id（V003 迁移预置；platform_admin / tenant_admin seed 角色
/// 都挂在 tenant 1，首管理员必须落在同一租户，符合既有数据模型）。
pub const DEFAULT_TENANT_ID: i64 = 1;
/// V005 预置的平台管理员角色 id。
pub const PLATFORM_ADMIN_ROLE_ID: &str = "role-platform-admin-seed";

/// Step 执行失败分类。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StepFailure {
    /// 对象已存在但关键属性不一致——报告冲突，不得覆盖。
    Conflict(String),
    /// 执行失败（稳定 slug 摘要，不含凭据 / 拓扑细节；等待人工恢复）。
    Failed(&'static str),
    /// 跨服务依赖不可用（可稍后恢复）。
    Dependency(&'static str),
    /// 数据库锁等待/语句超时（数据库原生超时）：**可重试**——事务已回滚、
    /// 无副作用；调用方返回 409，不写入 failed 状态。
    Timeout,
}

/// 首管理员凭据（来自当前 HTTP 请求，绝不持久化明文）。
#[derive(Debug, Clone)]
pub struct AdminCredentials {
    pub username: String,
    pub password: String,
    pub email: Option<String>,
    pub nickname: Option<String>,
}

impl AdminCredentials {
    /// 从请求体构造（仅当首管理员 Step 未完成时才要求完整凭据）。
    pub fn from_request(req: &BootstrapRequest) -> Result<Option<Self>, IamError> {
        let Some(username) = req.username.clone() else {
            return Err(IamError::BootstrapInvalidRequest);
        };
        let Some(password) = req.password.clone() else {
            return Err(IamError::BootstrapInvalidRequest);
        };
        let creds = Self {
            username,
            password,
            email: req.email.clone(),
            nickname: req.nickname.clone(),
        };
        creds
            .validate_fields()
            .map_err(|_| IamError::BootstrapInvalidRequest)?;
        Ok(Some(creds))
    }

    fn validate_fields(&self) -> Result<(), ()> {
        // username：字母数字下划线，3..=50。
        let u_ok = self.username.len() >= 3
            && self.username.len() <= 50
            && self
                .username
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_');
        if !u_ok {
            return Err(());
        }
        if self.password.len() < 8 || self.password.len() > 128 {
            return Err(());
        }
        if let Some(email) = &self.email {
            if email.len() > 255 || !email.contains('@') || email.contains(' ') {
                return Err(());
            }
        }
        if let Some(nickname) = &self.nickname {
            if nickname.is_empty() || nickname.len() > 100 {
                return Err(());
            }
        }
        Ok(())
    }
}

/// sqlx 错误 → 唯一约束冲突判定（MySQL 1062 / PG 23505）。
pub(crate) fn is_duplicate_key(e: &sqlx::Error) -> bool {
    match e {
        sqlx::Error::Database(db) => {
            matches!(db.code().as_deref(), Some("1062") | Some("23505"))
                || db.message().contains("Duplicate entry")
                || db.message().contains("unique constraint")
                || db.message().contains("duplicate key")
        }
        _ => false,
    }
}

/// 业务事务内的 sqlx 错误映射：数据库原生锁等待/语句超时 → `Timeout`
/// （可重试，不污染状态）；其余 → 稳定 slug 的 `Failed`。日志只含错误
/// 形态与阶段，不含 SQL 文本/凭据。
fn map_sql_err(e: &sqlx::Error, fallback: &'static str) -> StepFailure {
    if executor::is_lock_or_statement_timeout(e) {
        tracing::warn!(
            error_kind = "db_lock_or_statement_timeout",
            stage = "business_tx",
            "bootstrap business tx timed out on database lock or statement"
        );
        StepFailure::Timeout
    } else {
        tracing::error!(
            error_kind = "db_error",
            stage = "business_tx",
            "bootstrap business tx database error"
        );
        StepFailure::Failed(fallback)
    }
}

/// S02 成功结果：认领（或确认）的首管理员 user id。
#[derive(Debug, Clone)]
pub struct FirstAdminOutcome {
    pub user_id: String,
}

/// S02/S03/S04 事务体结果。
enum AdminTxOutcome {
    Done(String),
    Conflict(String),
    Failed(&'static str),
    Timeout,
}

impl From<StepFailure> for AdminTxOutcome {
    fn from(f: StepFailure) -> Self {
        match f {
            StepFailure::Conflict(m) => AdminTxOutcome::Conflict(m),
            StepFailure::Failed(c) => AdminTxOutcome::Failed(c),
            StepFailure::Dependency(c) => AdminTxOutcome::Failed(c),
            StepFailure::Timeout => AdminTxOutcome::Timeout,
        }
    }
}

/// 事务收尾：按结果提交/回滚。Done→COMMIT；其余→显式 ROLLBACK。
async fn finish_admin_tx(
    tx: Transaction<'_>,
    outcome: AdminTxOutcome,
) -> Result<String, StepFailure> {
    match outcome {
        AdminTxOutcome::Done(user_id) => match tx.commit().await {
            Ok(()) => Ok(user_id),
            Err(e) => {
                tracing::error!(error = %e, "bootstrap business tx commit failed");
                Err(StepFailure::Failed("business tx commit failed"))
            }
        },
        AdminTxOutcome::Conflict(msg) => {
            let _ = tx.rollback().await;
            Err(StepFailure::Conflict(msg))
        }
        AdminTxOutcome::Failed(code) => {
            let _ = tx.rollback().await;
            Err(StepFailure::Failed(code))
        }
        AdminTxOutcome::Timeout => {
            let _ = tx.rollback().await;
            Err(StepFailure::Timeout)
        }
    }
}

// ── S01：默认租户存在性校验（Check-only，无业务写入 → 无需事务边界）──────

pub async fn run_default_tenant(pool: &DbPool) -> Result<(), StepFailure> {
    let row: Option<(String,)> = db_fetch_optional!(
        pool,
        (String,),
        "SELECT status FROM iam_tenants WHERE id = ?",
        DEFAULT_TENANT_ID
    )
    .map_err(|_| StepFailure::Failed("tenant_check_db_error"))?;
    match row {
        Some((status,)) if status == "active" => Ok(()),
        Some((status,)) => Err(StepFailure::Conflict(format!(
            "default tenant status is {status}"
        ))),
        None => Err(StepFailure::Failed("default tenant missing")),
    }
}

// ── S02：首管理员用户创建（单事务：Check→Insert→claim→Verify）────────────

pub async fn run_first_admin_user(
    state: &AppState,
    request_id: i64,
    creds: &AdminCredentials,
) -> Result<FirstAdminOutcome, StepFailure> {
    // 哈希在事务外预计算（argon2 慢，不占 DB 事务时长）。
    let password_hash = idevance_common_crypto::password::hash(&creds.password)
        .map_err(|_| StepFailure::Failed("password_hash_error"))?;
    let salt = nanoid::nanoid!(32);
    let nickname = creds
        .nickname
        .clone()
        .unwrap_or_else(|| creds.username.clone());

    let mut tx = state
        .db
        .begin()
        .await
        .map_err(|_| StepFailure::Failed("admin tx begin failed"))?;
    let outcome = first_admin_body(
        &mut tx,
        state,
        request_id,
        creds,
        &password_hash,
        &salt,
        &nickname,
    )
    .await;
    finish_admin_tx(tx, outcome)
        .await
        .map(|user_id| FirstAdminOutcome { user_id })
}

/// S02 共享业务体（方言占位符由 `db_tx_*!` 宏按方言渲染）。
async fn first_admin_body(
    tx: &mut Transaction<'_>,
    state: &AppState,
    request_id: i64,
    creds: &AdminCredentials,
    password_hash: &str,
    salt: &str,
    nickname: &str,
) -> AdminTxOutcome {
    let now = Utc::now();

    // ── 分支 A：admin_user_id 已认领（S02 完成但状态未持久化的恢复，
    //    或历史数据）——凭据必须匹配已认领身份，不一致 → fail-closed。
    let claimed: Option<(Option<String>,)> = match db_tx_fetch_optional!(
        tx,
        (Option<String>,),
        "SELECT admin_user_id FROM iam_bootstrap_init_requests WHERE id = ?",
        request_id
    ) {
        Ok(v) => v,
        Err(e) => return AdminTxOutcome::from(map_sql_err(&e, "admin_check_db_error")),
    };
    if let Some((Some(claimed_id),)) = claimed {
        return claimed_admin_check(tx, creds, &claimed_id).await;
    }

    // ── Check：同名用户已存在 → 核对密码（不覆盖；幂等恢复）。
    let existing: Option<(String, String)> = match db_tx_fetch_optional!(
        tx,
        (String, String),
        "SELECT id, password_hash FROM iam_users WHERE username = ? AND tenant_id = ? AND deleted_at IS NULL",
        &creds.username,
        DEFAULT_TENANT_ID
    ) {
        Ok(v) => v,
        Err(e) => return AdminTxOutcome::from(map_sql_err(&e, "admin_check_db_error")),
    };
    if let Some((existing_id, existing_hash)) = existing {
        let ok = match idevance_common_crypto::password::verify(&creds.password, &existing_hash) {
            Ok(v) => v,
            Err(_) => return AdminTxOutcome::Failed("password_verify_error"),
        };
        if !ok {
            return AdminTxOutcome::Conflict("admin username already taken".into());
        }
        // 幂等恢复：同名+密码验证通过 → 补认领（密码只有部署者知道，
        // 验证通过即归属确认）。
        if executor::claim_admin_in_tx(tx, request_id, &existing_id, now)
            .await
            .unwrap_or(false)
        {
            return AdminTxOutcome::Done(existing_id);
        }
        return AdminTxOutcome::Conflict("admin claim conflict; manual recovery required".into());
    }

    // 平台非空保护：已有其他用户 → 冲突（Bootstrap 首管理员要求空表）。
    let count_rows: Vec<(i64,)> = match db_tx_fetch_all!(
        tx,
        (i64,),
        "SELECT COUNT(*) FROM iam_users WHERE deleted_at IS NULL"
    ) {
        Ok(v) => v,
        Err(e) => return AdminTxOutcome::from(map_sql_err(&e, "admin_count_db_error")),
    };
    if count_rows.first().map(|(c,)| *c).unwrap_or(1) > 0 {
        return AdminTxOutcome::Conflict(
            "platform already has users; bootstrap admin requires an empty user table".into(),
        );
    }

    // Insert：新用户行（id 由 nanoid 生成；username 唯一约束兜底）。
    let user_id = nanoid::nanoid!();
    if let Err(e) = db_tx_execute!(
        tx,
        "INSERT INTO iam_users (id, tenant_id, username, password_hash, salt, nickname, email, phone, avatar, status, email_verified, phone_verified, created_at, updated_at) \
         VALUES (?, ?, ?, ?, ?, ?, ?, NULL, NULL, 'active', false, false, NOW(), NOW())",
        &user_id,
        DEFAULT_TENANT_ID,
        &creds.username,
        password_hash,
        salt,
        nickname,
        creds.email.as_deref()
    ) {
        if is_duplicate_key(&e) {
            return AdminTxOutcome::Conflict("admin username already taken".into());
        }
        tracing::error!(error = %e, "bootstrap admin insert failed");
        return AdminTxOutcome::Failed("admin insert failed");
    }

    // IamUserCreated outbox（同事务）。
    let mut envelope = Envelope::new(
        "iam-service",
        IamUserCreated {
            user_id: user_id.clone(),
            username: creds.username.clone(),
            email: creds.email.clone(),
            org_unit_id: None,
        },
    )
    .with_tenant_id(DEFAULT_TENANT_ID.to_string());
    let mut any_tx = match tx {
        #[cfg(feature = "mysql")]
        Transaction::Mysql(t) => AnyTx::Mysql(t),
        #[cfg(feature = "postgres")]
        Transaction::Postgres(t) => AnyTx::Postgres(t),
        #[allow(unreachable_patterns)]
        _ => return AdminTxOutcome::Failed("dialect not enabled"),
    };
    if let Err(e) = state.outbox_repo.enqueue(&mut any_tx, &mut envelope).await {
        tracing::error!(error = %e, "bootstrap user-created outbox failed");
        return AdminTxOutcome::Failed("admin outbox failed");
    }

    // 原子认领（`admin_user_id IS NULL` 条件兜底恢复路径）。
    if !executor::claim_admin_in_tx(tx, request_id, &user_id, now)
        .await
        .unwrap_or(false)
    {
        return AdminTxOutcome::Conflict("admin claim conflict; manual recovery required".into());
    }

    // Verify：回读并核对凭据属性（密码哈希匹配）。
    let stored: Option<(String,)> = match db_tx_fetch_optional!(
        tx,
        (String,),
        "SELECT password_hash FROM iam_users WHERE id = ? AND deleted_at IS NULL",
        &user_id
    ) {
        Ok(v) => v,
        Err(e) => return AdminTxOutcome::from(map_sql_err(&e, "admin_recheck_db_error")),
    };
    let Some((stored_hash,)) = stored else {
        return AdminTxOutcome::Failed("admin row missing after insert");
    };
    let ok = match idevance_common_crypto::password::verify(&creds.password, &stored_hash) {
        Ok(v) => v,
        Err(_) => return AdminTxOutcome::Failed("password_verify_error"),
    };
    if !ok {
        return AdminTxOutcome::Failed("admin verify failed");
    }
    AdminTxOutcome::Done(user_id)
}

/// 已认领分支：恢复者提交的凭据必须匹配已认领身份。
async fn claimed_admin_check(
    tx: &mut Transaction<'_>,
    creds: &AdminCredentials,
    claimed_id: &str,
) -> AdminTxOutcome {
    let rows: Option<(String, String)> = match db_tx_fetch_optional!(
        tx,
        (String, String),
        "SELECT username, password_hash FROM iam_users WHERE id = ? AND deleted_at IS NULL",
        claimed_id
    ) {
        Ok(v) => v,
        Err(e) => return AdminTxOutcome::from(map_sql_err(&e, "admin_check_db_error")),
    };
    let Some((username, hash)) = rows else {
        // 认领的用户已被删除：fail-closed，不自动重建替代用户。
        return AdminTxOutcome::Conflict(
            "claimed admin user missing; manual recovery required".into(),
        );
    };
    if username != creds.username {
        // 已有管理员身份不允许被另一个用户名静默替换。
        return AdminTxOutcome::Conflict(
            "admin identity already claimed by a different username".into(),
        );
    }
    let ok = match idevance_common_crypto::password::verify(&creds.password, &hash) {
        Ok(v) => v,
        Err(_) => return AdminTxOutcome::Failed("password_verify_error"),
    };
    if ok {
        AdminTxOutcome::Done(claimed_id.to_string())
    } else {
        AdminTxOutcome::Conflict("admin username already taken".into())
    }
}

// ── S03 / S04：首管理员角色绑定（按认领的 admin_user_id，无凭据）─────────

pub async fn run_admin_platform_role(state: &AppState, request_id: i64) -> Result<(), StepFailure> {
    // Check：seed 角色必须存在且 active（被人工禁用 → 冲突不覆盖）。
    // 角色存在性是只读 Check；绑定写入走事务协议。
    let row: Option<(String,)> = db_fetch_optional!(
        state.db,
        (String,),
        "SELECT status FROM iam_roles WHERE id = ? AND deleted_at IS NULL",
        PLATFORM_ADMIN_ROLE_ID
    )
    .map_err(|_| StepFailure::Failed("role_check_db_error"))?;
    match row {
        Some((status,)) if status == "active" => {
            bind_admin_role(state, request_id, PLATFORM_ADMIN_ROLE_ID).await
        }
        Some(_) => Err(StepFailure::Conflict(
            "platform_admin role is disabled".into(),
        )),
        None => Err(StepFailure::Failed("platform_admin role missing")),
    }
}

pub async fn run_admin_tenant_role(state: &AppState, request_id: i64) -> Result<(), StepFailure> {
    // Check：tenant_admin 为 V003 播种的 (tenant 1) 全局共享角色。
    let row: Option<(String,)> = db_fetch_optional!(
        state.db,
        (String,),
        "SELECT id FROM iam_roles WHERE tenant_id = ? AND code = 'tenant_admin' AND deleted_at IS NULL LIMIT 1",
        DEFAULT_TENANT_ID
    )
    .map_err(|_| StepFailure::Failed("role_check_db_error"))?;
    let Some((role_id,)) = row else {
        return Err(StepFailure::Failed("tenant_admin role missing"));
    };
    bind_admin_role(state, request_id, &role_id).await
}

/// 绑定事务：解析认领管理员（fail-closed）→ Check 用户存在/绑定存在 →
/// INSERT 绑定 + role_assigned outbox → COMMIT。
async fn bind_admin_role(
    state: &AppState,
    request_id: i64,
    role_id: &str,
) -> Result<(), StepFailure> {
    let mut tx = state
        .db
        .begin()
        .await
        .map_err(|_| StepFailure::Failed("binding tx begin failed"))?;
    let outcome = binding_body(&mut tx, state, request_id, role_id).await;
    match outcome {
        AdminTxOutcome::Done(_) => match tx.commit().await {
            Ok(()) => Ok(()),
            Err(e) => {
                tracing::error!(error = %e, "bootstrap binding tx commit failed");
                Err(StepFailure::Failed("binding tx commit failed"))
            }
        },
        other => match finish_admin_tx(tx, other).await {
            Ok(_) => Ok(()),
            Err(f) => Err(f),
        },
    }
}

async fn binding_body(
    tx: &mut Transaction<'_>,
    state: &AppState,
    request_id: i64,
    role_id: &str,
) -> AdminTxOutcome {
    // 解析认领的首管理员：列缺失 → fail-closed（不猜测身份）。
    let claimed: Option<(Option<String>,)> = match db_tx_fetch_optional!(
        tx,
        (Option<String>,),
        "SELECT admin_user_id FROM iam_bootstrap_init_requests WHERE id = ?",
        request_id
    ) {
        Ok(v) => v,
        Err(e) => return AdminTxOutcome::from(map_sql_err(&e, "binding_check_db_error")),
    };
    let Some((Some(user_id),)) = claimed else {
        return AdminTxOutcome::Conflict(
            "admin claim missing for role binding; manual recovery required".into(),
        );
    };

    // Check：绑定目标用户必须存在且未删除（fail-closed，不自动重建）。
    let exists: Option<(String,)> = match db_tx_fetch_optional!(
        tx,
        (String,),
        "SELECT id FROM iam_users WHERE id = ? AND deleted_at IS NULL",
        &user_id
    ) {
        Ok(v) => v,
        Err(e) => return AdminTxOutcome::from(map_sql_err(&e, "binding_check_db_error")),
    };
    if exists.is_none() {
        // 认领的管理员被人工删除：fail-closed（需人工恢复，不自动重建）。
        return AdminTxOutcome::Conflict(
            "claimed admin user missing; manual recovery required".into(),
        );
    }

    // Check：已绑定 → 幂等完成。
    let bound: Vec<(i64,)> = match db_tx_fetch_all!(
        tx,
        (i64,),
        "SELECT COUNT(*) FROM iam_user_roles WHERE user_id = ? AND role_id = ?",
        &user_id,
        role_id
    ) {
        Ok(v) => v,
        Err(e) => return AdminTxOutcome::from(map_sql_err(&e, "binding_check_db_error")),
    };
    if bound.first().map(|(c,)| *c).unwrap_or(1) > 0 {
        return AdminTxOutcome::Done(user_id.clone());
    }

    // Insert 绑定（PK (user_id, role_id) 唯一约束兜底重复绑定）。
    if let Err(e) = db_tx_execute!(
        tx,
        "INSERT INTO iam_user_roles (user_id, role_id, created_at) VALUES (?, ?, NOW())",
        &user_id,
        role_id
    ) {
        if is_duplicate_key(&e) {
            return AdminTxOutcome::Done(user_id);
        }
        tracing::error!(error = %e, "bootstrap binding insert failed");
        return AdminTxOutcome::Failed("binding insert failed");
    }

    // role_assigned outbox（同事务，consumer 刷新 perm_epoch）。
    let ts = chrono::Utc::now().timestamp();
    let mut any_tx = match tx {
        #[cfg(feature = "mysql")]
        Transaction::Mysql(t) => AnyTx::Mysql(t),
        #[cfg(feature = "postgres")]
        Transaction::Postgres(t) => AnyTx::Postgres(t),
        #[allow(unreachable_patterns)]
        _ => return AdminTxOutcome::Failed("dialect not enabled"),
    };
    if let Err(e) = emit_role_assigned(state, &mut any_tx, &user_id, role_id, ts).await {
        tracing::error!(error = %e, "bootstrap role_assigned outbox failed");
        return AdminTxOutcome::Failed("binding outbox failed");
    }
    AdminTxOutcome::Done(user_id)
}

/// role_assigned outbox 事件（绑定与事件同事务，consumer 据此刷新
/// perm_epoch —— 与 user_svc.create 初始绑定路径保持一致）。
async fn emit_role_assigned(
    state: &AppState,
    tx: &mut AnyTx<'_, '_>,
    user_id: &str,
    role_id: &str,
    ts: i64,
) -> Result<(), IamError> {
    crate::service::membership_event::enqueue_role_assigned(
        tx,
        state.outbox_repo.as_ref(),
        user_id,
        role_id,
        DEFAULT_TENANT_ID,
        None,
        ts,
    )
    .await
}

// ── 恢复判定辅助 ────────────────────────────────────────────────────────

/// 首管理员凭据是否必填（S02 未完成 → 必须重新提交；完成 → 不需要——
/// S03/S04 按持久化的 admin_user_id 绑定，与凭据无关）。
pub fn credentials_needed(first_admin_completed: bool) -> bool {
    !first_admin_completed
}

// 引用点：模块级引用保持公开符号被使用。
pub use super::steps::STEP_FIRST_ADMIN_USER as FIRST_ADMIN_STEP_KEY;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn admin_credentials_reject_short_password() {
        let req = BootstrapRequest {
            username: Some("admin".into()),
            password: Some("short".into()),
            email: None,
            nickname: None,
        };
        assert!(AdminCredentials::from_request(&req).is_err());
    }

    #[test]
    fn admin_credentials_reject_bad_username() {
        let req = BootstrapRequest {
            username: Some("bad name!".into()),
            password: Some("LongEnough1!".into()),
            email: None,
            nickname: None,
        };
        assert!(AdminCredentials::from_request(&req).is_err());
    }

    #[test]
    fn admin_credentials_reject_missing_fields() {
        let req = BootstrapRequest {
            username: None,
            password: Some("LongEnough1!".into()),
            email: None,
            nickname: None,
        };
        assert!(AdminCredentials::from_request(&req).is_err());
    }

    #[test]
    fn admin_credentials_accept_valid_input() {
        let req = BootstrapRequest {
            username: Some("admin".into()),
            password: Some("LongEnough1!".into()),
            email: Some("a@b.c".into()),
            nickname: None,
        };
        let creds = AdminCredentials::from_request(&req).expect("valid");
        let creds = creds.expect("some credentials");
        assert_eq!(creds.username, "admin");
        assert_eq!(creds.nickname, None);
    }

    #[test]
    fn credentials_needed_semantics() {
        assert!(credentials_needed(false));
        assert!(!credentials_needed(true));
    }
}
