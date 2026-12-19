//! Bootstrap 状态持久化（WP-BOOTSTRAP-01 / SIMPLIFY）。
//!
//! Bootstrap 按**单实例、单请求、顺序执行**实现——不做并发请求仲裁、
//! 不做多实例执行权争抢、不做应用层事务强制终止。本文件只提供状态
//! 读取与持久化的最小组件：
//!
//! - [`fetch_latest_request`]：读取最新初始化记录（单实例语义下至多
//!   一条活动记录）。
//! - [`persist_step_progress`]：Step 进行中/完成状态的持久化（幂等
//!   恢复的根基）。
//! - [`mark_step_failed`]：步骤失败时记录总状态 failed 与安全错误摘要，
//!   等待用户显式恢复。
//! - [`mark_completed`]：全部步骤完成后标记总状态 completed（此后
//!   Bootstrap API 永久 404）。
//! - [`claim_admin_in_tx`]：S02 业务事务内认领首管理员 user id
//!   （`admin_user_id` 单值列 + V012 唯一索引兜底唯一）。
//! - [`claimed_admin_user_id`]：S03/S04 无凭据恢复读取认领的管理员。
//! - [`is_lock_or_statement_timeout`]：数据库原生锁等待/语句超时
//!   （MySQL 1205、PG 55P03/57014）分类——映射为可重试 409。

use chrono::{DateTime, Utc};
use idevance_common_db::{db_execute, db_fetch_optional, db_tx_execute, DbPool, Transaction};
use serde_json::Value;
use sqlx::Error;

/// 初始化记录行（status / steps / admin_user_id）。
#[derive(Debug, sqlx::FromRow)]
pub struct RequestRow {
    pub id: i64,
    pub status: String,
    pub steps: Option<Value>,
    pub admin_user_id: Option<String>,
}

/// 读取最新一条初始化记录（按 id 降序——单实例语义下至多一条活动记录）。
pub async fn fetch_latest_request(pool: &DbPool) -> Result<Option<RequestRow>, Error> {
    db_fetch_optional!(
        pool,
        RequestRow,
        "SELECT id, status, steps, admin_user_id \
         FROM iam_bootstrap_init_requests ORDER BY id DESC LIMIT 1"
    )
}

/// 创建一条新的初始化记录（status='running'），返回其 id。
/// 方言分支：MySQL 的 LAST_INSERT_ID 与 INSERT 必须同连接（同事务）；
/// PG 用 RETURNING。
pub async fn create_request(pool: &DbPool) -> Result<i64, Error> {
    match pool {
        #[cfg(feature = "mysql")]
        DbPool::Mysql(p) => {
            let mut tx = p.begin().await?;
            sqlx::query(
                "INSERT INTO iam_bootstrap_init_requests (status, started_at, updated_at) VALUES ('running', NOW(6), NOW(6))",
            )
            .execute(&mut *tx)
            .await?;
            let (id,): (u64,) = sqlx::query_as("SELECT LAST_INSERT_ID()")
                .fetch_one(&mut *tx)
                .await?;
            tx.commit().await?;
            i64::try_from(id)
                .map_err(|_| Error::Configuration("bootstrap request id overflow".into()))
        }
        #[cfg(feature = "postgres")]
        DbPool::Postgres(p) => {
            let (id,): (i64,) = sqlx::query_as(
                "INSERT INTO iam_bootstrap_init_requests (status, started_at, updated_at) VALUES ('running', NOW(), NOW()) RETURNING id",
            )
            .fetch_one(p)
            .await?;
            Ok(id)
        }
        #[allow(unreachable_patterns)]
        _ => Err(Error::Configuration(
            "bootstrap: dialect not enabled".into(),
        )),
    }
}

/// 按 id 读取初始化记录（恢复与测试路径）。
pub async fn fetch_request(pool: &DbPool, id: i64) -> Result<Option<RequestRow>, Error> {
    db_fetch_optional!(
        pool,
        RequestRow,
        "SELECT id, status, steps, admin_user_id FROM iam_bootstrap_init_requests WHERE id = ?",
        id
    )
}

/// 持久化步骤状态（Step 完成后立即调用；恢复的根基）。返回受影响行数。
pub async fn persist_step_progress(
    pool: &DbPool,
    request_id: i64,
    steps: &Value,
    now: DateTime<Utc>,
) -> Result<u64, Error> {
    let n = db_execute!(
        pool,
        "UPDATE iam_bootstrap_init_requests SET steps = ?, status = 'running', last_error = NULL, updated_at = ? \
         WHERE id = ? AND status IN ('running', 'failed')",
        steps,
        now,
        request_id
    )?;
    Ok(n)
}

/// 标记步骤失败：总状态 failed + 安全错误摘要（等用户显式恢复）。
pub async fn mark_step_failed(
    pool: &DbPool,
    request_id: i64,
    steps: &Value,
    error_summary: &str,
    now: DateTime<Utc>,
) -> Result<u64, Error> {
    let summary = truncate_summary(error_summary);
    let n = db_execute!(
        pool,
        "UPDATE iam_bootstrap_init_requests \
         SET steps = ?, status = 'failed', last_error = ?, updated_at = ? \
         WHERE id = ?",
        steps,
        summary,
        now,
        request_id
    )?;
    Ok(n)
}
/// 全部步骤完成 → 总状态 completed（唯一完成入口；调用方必须先用
/// `StepsState::all_completed()` 证实全部完成）。
pub async fn mark_completed(
    pool: &DbPool,
    request_id: i64,
    steps: &Value,
    now: DateTime<Utc>,
) -> Result<u64, Error> {
    let n = db_execute!(
        pool,
        "UPDATE iam_bootstrap_init_requests \
         SET steps = ?, status = 'completed', finished_at = ?, updated_at = ? \
         WHERE id = ?",
        steps,
        now,
        now,
        request_id
    )?;
    Ok(n)
}

/// S02 业务事务内认领首管理员（`admin_user_id` 单值列；V012 唯一索引
/// 兜底唯一）。返回 false = 已被认领（恢复路径的已认领分支）。
pub async fn claim_admin_in_tx(
    tx: &mut Transaction<'_>,
    request_id: i64,
    user_id: &str,
    now: DateTime<Utc>,
) -> Result<bool, Error> {
    let n = db_tx_execute!(
        tx,
        "UPDATE iam_bootstrap_init_requests SET admin_user_id = ?, updated_at = ? \
         WHERE id = ? AND admin_user_id IS NULL",
        user_id,
        now,
        request_id
    )?;
    Ok(n == 1)
}

/// 读取认领的首管理员 user id（S03/S04 无凭据恢复）。
pub async fn claimed_admin_user_id(
    pool: &DbPool,
    request_id: i64,
) -> Result<Option<String>, Error> {
    let row: Option<(Option<String>,)> = db_fetch_optional!(
        pool,
        (Option<String>,),
        "SELECT admin_user_id FROM iam_bootstrap_init_requests WHERE id = ?",
        request_id
    )?;
    Ok(row.and_then(|(v,)| v))
}

/// 判定数据库错误是否为锁等待/语句超时（数据库原生超时仍映射为可重试
/// 409；与业务失败区分）。
pub fn is_lock_or_statement_timeout(e: &Error) -> bool {
    match e {
        Error::Database(db) => {
            let code_owned = db.code();
            let code = code_owned.as_deref().unwrap_or("");
            let msg = db.message();
            // PG：55P03 lock_not_available（lock_timeout）、57014 query_canceled
            //（statement_timeout）；MySQL：1205 ER_LOCK_WAIT_TIMEOUT。
            matches!(code, "55P03" | "57014" | "1205")
                || msg.contains("lock wait timeout")
                || msg.contains("Lock wait timeout")
                || msg.contains("statement timeout")
                || msg.contains("canceling statement due to statement timeout")
        }
        _ => false,
    }
}

/// last_error 列截断（列宽 255；摘要只含错误码与步骤 key，安全）。
fn truncate_summary(s: &str) -> String {
    s.chars().take(200).collect()
}

/// 本 IAM 实例标识（仅用于运维观测日志）。
pub fn instance_id() -> String {
    let hostname = std::env::var("HOSTNAME").unwrap_or_else(|_| "iam".to_string());
    format!("{hostname}#{}", std::process::id())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn instance_id_format() {
        let id = instance_id();
        assert!(!id.is_empty());
        assert!(id.contains('#'));
    }

    #[test]
    fn truncate_summary_bounds() {
        let long = "x".repeat(500);
        assert_eq!(truncate_summary(&long).chars().count(), 200);
    }

    #[test]
    fn lock_timeout_classification_rejects_non_db_errors() {
        assert!(!is_lock_or_statement_timeout(&Error::Configuration(
            "x".into()
        )));
    }
}
