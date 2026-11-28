//! Bootstrap 执行权：数据库原子 claim + owner/epoch fencing + 租约。
//!
//! 设计基线 Q5：请求仲裁（gate 选胜者）与执行权是两个机制。执行权通过
//! 数据库原子条件更新取得，`execution_epoch` 每次成功 claim 递增，作为
//! fencing token——所有步骤状态写入都必须携带 owner+epoch 条件，旧执行
//! 者在执行权被重新授予后无法继续写入。
//!
//! 不使用进程本地锁 / Mutex：跨实例互斥只由数据库保证。
//!
//! # 锁等待有界化（WP-BOOTSTRAP-01-R2 / R2-01）
//!
//! 所有 Bootstrap 事务都在**获取任何行锁之前**设置数据库级超时：
//!
//! - PostgreSQL（事务级，随事务结束自动失效，不污染其他连接）：
//!   `SET LOCAL lock_timeout = '5s'` + `SET LOCAL statement_timeout = '10s'`。
//!   超时错误 SQLSTATE：`55P03`（lock_not_available）/ `57014`（query_canceled）。
//! - MySQL（会话级，事务结束前显式恢复 DEFAULT，避免残留到池内其他业务）：
//!   `SET innodb_lock_wait_timeout = 5`。超时错误：`1205`（ER_LOCK_WAIT_TIMEOUT）。
//!   MySQL 无事务级 statement timeout；事务**总时长**由 watchdog 强制
//!   （`TX_TOTAL_TIMEOUT_SECS`，超时从另一连接 `KILL CONNECTION` 数据库端
//!   终止并回滚——见 `super::guard` 模块 doc 与 `BoundedTx`）。
//!
//! # 事务生命周期（WP-BOOTSTRAP-01-R3 / R3-01+R3-02）
//!
//! MySQL 会话级变量不随 COMMIT/ROLLBACK 还原：所有 Bootstrap 事务必须经
//! [`super::guard::BoundedTx`] 构造（BEGIN → 锁前超时 → watchdog → 统一
//! 收尾：restore 成功才提交、恢复失败淘汰连接、Drop 兜底清理）。本文件
//! 的 `bounded_exec!`（池级短事务：claim / 续租 / fencing 写）已接入守卫；
//! gate 准入/关闭与 S02~S04 业务事务同守卫。
//!
//! 超时后的行为：事务回滚（`in_bounded_tx` 显式 rollback，无部分提交），
//! 错误映射为**可重试**的 409 Conflict（`IamError::BootstrapConflict`），
//! 不写入 failed 状态、不影响 completed 判定——用户再次访问同一 Bootstrap
//! URL 即可重新竞争执行权（设计 Q7/Q8）。

use chrono::{DateTime, Duration, Utc};
use digua_common_db::{
    db_fetch_optional, db_tx_execute, db_tx_fetch_optional, DbPool, Transaction,
};
use serde_json::Value;
use sqlx::Error;

use super::gate::tx_now;

/// 执行租约时长（秒）。步骤失败时主动释放（Q7：释放或等待到期二选一，
/// 本实现选择主动释放以便用户立即恢复）。
pub const LEASE_SECS: i64 = 90;

/// Bootstrap 事务的锁等待上限（秒）。
///
/// - PostgreSQL：`SET LOCAL lock_timeout`（事务级）。
/// - MySQL：`SET innodb_lock_wait_timeout`（会话级，事务结束前恢复 DEFAULT）。
///
/// 取值依据：Bootstrap 事务都是固定短语句序列，正常锁竞争（与旧执行者
/// 的业务事务/claim 竞争同一 request 行）持锁为毫秒级；5s 足够覆盖正常
/// 竞争又让用户快速得到可重试错误，而不是无限等待。
pub const LOCK_WAIT_TIMEOUT_SECS: u64 = 5;

/// PostgreSQL 单语句执行上限（秒；`SET LOCAL statement_timeout`）。
/// MySQL 无事务级等价物——其事务总时长由 watchdog `KILL CONNECTION`
/// 数据库端强制（`guard::TX_TOTAL_TIMEOUT_SECS`）。
pub const STATEMENT_TIMEOUT_SECS: u64 = 10;

/// 当前执行权句柄（fencing 三元组）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExecutionHandle {
    pub request_id: i64,
    pub owner: String,
    pub epoch: i64,
}

/// 胜出请求行（steps JSON / 执行权字段）。
#[derive(Debug, sqlx::FromRow)]
pub struct RequestRow {
    pub id: i64,
    pub status: String,
    pub steps: Option<Value>,
    pub execution_owner: Option<String>,
    pub execution_epoch: i64,
    pub lease_expires_at: Option<DateTime<Utc>>,
    pub last_error: Option<String>,
}

/// 业务事务内 `FOR UPDATE` 锁定 request 行后的校验结果。
#[derive(Debug, Clone)]
pub struct VerifiedRow {
    pub admin_user_id: Option<String>,
}

/// 业务事务内的执行权校验失败原因（摘要不含敏感信息）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VerifyFailure {
    /// 行不存在（记录被删除）。
    Missing,
    /// owner 不匹配（另一实例持有执行权）。
    OwnerMismatch,
    /// epoch 不匹配（执行权已被重新授予——旧执行者被 fencing）。
    EpochMismatch,
    /// 总状态不允许执行（completed / rejected / collecting / selected）。
    StatusNotAllowed(String),
    /// 租约已过期（执行者异常延迟；等待显式恢复重新 claim）。
    LeaseExpired,
}

/// 按 id 读取请求记录。
pub async fn fetch_request(pool: &DbPool, id: i64) -> Result<Option<RequestRow>, Error> {
    db_fetch_optional!(
        pool,
        RequestRow,
        "SELECT id, status, steps, execution_owner, execution_epoch, lease_expires_at, last_error \
         FROM iam_bootstrap_init_requests WHERE id = ?",
        id
    )
}

/// 在 Bootstrap 事务内设置数据库级超时（R2-01）。
///
/// **必须在事务内任何锁获取语句之前调用**——`SET LOCAL` / 会话变量只影响
/// 其后获取的锁与语句。双方言适配：
///
/// - PG：`SET LOCAL lock_timeout = '<N>s'` + `SET LOCAL statement_timeout =
///   '<N>s'`——事务级，随 COMMIT/ROLLBACK 自动失效，不污染连接池其他业务；
/// - MySQL：`SET innodb_lock_wait_timeout = <N>`——会话级立即生效且对目标
///   事务生效；还原责任由 [`super::guard::BoundedTx`] 统一承担（成功路径
///   提交前恢复、恢复失败淘汰连接、早退路径 Drop 兜底），调用方不得手动
///   `pool.begin()`。
///
/// 超时值来自代码常量（无外部输入），SET 语句不含可注入参数。
pub async fn apply_bounded_timeouts(tx: &mut Transaction<'_>) -> Result<(), Error> {
    match tx {
        #[cfg(feature = "postgres")]
        Transaction::Postgres(_) => {
            let sql = format!(
                "SET LOCAL lock_timeout = '{LOCK_WAIT_TIMEOUT_SECS}s'; \
                 SET LOCAL statement_timeout = '{STATEMENT_TIMEOUT_SECS}s'"
            );
            // 两条 SET 逐条执行（迁移执行器之外的常规语句路径）。
            for stmt in sql.split(';') {
                let s = stmt.trim();
                if s.is_empty() {
                    continue;
                }
                sqlx::query(s).execute(&mut **tx_as_pg(tx)).await?;
            }
            Ok(())
        }
        #[cfg(feature = "mysql")]
        Transaction::Mysql(_) => {
            let sql = format!("SET innodb_lock_wait_timeout = {LOCK_WAIT_TIMEOUT_SECS}");
            sqlx::query(&sql).execute(&mut **tx_as_mysql(tx)).await?;
            Ok(())
        }
        #[allow(unreachable_patterns)]
        _ => Err(Error::Configuration(
            "bootstrap: dialect not enabled".into(),
        )),
    }
}

/// MySQL 会话超时还原（PG 为 no-op——`SET LOCAL` 自动失效）。
///
/// R3-01 起由 [`super::guard::BoundedTx`] 统一调用（正常提交前恢复、
/// 失败回滚时恢复、恢复失败淘汰连接）；不要在守卫之外手工成对调用。
pub async fn restore_session_timeouts(tx: &mut Transaction<'_>) -> Result<(), Error> {
    match tx {
        #[cfg(feature = "mysql")]
        Transaction::Mysql(_) => {
            sqlx::query("SET innodb_lock_wait_timeout = DEFAULT")
                .execute(&mut **tx_as_mysql(tx))
                .await?;
            Ok(())
        }
        #[cfg(feature = "postgres")]
        Transaction::Postgres(_) => Ok(()),
        #[allow(unreachable_patterns)]
        _ => Err(Error::Configuration(
            "bootstrap: dialect not enabled".into(),
        )),
    }
}

#[cfg(feature = "postgres")]
fn tx_as_pg<'a, 'b>(tx: &'b mut Transaction<'a>) -> &'b mut sqlx::Transaction<'a, sqlx::Postgres> {
    match tx {
        Transaction::Postgres(t) => t,
        #[allow(unreachable_patterns)]
        _ => unreachable!("pg tx"),
    }
}

#[cfg(feature = "mysql")]
fn tx_as_mysql<'a, 'b>(tx: &'b mut Transaction<'a>) -> &'b mut sqlx::Transaction<'a, sqlx::MySql> {
    match tx {
        Transaction::Mysql(t) => t,
        #[allow(unreachable_patterns)]
        _ => unreachable!("mysql tx"),
    }
}

/// 判定数据库错误是否为锁等待/语句超时（R2-06：与业务失败区分，映射为
/// 可重试 409 而非永久失败）。R3 扩展：watchdog 总时长超限 / 会话恢复
/// 失败淘汰的标记错误同样可重试（连接已淘汰、事务已终止、状态未污染）。
pub fn is_lock_or_statement_timeout(e: &Error) -> bool {
    if super::guard::is_tx_total_timeout(e) {
        return true;
    }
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

/// 在有界短事务中执行语句块（R2-02：claim / 续租 / fencing 写入等池级
/// 单语句路径统一走这里；R3-01+02 起经由 [`super::guard::BoundedTx`]；
/// R4 起 watchdog 生命周期独立于业务 Future，终止经独立管理通道）。
///
/// 语义：BEGIN → `apply_bounded_timeouts`（锁前生效）→ watchdog 总时长
/// 上限（MySQL，独立管理通道 `KILL CONNECTION` + 双重终止确认强制）→
/// `$body`（`$tx` 为 `&mut Transaction`）→ 收尾经状态机仲裁：业务方
/// `CAS(RUNNING→COMMITTING|ROLLING_BACK)` 赢得收尾权才 restore+提交/
/// 回滚；watchdog 赢得终止权时禁止提交，按其终态返回（KILLED → 可重试
/// 409；TERMINATION_UNKNOWN → 内部错误标记）。**无部分提交**。
///
/// 三参数形式携带 request_id / epoch（watchdog 结构化日志上下文）。
///
/// **body 内禁止 `return`**：宏展开位于外层函数体内，`return` 会从外层
/// 函数直接返回，绕过守卫收尾（restore/commit）——连接带着临时会话
/// 变量回池，由 `after_release` 兜底丢弃（池连接白白消耗）。失败分支
/// 一律用表达式（`Ok(None)` / `Err(..)`）而非 `return`。
macro_rules! bounded_exec {
    ($pool:expr, $req:expr, $ep:expr, |$tx:ident| $body:block) => {{
        match super::guard::BoundedTx::begin($pool).await {
            Ok(mut __guard) => {
                __guard.set_watchdog_context($req, $ep);
                let __r = {
                    let $tx = &mut *__guard;
                    $body
                };
                match __r {
                    Ok(v) => __guard.commit().await.map(|_| v),
                    Err(e) => __guard.rollback_with(e).await,
                }
            }
            Err(__e) => Err(__e),
        }
    }};
    ($pool:expr, |$tx:ident| $body:block) => {{
        match super::guard::BoundedTx::begin($pool).await {
            Ok(mut __guard) => {
                let __r = {
                    let $tx = &mut *__guard;
                    $body
                };
                match __r {
                    Ok(v) => __guard.commit().await.map(|_| v),
                    Err(e) => __guard.rollback_with(e).await,
                }
            }
            Err(__e) => Err(__e),
        }
    }};
}

/// 读取 gate 指定的胜出记录（含 gate 关闭前的历史 winner）。
pub async fn find_winner_request(
    pool: &DbPool,
    winner_request_id: Option<i64>,
) -> Result<Option<RequestRow>, Error> {
    match winner_request_id {
        Some(id) => fetch_request(pool, id).await,
        None => Ok(None),
    }
}

/// 原子取得执行权（设计 Q5 示意 SQL 的双方言实现）。
///
/// 成功条件（单条 UPDATE 原子判定，受影响行数 == 1）：
/// - 记录状态 ∈ {selected, failed, running}（rejected/completed/collecting 不可执行）；
/// - 租约空闲（NULL 或已过期）。
///
/// 成功即 `execution_epoch += 1`（fencing token 递增）并写入租约。
/// 业务事务内的执行权原子校验（WP-BOOTSTRAP-01-R1 / P1-02 原子边界）。
///
/// **事务锁协议**（调用方必须在同一事务内完成业务写入并提交/回滚）：
///
/// ```text
/// L1: SELECT ... FROM iam_bootstrap_init_requests WHERE id = ? FOR UPDATE
/// V2: 锁后校验 owner / epoch / status = 'running' / lease >= tx_now()
/// W3: 同事务内执行 Step 的 Check / Insert / Verify
/// COMMIT
/// ```
///
/// **互斥证明**：`claim_execution` / `renew_lease` / `mark_*` 全部是对同
/// 一 request 行的单条 UPDATE，都需要该行排他行锁。因此：
///
/// 1. 本事务 L1 持锁期间，恢复者的 claim（epoch+1）被阻塞——新执行者
///    不可能在旧执行者的业务事务仍能合法提交时取得执行权；
/// 2. 恢复者先 claim 成功后，本事务的 L1 锁定读（MySQL 当前读 / PG
///    READ COMMITTED）读到最新已提交行 → epoch 不匹配 → 立即失败回滚，
///    无业务副作用；
/// 3. V2 校验在持锁期间恒成立（唯一能变更 owner/epoch/lease 的路径都
///    需要行锁），提交即"持有效执行权时的副作用"，无需二次校验；
/// 4. 所有路径锁序一致（request 行 → 业务表），无反向锁序死锁。
///
/// 锁后 DB 时钟判定租约（`tx_now`，不用本地时钟）；过期 → `LeaseExpired`
/// （fail-closed：等待用户显式恢复重新 claim，不自动续期）。
///
/// # 租约与业务事务的语义（R2-03，正式定义）
///
/// 1. **租约的用途**：只控制"新的执行者能否取得执行权"（claim 的 WHERE
///    条件），不是业务事务的看门狗。
/// 2. **持锁事务的合法性窗口**：业务事务在取得 request 行锁**之后**用
///    锁后数据库当前时间（PG `clock_timestamp()` / MySQL `NOW(6)`，非
///    事务开始时间）校验 owner/epoch/status/lease——校验通过即本次原子
///    事务可以在其有界时间内（见 `apply_bounded_timeouts`）完成。
/// 3. **不可绕过**：新执行者的 claim 需要同一行的排他行锁，因此不可能
///    绕过尚未结束的业务事务并发执行同一 Step（R1 互斥证明）。
/// 4. **锁等待期间租约过期**：若旧事务在租约过期后仍持有行锁，新执行者
///    的 claim 事务会等待该事务结束，或等待 `lock_timeout`（5s）超时回滚
///    ——两种结果都不会产生并发的双执行者。
/// 5. **提交后重新校验**：旧事务提交后，新执行者的 claim 读到最新行；
///    旧执行者后续的任何写入（lock_and_verify / persist / claim）都会因
///    owner/epoch fencing 失败——不能继续使用旧执行权。
/// 6. **超时即回滚**：锁等待超时或语句超时 → 事务回滚，无部分业务写入；
///    超时映射为可重试 409（`StepFailure::Timeout`），不写入 failed、不
///    误标 completed。
/// 7. **租约不可替代事务超时**：不通过延长租约来规避锁等待；租约时长
///    （90s）与锁超时（5s）是两个独立的有界量。
///
/// 锁定读的行形态（owner, epoch, status, lease, admin_user_id）。
type LockedAuthorityRow = (
    Option<String>,
    i64,
    String,
    Option<DateTime<Utc>>,
    Option<String>,
);

pub async fn lock_and_verify_in_tx(
    tx: &mut Transaction<'_>,
    handle: &ExecutionHandle,
) -> Result<Result<VerifiedRow, VerifyFailure>, Error> {
    let row: Option<LockedAuthorityRow> = db_tx_fetch_optional!(
        tx,
        (
            Option<String>,
            i64,
            String,
            Option<DateTime<Utc>>,
            Option<String>
        ),
        "SELECT execution_owner, execution_epoch, status, lease_expires_at, admin_user_id \
             FROM iam_bootstrap_init_requests WHERE id = ? FOR UPDATE",
        handle.request_id
    )?;
    let Some((owner, epoch, status, lease, admin_user_id)) = row else {
        return Ok(Err(VerifyFailure::Missing));
    };
    if owner.as_deref() != Some(handle.owner.as_str()) {
        return Ok(Err(VerifyFailure::OwnerMismatch));
    }
    if epoch != handle.epoch {
        return Ok(Err(VerifyFailure::EpochMismatch));
    }
    if status != "running" {
        return Ok(Err(VerifyFailure::StatusNotAllowed(status)));
    }
    let now = tx_now(tx).await?;
    match lease {
        Some(expires) if expires >= now => {}
        _ => return Ok(Err(VerifyFailure::LeaseExpired)),
    }
    Ok(Ok(VerifiedRow { admin_user_id }))
}

/// 在业务事务内原子认领首管理员（P1-01 / 4.4 唯一性保护）。
///
/// 前置条件：调用方已通过 [`lock_and_verify_in_tx`] 持有 request 行锁。
/// 行已锁定 → 无并发竞争；`admin_user_id IS NULL` 条件兜底"上次执行已
/// 认领但步骤状态未持久化"的恢复路径（此时返回 `AlreadyClaimed`，调用
/// 方走已认领分支，不得覆盖）。
pub async fn claim_admin_in_tx(
    tx: &mut Transaction<'_>,
    handle: &ExecutionHandle,
    user_id: &str,
) -> Result<bool, Error> {
    let now = tx_now(tx).await?;
    let n = digua_common_db::db_tx_execute!(
        tx,
        "UPDATE iam_bootstrap_init_requests SET admin_user_id = ?, updated_at = ? \
         WHERE id = ? AND admin_user_id IS NULL \
           AND execution_owner = ? AND execution_epoch = ?",
        user_id,
        now,
        handle.request_id,
        &handle.owner,
        handle.epoch
    )?;
    Ok(n == 1)
}

/// 读取认领的首管理员 user id（无凭据恢复路径）。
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

pub async fn claim_execution(
    pool: &DbPool,
    request_id: i64,
    owner: &str,
) -> Result<Option<ExecutionHandle>, Error> {
    // 有界短事务（R2-02）：锁等待受 lock_timeout 约束；UPDATE 与 epoch
    // 读回在同一事务内（claim 成功后同 owner 读取不会看到别的 claimer）。
    bounded_exec!(pool, request_id, -1, |tx| {
        let now = tx_now(tx).await?;
        let lease_end = now + Duration::seconds(LEASE_SECS);
        let n = db_tx_execute!(
            tx,
            "UPDATE iam_bootstrap_init_requests \
             SET status = 'running', execution_owner = ?, execution_epoch = execution_epoch + 1, \
                 lease_expires_at = ?, started_at = ?, updated_at = ? \
             WHERE id = ? \
               AND status IN ('selected', 'failed', 'running') \
               AND (lease_expires_at IS NULL OR lease_expires_at < ?)",
            owner,
            lease_end,
            now,
            now,
            request_id,
            now
        )?;
        // 注意：body 内禁止 `return`——会绕过守卫收尾（restore/commit），
        // 从外层函数直接返回。失败走表达式分支。
        if n != 1 {
            Ok(None)
        } else {
            // 读回新 epoch（同事务，行锁在手）。
            let row: Option<(i64,)> = digua_common_db::db_tx_fetch_optional!(
                tx,
                (i64,),
                "SELECT execution_epoch FROM iam_bootstrap_init_requests \
                 WHERE id = ? AND execution_owner = ?",
                request_id,
                owner
            )?;
            Ok(row.map(|(epoch,)| ExecutionHandle {
                request_id,
                owner: owner.to_string(),
                epoch,
            }))
        }
    })
}

/// 续租（owner+epoch 条件更新；返回 false = 执行权已丢失）。
/// 有界短事务（R2-02）。
pub async fn renew_lease(pool: &DbPool, handle: &ExecutionHandle) -> Result<bool, Error> {
    bounded_exec!(pool, handle.request_id, handle.epoch, |tx| {
        let now = tx_now(tx).await?;
        let lease_end = now + Duration::seconds(LEASE_SECS);
        let n = db_tx_execute!(
            tx,
            "UPDATE iam_bootstrap_init_requests SET lease_expires_at = ?, updated_at = ? \
             WHERE id = ? AND execution_owner = ? AND execution_epoch = ? AND status = 'running'",
            lease_end,
            now,
            handle.request_id,
            &handle.owner,
            handle.epoch
        )?;
        Ok(n == 1)
    })
}

/// 持久化步骤状态（fencing 写入：owner+epoch 条件，旧执行者写不进）。
///
/// 同时把 failed 总状态拉回 running（步骤重试中），并清空 last_error。
pub async fn persist_step_progress(
    pool: &DbPool,
    handle: &ExecutionHandle,
    steps: &Value,
    now: DateTime<Utc>,
) -> Result<bool, Error> {
    // 有界短事务（R2-02）。
    bounded_exec!(pool, handle.request_id, handle.epoch, |tx| {
        let n = db_tx_execute!(
            tx,
            "UPDATE iam_bootstrap_init_requests SET steps = ?, status = 'running', last_error = NULL, updated_at = ? \
             WHERE id = ? AND execution_owner = ? AND execution_epoch = ? \
               AND status IN ('running', 'selected', 'failed')",
            steps,
            now,
            handle.request_id,
            &handle.owner,
            handle.epoch
        )?;
        Ok(n == 1)
    })
}

/// 标记单个步骤失败并释放租约（Q7：失败 → 总状态 failed，保留已完成
/// 步骤，释放租约等待用户显式恢复）。
pub async fn mark_step_failed(
    pool: &DbPool,
    handle: &ExecutionHandle,
    steps: &Value,
    error_summary: &str,
    now: DateTime<Utc>,
) -> Result<bool, Error> {
    let summary = truncate_summary(error_summary);
    // 有界短事务（R2-02）。
    bounded_exec!(pool, handle.request_id, handle.epoch, |tx| {
        let n = db_tx_execute!(
            tx,
            "UPDATE iam_bootstrap_init_requests \
             SET steps = ?, status = 'failed', last_error = ?, lease_expires_at = NULL, updated_at = ? \
             WHERE id = ? AND execution_owner = ? AND execution_epoch = ? \
               AND status IN ('running', 'selected', 'failed')",
            steps,
            summary,
            now,
            handle.request_id,
            &handle.owner,
            handle.epoch
        )?;
        Ok(n == 1)
    })
}

/// 全部步骤完成 → 总状态 completed（唯一完成入口；调用方必须先用
/// `StepsState::all_completed()` 证实全部完成）。
pub async fn mark_completed(
    pool: &DbPool,
    handle: &ExecutionHandle,
    steps: &Value,
    now: DateTime<Utc>,
) -> Result<bool, Error> {
    // 有界短事务（R2-02）：completed 唯一入口同样有界，超时不误标完成。
    bounded_exec!(pool, handle.request_id, handle.epoch, |tx| {
        let n = db_tx_execute!(
            tx,
            "UPDATE iam_bootstrap_init_requests \
             SET steps = ?, status = 'completed', finished_at = ?, lease_expires_at = NULL, updated_at = ? \
             WHERE id = ? AND execution_owner = ? AND execution_epoch = ? \
               AND status IN ('running', 'selected', 'failed')",
            steps,
            now,
            now,
            handle.request_id,
            &handle.owner,
            handle.epoch
        )?;
        Ok(n == 1)
    })
}

/// last_error 列截断（列宽 255；摘要只含错误码与步骤 key，安全）。
fn truncate_summary(s: &str) -> String {
    s.chars().take(200).collect()
}

/// 本 IAM 实例标识（execution_owner 取值；hostname + pid，仅用于运维观测）。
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
}
