//! Bootstrap 事务生命周期守卫（WP-BOOTSTRAP-01-R3；R4 重设计 watchdog
//! 生命周期与独立终止通道）。
//!
//! 每一个 Bootstrap 事务（gate admit/close、claim、租约、fencing 写、
//! S02~S04 业务事务）都必须经由 [`BoundedTx`] 构造，禁止直接
//! `pool.begin()`。清理责任集中在这里，覆盖所有退出路径。
//!
//! # Watchdog 状态机（R4-01）
//!
//! 终止权通过 `Arc<AtomicU8>` 状态上的 compare_exchange 仲裁——**谁先
//! CAS 成功谁赢**，业务收尾与 watchdog 超时动作互斥：
//!
//! ```text
//! RUNNING ──业务 CAS──▶ COMMITTING ──restore+COMMIT──▶ COMPLETED
//! RUNNING ──业务 CAS──▶ ROLLING_BACK ──ROLLBACK──▶ COMPLETED
//! RUNNING ──watchdog CAS──▶ TIMED_OUT ──KILL+确认──▶ KILLED
//!                                               └─无法确认─▶ TERMINATION_UNKNOWN
//! RUNNING ──Drop(未收尾)──▶ ABANDONED ──watchdog CAS──▶ TIMED_OUT ─▶ …
//! ```
//!
//! - 业务收尾（`finish`）必须先 `CAS(RUNNING → COMMITTING|ROLLING_BACK)`：
//!   失败 = watchdog 已取得终止权 → **禁止 COMMIT**，等待 watchdog 终态
//!   并按其结论返回（KILLED → 可重试 409；TERMINATION_UNKNOWN → 明确的
//!   内部错误，不伪装成可恢复成功）。
//! - watchdog 醒来必须 `CAS(RUNNING|ABANDONED → TIMED_OUT)`：失败 =
//!   业务已取得收尾权 → 直接退出，不 KILL。
//! - **Drop 不再 abort watchdog**（R4-01/P1-01）：显式收尾路径在 CAS
//!   赢得收尾权后才 abort（此时终止保障职责已解除，abort 安全）；
//!   Drop 只把未收尾事务标记为 ABANDONED，watchdog 保持武装——deadline
//!   后继续由它负责数据库端终止。
//!
//! # ABANDONED 防误杀校验
//!
//! Drop 后事务连接可能已完成 sqlx 归还链（ROLLBACK flush）并回到业务池
//! 被复用。watchdog 对 ABANDONED 目标 KILL 前先查
//! `information_schema.innodb_trx`：若目标连接**仍有活动事务**，该事务
//! 必然是滞留事务（归还链完成前连接不进入空闲队列，不可能被复用）→
//! KILL 安全；若无事务 → 事务已随归还链结束（目标已达成）→ 不杀，直接
//! 置 COMPLETED。RUNNING 目标（连接仍在守卫/业务手中）无需此校验。
//!
//! # 独立管理通道（R4-02）
//!
//! watchdog / 连接淘汰的 `KILL CONNECTION` 与终止确认查询**不从业务连接
//! 池借出连接**：使用 [`init_mgmt_pool`] 建立的独立管理池（同一数据库
//! URL/凭据，max=min=1，acquire 超时 3s，连接断开由池自动有限重建）。
//! 业务池耗尽不影响终止通道。KILL 执行限时 3s、最多 3 轮；每轮后以
//! processlist + innodb_trx 双重确认目标终止；**KILL 执行失败/超时绝不
//! 当作成功**——无法确认时置 TERMINATION_UNKNOWN。
//!
//! 结果未知时目标连接不得作为正常连接回业务池：KILLED 连接已死亡
//! （sqlx 归还 ping 失败 → close_hard 丢弃）；TERMINATION_UNKNOWN 连接
//! 必然仍带着未 restore 的 `innodb_lock_wait_timeout=5`（restore 只在
//! 赢得收尾权后发生）→ 池 `after_release` 基线守卫丢弃
//! （`init_pool_with`，第二道防线）。客户端路径中该守卫只在收尾失败/
//! watchdog 分支 drop 事务句柄，绝不在状态未知时走 restore+正常归还。
//!
//! # MySQL 最小权限（部署要求）
//!
//! 管理通道账号（与业务同一凭据）需要 `CONNECTION_ADMIN`（MySQL 8.0
//! 最小授权）才能 KILL 其他连接的会话：
//! `GRANT CONNECTION_ADMIN ON *.* TO '<db_user>'@'<host>'`。
//! 缺权限时 KILL 报 ER 1095 → 不伪装成功 → TERMINATION_UNKNOWN + 结构化
//! 错误日志（不静默降级为客户端取消）。
//!
//! # 错误标记
//!
//! - [`tx_total_timeout`]（`Io(TimedOut)` + 固定文本）：watchdog 已确认
//!   终止 / 恢复失败已淘汰——可重试 409（`is_lock_or_statement_timeout`
//!   识别）。
//! - [`termination_unknown`]（`Io(Other)` + 固定文本）：终止动作已尽力
//!   但无法确认——**内部错误语义（500）**，绝不映射为可重试成功。
//!
//! # PostgreSQL
//!
//! PG 使用事务级 `SET LOCAL`（R2），随事务结束自动失效：无需 restore、
//! 无独立终止通道、无 watchdog（`statement_timeout` 服务器强制）。
//! 守卫对 PG 是直通（无状态仲裁竞争者，CAS 恒成功）。

use std::sync::atomic::{AtomicI64, AtomicU8, Ordering};
use std::sync::Arc;
use std::time::Duration;

use digua_common_db::{DbPool, Transaction};
use sqlx::Error;

use super::executor::{apply_bounded_timeouts, restore_session_timeouts};

/// MySQL Bootstrap 单事务总时长上限（秒；watchdog `KILL CONNECTION`
/// 强制）。依据：事务均为固定短语句序列，正常执行毫秒级；锁等待已由
/// `innodb_lock_wait_timeout=5s` 单语句约束；3× 锁上限 + 语句执行余量
/// 足够覆盖最坏合法路径，且远小于 90s 执行租约——watchdog 触发时事务
/// 必然异常（长语句/持锁不放），终止后执行权可被显式恢复重新竞争。
pub const TX_TOTAL_TIMEOUT_SECS: u64 = 15;

/// watchdog 状态机的共享状态值。
pub mod watchdog_state {
    /// 事务进行中，watchdog 武装。
    pub const RUNNING: u8 = 0;
    /// 业务方取得提交权（CAS 赢得终止仲裁）。
    pub const COMMITTING: u8 = 1;
    /// 业务方取得回滚权。
    pub const ROLLING_BACK: u8 = 2;
    /// 显式收尾完成（提交/回滚落库，或 ABANDONED 事务确认已结束）。
    pub const COMPLETED: u8 = 3;
    /// watchdog 取得终止权（KILL 阶段）。
    pub const TIMED_OUT: u8 = 4;
    /// KILL 已确认目标终止（processlist + innodb_trx 双确认）。
    pub const KILLED: u8 = 5;
    /// 终止动作已尽力但无法确认目标终止（人工介入路径）。
    pub const TERMINATION_UNKNOWN: u8 = 6;
    /// 业务 Future 已退出（Drop）且事务未显式收尾；watchdog 保持武装。
    pub const ABANDONED: u8 = 7;
}

/// 独立管理连接池（R4-02）：与业务池隔离的 `KILL CONNECTION` 通道。
/// 同一数据库 URL/凭据（不引入第二套秘密）；max=min=1 常备，连接断开
/// 由 sqlx 池在 acquire 超时窗口内自动重建（有限重试，不无限）。
#[cfg(feature = "mysql")]
static MGMT_POOL: std::sync::OnceLock<sqlx::MySqlPool> = std::sync::OnceLock::new();

/// 管理通道单次连接获取超时。
#[cfg(feature = "mysql")]
const MGMT_ACQUIRE_TIMEOUT: Duration = Duration::from_secs(3);
/// KILL 语句单次执行限时。
#[cfg(feature = "mysql")]
const KILL_EXEC_TIMEOUT: Duration = Duration::from_secs(3);
/// KILL→确认 的总轮数（有限重试，不无限）。
#[cfg(feature = "mysql")]
const KILL_ATTEMPTS: u32 = 3;
/// 每轮 KILL 后重试间隔 / 确认重试参数。
#[cfg(feature = "mysql")]
const KILL_RETRY_DELAY: Duration = Duration::from_millis(200);
#[cfg(feature = "mysql")]
const CONFIRM_ATTEMPTS: u32 = 3;
/// 等待 watchdog 写终态的上限（防御性：正常远小于此）。
#[cfg(feature = "mysql")]
const WATCHDOG_FINAL_WAIT_MAX: Duration = Duration::from_secs(30);

/// 初始化独立管理连接池（进程内幂等：首次调用生效；管理池连接到同一
/// MySQL 实例，KILL / processlist / innodb_trx 均为实例级操作，与业务
/// database 无关）。必须在服务启动时（`main`）与 Bootstrap 可达之前
/// 调用；未初始化时 MySQL 侧 `BoundedTx::begin` fail-fast。
#[cfg(feature = "mysql")]
pub async fn init_mgmt_pool(database_url: &str) -> Result<(), Error> {
    if MGMT_POOL.get().is_some() {
        return Ok(());
    }
    let pool = sqlx::mysql::MySqlPoolOptions::new()
        .max_connections(1)
        .min_connections(1)
        .acquire_timeout(MGMT_ACQUIRE_TIMEOUT)
        .connect(database_url)
        .await
        .map_err(|e| {
            Error::Configuration(format!("bootstrap: mgmt pool init failed: {e}").into())
        })?;
    let _ = MGMT_POOL.set(pool);
    Ok(())
}

/// 独立管理连接池句柄；未初始化返回 `None`（MySQL 臂 begin 时 fail-fast）。
#[cfg(feature = "mysql")]
fn mgmt_pool() -> Option<&'static sqlx::MySqlPool> {
    MGMT_POOL.get()
}

/// 测试访问独立管理池（验证 KILL 通道与业务池隔离）。
#[doc(hidden)]
#[cfg(feature = "mysql")]
pub fn mgmt_pool_for_test() -> &'static sqlx::MySqlPool {
    mgmt_pool().expect("mgmt pool initialized in test setup")
}

/// 可重试超时标记（watchdog 已确认终止 / 恢复失败已淘汰）。形态：
/// `Io(TimedOut)` + 固定标记文本，由
/// `executor::is_lock_or_statement_timeout` 识别并映射为可重试 409。
pub fn tx_total_timeout(reason: &str) -> Error {
    Error::Io(std::io::Error::new(
        std::io::ErrorKind::TimedOut,
        format!("bootstrap transaction watchdog: {reason}"),
    ))
}

/// 终止结果未知标记（KILL 已尽力但无法确认目标终止）。形态：
/// `Io(Other)` + 固定标记文本——**不**被 `is_lock_or_statement_timeout`
/// 命中，上层映射为内部错误（500），绝不伪装成可重试成功。
pub fn termination_unknown(reason: &str) -> Error {
    Error::Io(std::io::Error::other(format!(
        "bootstrap termination unknown: {reason}"
    )))
}

/// 判定错误是否为"已确认终止"的可重试标记。
pub fn is_tx_total_timeout(e: &Error) -> bool {
    matches!(e, Error::Io(err) if err.kind() == std::io::ErrorKind::TimedOut
        && err.to_string().contains("bootstrap transaction watchdog"))
}

/// 判定错误是否为"终止结果未知"标记（内部错误语义，人工介入路径）。
pub fn is_termination_unknown(e: &Error) -> bool {
    matches!(e, Error::Io(err) if err.kind() == std::io::ErrorKind::Other
        && err.to_string().contains("bootstrap termination unknown"))
}

/// Bootstrap 事务生命周期守卫（MySQL：状态机仲裁 + watchdog；PG 直通）。
///
/// 用法：`let guard = BoundedTx::begin(&pool).await?;` → 业务体用
/// `&mut *guard` → 收尾必须走 [`commit`](Self::commit) /
/// [`rollback_with`](Self::rollback_with)（或 gate 的
/// [`rollback_with_value`](Self::rollback_with_value)）。未收尾即 drop
/// （取消 / panic / `?` 传播）→ ABANDONED：watchdog 保持武装，deadline
/// 后仍负责数据库端终止。
pub struct BoundedTx<'a> {
    pool: DbPool,
    tx: Option<Transaction<'a>>,
    /// MySQL 连接 id（`SELECT CONNECTION_ID()`；watchdog 目标与自淘汰
    /// 目标）。PG 为 None。
    conn_id: Option<u64>,
    /// watchdog 任务句柄。显式收尾赢得 CAS 后 abort（职责已解除）；
    /// **Drop 不 abort**（R4-01）。
    #[cfg(feature = "mysql")]
    watchdog: Option<tokio::task::JoinHandle<()>>,
    /// 状态机（与 watchdog 共享）：仲裁终止权 + 终态。
    state: Arc<AtomicU8>,
    /// 结构化日志上下文（request_id, epoch；0 = 未设置，如 gate 事务）。
    ctx_request_id: Arc<AtomicI64>,
    ctx_epoch: Arc<AtomicI64>,
    /// 测试注入：强制 restore 失败（验证"恢复失败禁止提交 + 连接淘汰"）。
    force_restore_fail: bool,
}

impl<'a> BoundedTx<'a> {
    /// 开启受守卫的事务：BEGIN → 锁前超时 →（MySQL）武装总时长 watchdog。
    pub async fn begin(pool: &'a DbPool) -> Result<Self, Error> {
        Self::begin_with_deadline(pool, Duration::from_secs(TX_TOTAL_TIMEOUT_SECS)).await
    }

    /// 同 [`begin`](Self::begin)，watchdog deadline 可指定（测试注入：
    /// 真实数据库上用短 deadline 验证总时长终止语义）。
    pub async fn begin_with_deadline(pool: &'a DbPool, deadline: Duration) -> Result<Self, Error> {
        let tx = pool.begin().await?;
        // 锁前设置有界超时（R2-01 语义保持不变）。
        let mut tx = tx;
        apply_bounded_timeouts(&mut tx).await?;

        let state = Arc::new(AtomicU8::new(watchdog_state::RUNNING));
        let ctx_request_id = Arc::new(AtomicI64::new(0));
        let ctx_epoch = Arc::new(AtomicI64::new(0));

        #[cfg(feature = "mysql")]
        let (conn_id, watchdog) = match pool {
            DbPool::Mysql(_) => {
                let mgmt = mgmt_pool().ok_or_else(|| {
                    Error::Configuration(
                        "bootstrap: mysql watchdog mgmt pool not initialized; \
                         call guard::init_mgmt_pool at startup"
                            .into(),
                    )
                })?;
                // 原生 sqlx 调用（不走方言宏）：CONNECTION_ID() 仅 MySQL
                // 臂可达，u64 解码在 PG 侧无对应类型。
                let conn_id = match &mut tx {
                    digua_common_db::Transaction::Mysql(t) => {
                        let row: Option<(u64,)> = sqlx::query_as("SELECT CONNECTION_ID()")
                            .fetch_optional(&mut **t)
                            .await?;
                        row.map(|(v,)| v).ok_or_else(|| {
                            Error::Configuration("bootstrap: CONNECTION_ID unavailable".into())
                        })?
                    }
                    #[allow(unreachable_patterns)]
                    _ => {
                        return Err(Error::Configuration(
                            "bootstrap: expected mysql transaction".into(),
                        ))
                    }
                };
                let watchdog = spawn_watchdog(
                    mgmt.clone(),
                    conn_id,
                    state.clone(),
                    ctx_request_id.clone(),
                    ctx_epoch.clone(),
                    deadline,
                );
                (Some(conn_id), Some(watchdog))
            }
            #[allow(unreachable_patterns)]
            _ => (None, None),
        };

        #[cfg(not(feature = "mysql"))]
        let (conn_id, watchdog) = (None, ());

        Ok(Self {
            pool: pool.clone(),
            tx: Some(tx),
            conn_id,
            #[cfg(feature = "mysql")]
            watchdog,
            state,
            ctx_request_id,
            ctx_epoch,
            force_restore_fail: false,
        })
    }

    /// 结构化日志上下文（R4-05）：request_id / epoch 供 watchdog 终止
    /// 日志关联（gate 事务无 request 行，可省略）。
    pub fn set_watchdog_context(&mut self, request_id: i64, epoch: i64) {
        self.ctx_request_id.store(request_id, Ordering::Release);
        self.ctx_epoch.store(epoch, Ordering::Release);
    }

    /// 测试注入：把 restore 步骤标记为必失败（真实数据库上验证
    /// "恢复失败 → 禁止提交 + 连接淘汰"）。
    #[doc(hidden)]
    pub fn force_restore_fail_for_test(&mut self) {
        self.force_restore_fail = true;
    }

    /// 测试注入：模拟 watchdog 先取得终止权——CAS 真实翻转状态并通过
    /// 独立管理通道执行完整 KILL + 确认流程（用于验证 COMMIT 路径的
    /// 仲裁裁决与终态等待）。
    #[doc(hidden)]
    #[cfg(feature = "mysql")]
    pub fn force_terminate_for_test(&self) {
        let won = self
            .state
            .compare_exchange(
                watchdog_state::RUNNING,
                watchdog_state::TIMED_OUT,
                Ordering::AcqRel,
                Ordering::Acquire,
            )
            .is_ok();
        if !won {
            return;
        }
        let Some(id) = self.conn_id else {
            return;
        };
        let mgmt = match mgmt_pool() {
            Some(m) => m.clone(),
            None => return,
        };
        let state = self.state.clone();
        let ctx = (
            self.ctx_request_id.load(Ordering::Acquire),
            self.ctx_epoch.load(Ordering::Acquire),
        );
        tokio::spawn(async move {
            let final_state = kill_and_confirm(&mgmt, id, &ctx).await;
            state.store(final_state, Ordering::Release);
        });
    }

    /// 当前状态机状态（测试/诊断）。
    #[doc(hidden)]
    pub fn state_for_test(&self) -> u8 {
        self.state.load(Ordering::Acquire)
    }

    /// 本事务连接的 MySQL 连接 id（测试断言连接淘汰用）。
    #[doc(hidden)]
    pub fn conn_id_for_test(&self) -> Option<u64> {
        self.conn_id
    }

    /// 测试观测：watchdog 状态机句柄（drop 后仍可读终态）。
    #[doc(hidden)]
    pub fn state_handle_for_test(&self) -> std::sync::Arc<AtomicU8> {
        self.state.clone()
    }

    /// 统一收尾（R4-01 仲裁协议）：
    ///
    /// 1. `CAS(RUNNING → COMMITTING|ROLLING_BACK)`——**取得收尾权**；
    ///    失败 = watchdog 已取得终止权（TIMED_OUT）→ 禁止提交/回滚，
    ///    等待其终态并按结论返回（KILLED → 可重试 409；
    ///    TERMINATION_UNKNOWN → 内部错误标记）。此分支 drop 事务句柄：
    ///    连接绝不走 restore+正常归还路径（未 restore 的会话变量会被池
    ///    `after_release` 守卫拦截丢弃）。
    /// 2. 赢得收尾权 → abort watchdog（终止保障职责已解除，安全）→
    ///    restore 会话变量（失败 → 禁止提交 + 管理通道淘汰连接）→
    ///    COMMIT/ROLLBACK → COMPLETED。
    async fn finish(mut self, mode: Finish) -> Result<(), Error> {
        let want = match mode {
            Finish::Commit => watchdog_state::COMMITTING,
            _ => watchdog_state::ROLLING_BACK,
        };
        if self
            .state
            .compare_exchange(
                watchdog_state::RUNNING,
                want,
                Ordering::AcqRel,
                Ordering::Acquire,
            )
            .is_err()
        {
            // 终止权已归 watchdog：业务结果不可信（COMMIT 结果未知——
            // 不假定回滚也不假定提交），禁止提交，等待终态。
            let _ = self.tx.take();
            return match self.await_watchdog_final().await {
                watchdog_state::KILLED => Err(tx_total_timeout(
                    "total duration exceeded; connection killed (confirmed)",
                )),
                _ => Err(termination_unknown(
                    "watchdog took termination authority but final state is unconfirmed; \
                     connection must not return to the pool",
                )),
            };
        }

        // 收尾权在手：watchdog 已无法介入（其 CAS 必败）——及时回收任务。
        #[cfg(feature = "mysql")]
        if let Some(h) = self.watchdog.take() {
            h.abort();
        }

        let mut tx = match self.tx.take() {
            Some(tx) => tx,
            None => return Err(tx_total_timeout("transaction already finished")),
        };
        let restore_ok = if self.needs_restore() {
            self.restore(&mut tx).await.is_ok()
        } else {
            true
        };
        if !restore_ok {
            // 关键不变量（R3-01）：恢复失败 → 不得提交业务事务、不得把
            // 连接作为正常连接返回池。独立管理通道 KILL 自身连接；失败
            // 时连接仍带未 restore 的会话值 → after_release 守卫丢弃。
            let evicted = self.evict_self_confirmed().await;
            self.state.store(
                if evicted {
                    watchdog_state::KILLED
                } else {
                    watchdog_state::TERMINATION_UNKNOWN
                },
                Ordering::Release,
            );
            return Err(if evicted {
                tx_total_timeout("session variable restore failed; connection evicted")
            } else {
                termination_unknown(
                    "restore failed and eviction unconfirmed; \
                     connection must not return to the pool",
                )
            });
        }

        let result = match mode {
            Finish::Commit => tx.commit().await,
            Finish::Rollback => {
                tx.rollback().await?;
                Ok(())
            }
            Finish::RollbackQuiet => {
                let _ = tx.rollback().await;
                Ok(())
            }
        };
        self.state
            .store(watchdog_state::COMPLETED, Ordering::Release);
        result
    }

    /// 等待 watchdog 写终态（KILLED / TERMINATION_UNKNOWN）。防御性上限
    /// `WATCHDOG_FINAL_WAIT_MAX`：超时按 TERMINATION_UNKNOWN 处理。
    #[cfg(feature = "mysql")]
    async fn await_watchdog_final(&self) -> u8 {
        let started = std::time::Instant::now();
        loop {
            let s = self.state.load(Ordering::Acquire);
            if s == watchdog_state::KILLED || s == watchdog_state::TERMINATION_UNKNOWN {
                return s;
            }
            if started.elapsed() > WATCHDOG_FINAL_WAIT_MAX {
                return watchdog_state::TERMINATION_UNKNOWN;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    #[cfg(not(feature = "mysql"))]
    async fn await_watchdog_final(&self) -> u8 {
        watchdog_state::COMPLETED
    }

    fn needs_restore(&self) -> bool {
        // 测试注入优先；PG（SET LOCAL 随事务结束自动失效）无需 restore。
        if self.force_restore_fail {
            return true;
        }
        match &self.pool {
            #[cfg(feature = "mysql")]
            DbPool::Mysql(_) => true,
            // PG / SQLite：无临时会话变量。
            #[allow(unreachable_patterns)]
            _ => false,
        }
    }

    async fn restore(&self, tx: &mut Transaction<'a>) -> Result<(), Error> {
        if self.force_restore_fail {
            // 受控注入：真实连接上模拟 restore 失败（不真正发 SET）。
            return Err(Error::Configuration(
                "bootstrap: injected restore failure (test)".into(),
            ));
        }
        restore_session_timeouts(tx).await
    }

    /// 经独立管理通道 KILL 自身连接并确认终止（恢复失败淘汰路径）。
    /// 返回是否确认终止。
    #[cfg(feature = "mysql")]
    async fn evict_self_confirmed(&self) -> bool {
        let Some(id) = self.conn_id else {
            return false;
        };
        match mgmt_pool() {
            Some(mgmt) => {
                let ctx = (
                    self.ctx_request_id.load(Ordering::Acquire),
                    self.ctx_epoch.load(Ordering::Acquire),
                );
                kill_and_confirm(mgmt, id, &ctx).await == watchdog_state::KILLED
            }
            None => {
                // 理论不可达（begin 已 fail-fast）；防御性记录。
                tracing::error!("bootstrap: mgmt pool missing during eviction");
                false
            }
        }
    }

    #[cfg(not(feature = "mysql"))]
    async fn evict_self_confirmed(&self) -> bool {
        false
    }

    /// 成功路径：取得收尾权后 restore + 提交。
    pub async fn commit(self) -> Result<(), Error> {
        self.finish(Finish::Commit).await
    }

    /// 失败路径：取得回滚权后回滚并向上传播调用方给定的业务错误。清理
    /// 结果影响对外语义：watchdog 确认终止 → 可重试超时标记；终止未知 →
    /// 内部错误标记（覆盖业务错误——HTTP 状态必须反映真实终止状态）。
    pub async fn rollback_with<T>(self, business_err: Error) -> Result<T, Error> {
        match self.finish(Finish::Rollback).await {
            Ok(()) => Err(business_err),
            Err(cleanup) => {
                if is_termination_unknown(&cleanup) {
                    Err(cleanup)
                } else if is_tx_total_timeout(&cleanup) || is_tx_total_timeout(&business_err) {
                    Err(tx_total_timeout(
                        "transaction terminated; state rolled back",
                    ))
                } else {
                    Err(business_err)
                }
            }
        }
    }

    /// 业务回滚但返回业务值（gate 的 Rejected 分支）。watchdog 已取得
    /// 终止权或恢复失败时返回 Err（不返回业务值）。
    pub async fn rollback_with_value<T>(self, value: T) -> Result<T, Error> {
        self.finish(Finish::Rollback).await.map(|_| value)
    }

    /// 静默回滚（内部收尾，丢弃清理错误——用于测试）。
    pub async fn rollback_quiet(self) {
        let _ = self.finish(Finish::RollbackQuiet).await;
    }
}

#[derive(Clone, Copy)]
enum Finish {
    Commit,
    Rollback,
    RollbackQuiet,
}

impl<'a> std::ops::Deref for BoundedTx<'a> {
    type Target = Transaction<'a>;
    fn deref(&self) -> &Transaction<'a> {
        self.tx.as_ref().expect("transaction present until finish")
    }
}

impl<'a> std::ops::DerefMut for BoundedTx<'a> {
    fn deref_mut(&mut self) -> &mut Transaction<'a> {
        self.tx.as_mut().expect("transaction present until finish")
    }
}

impl Drop for BoundedTx<'_> {
    fn drop(&mut self) {
        // R4-01：Drop **不 abort watchdog**。业务 Future 提前退出
        // （task 取消 / panic / `?` 传播）时事务未显式收尾——watchdog
        // 保持武装，deadline 到点后继续负责数据库端终止：
        //
        // 1. RUNNING → ABANDONED：watchdog 醒来对 ABANDONED 目标先做
        //    innodb_trx 校验（连接可能已归还/复用：仍有滞留事务才杀；
        //    事务已随归还链结束则直接置 COMPLETED，不杀）。
        // 2. tx 出作用域 drop → sqlx `Transaction::drop` 排队 ROLLBACK →
        //    归还 ping 时 flush（尽早回滚，减小 watchdog 介入概率）；
        //    若归还链未完成，watchdog 的滞留事务校验兜底。
        // 3. 会话变量残留由池 `after_release` 基线守卫丢弃（未 restore
        //    的连接不进入空闲队列）。
        //
        // 显式收尾路径（finish 赢得 CAS）已 abort watchdog 并 take tx，
        // 此处无操作。
        if self.tx.take().is_some() {
            let _ = self.state.compare_exchange(
                watchdog_state::RUNNING,
                watchdog_state::ABANDONED,
                Ordering::AcqRel,
                Ordering::Acquire,
            );
            tracing::warn!(
                request_id = self.ctx_request_id.load(Ordering::Acquire),
                epoch = self.ctx_epoch.load(Ordering::Acquire),
                conn_id = self.conn_id,
                "bootstrap tx dropped without explicit finish; watchdog stays armed (abandoned)"
            );
        }
    }
}

/// spawn 总时长 watchdog（独立 Tokio task：生命周期不依赖业务 Future）。
///
/// deadline 后 `CAS(RUNNING|ABANDONED → TIMED_OUT)` 取得终止权：
/// - CAS 失败 = 业务已收尾 → 直接退出（不 KILL）；
/// - ABANDONED 目标先做滞留事务校验（防误杀复用连接，见模块 doc）；
/// - 经独立管理通道 `KILL CONNECTION` + processlist/innodb_trx 双确认；
///   KILL 失败/超时**不当成功**，无法确认 → TERMINATION_UNKNOWN。
#[cfg(feature = "mysql")]
fn spawn_watchdog(
    mgmt: sqlx::MySqlPool,
    conn_id: u64,
    state: Arc<AtomicU8>,
    ctx_request_id: Arc<AtomicI64>,
    ctx_epoch: Arc<AtomicI64>,
    deadline: Duration,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        tokio::time::sleep(deadline).await;
        // 仲裁：RUNNING / ABANDONED 均可被 watchdog 取得终止权。
        let from_abandoned = state.load(Ordering::Acquire) == watchdog_state::ABANDONED;
        let won = state
            .compare_exchange(
                if from_abandoned {
                    watchdog_state::ABANDONED
                } else {
                    watchdog_state::RUNNING
                },
                watchdog_state::TIMED_OUT,
                Ordering::AcqRel,
                Ordering::Acquire,
            )
            .is_ok();
        if !won {
            // 业务已收尾（COMMITTING / ROLLING_BACK / COMPLETED）：
            // 终止保障职责已由业务方解除，watchdog 退出。
            return;
        }
        let ctx = (
            ctx_request_id.load(Ordering::Acquire),
            ctx_epoch.load(Ordering::Acquire),
        );
        tracing::warn!(
            request_id = ctx.0,
            epoch = ctx.1,
            conn_id,
            deadline_secs = deadline.as_secs(),
            watchdog_state = "timed_out",
            "bootstrap watchdog taking termination authority"
        );

        // ABANDONED：连接可能已归还/复用——滞留事务校验（防误杀）。
        if from_abandoned && !has_stale_trx(&mgmt, conn_id).await {
            tracing::info!(
                request_id = ctx.0,
                epoch = ctx.1,
                conn_id,
                watchdog_state = "completed_noop",
                "abandoned tx already rolled back on release; no kill needed"
            );
            state.store(watchdog_state::COMPLETED, Ordering::Release);
            return;
        }

        let final_state = kill_and_confirm(&mgmt, conn_id, &ctx).await;
        state.store(final_state, Ordering::Release);
        if final_state == watchdog_state::TERMINATION_UNKNOWN {
            tracing::error!(
                request_id = ctx.0,
                epoch = ctx.1,
                conn_id,
                watchdog_state = "termination_unknown",
                "bootstrap termination unconfirmed; target connection must not \
                 rejoin the pool (after_release guard will discard it); \
                 recovery: verify via information_schema.processlist/innodb_trx \
                 and retry the bootstrap URL after resolving the mgmt channel"
            );
        }
    })
}

/// KILL + 双重终止确认。返回 KILLED / TERMINATION_UNKNOWN。
/// **KILL 执行失败（权限/断连/超时）绝不当成功**——每轮之后仍跑确认；
/// 全部轮次耗尽且无法确认 → TERMINATION_UNKNOWN。
/// `#[doc(hidden)] pub`：R4 集成测试经低权限/坏通道管理池直接驱动
/// 本函数验证"KILL 失败/不可确认绝不误报成功"（E 组测试）。
#[doc(hidden)]
#[cfg(feature = "mysql")]
pub async fn kill_and_confirm(mgmt: &sqlx::MySqlPool, conn_id: u64, ctx: &(i64, i64)) -> u8 {
    let kill_sql = format!("KILL CONNECTION {conn_id}");
    for attempt in 0..KILL_ATTEMPTS {
        match mgmt.acquire().await {
            Ok(mut mconn) => {
                match tokio::time::timeout(
                    KILL_EXEC_TIMEOUT,
                    sqlx::query(&kill_sql).execute(&mut *mconn),
                )
                .await
                {
                    Ok(Ok(_)) => {
                        tracing::info!(
                            request_id = ctx.0,
                            epoch = ctx.1,
                            conn_id,
                            attempt,
                            watchdog_state = "kill_sent",
                            "KILL CONNECTION executed via mgmt channel"
                        );
                    }
                    Ok(Err(e)) => {
                        // 不当成功：可能是权限不足（ER 1095）等。
                        tracing::warn!(
                            request_id = ctx.0, epoch = ctx.1, conn_id,
                            attempt, watchdog_state = "kill_error",
                            error = %e,
                            "KILL attempt failed; deployment needs \
                             GRANT CONNECTION_ADMIN ON *.* TO <db_user>"
                        );
                    }
                    Err(_) => {
                        tracing::warn!(
                            request_id = ctx.0,
                            epoch = ctx.1,
                            conn_id,
                            attempt,
                            watchdog_state = "kill_timeout",
                            "KILL attempt exceeded its execution time limit"
                        );
                    }
                }
            }
            Err(e) => {
                tracing::warn!(
                    request_id = ctx.0, epoch = ctx.1, conn_id,
                    attempt, watchdog_state = "mgmt_acquire_failed",
                    error = %e,
                    "management channel acquire failed"
                );
            }
        }
        if confirm_terminated(mgmt, conn_id).await {
            tracing::info!(
                request_id = ctx.0,
                epoch = ctx.1,
                conn_id,
                attempt,
                watchdog_state = "killed",
                termination_confirmation = "processlist+innodb_trx clear",
                "target connection confirmed terminated server-side"
            );
            return watchdog_state::KILLED;
        }
        tokio::time::sleep(KILL_RETRY_DELAY).await;
    }
    // 最终宽限确认（KILL 传播 + 确认轮询窗口之后）。
    tokio::time::sleep(Duration::from_millis(300)).await;
    if confirm_terminated(mgmt, conn_id).await {
        tracing::info!(
            request_id = ctx.0,
            epoch = ctx.1,
            conn_id,
            watchdog_state = "killed",
            termination_confirmation = "processlist+innodb_trx clear (grace)",
            "target connection confirmed terminated after grace window"
        );
        return watchdog_state::KILLED;
    }
    watchdog_state::TERMINATION_UNKNOWN
}

/// 终止确认（R4-02 / 3.4）：目标连接从 `processlist` 消失，且
/// `innodb_trx` 无其活动事务（事务随连接终止被服务器回滚）。有限重试。
#[cfg(feature = "mysql")]
#[allow(dead_code)]
async fn confirm_terminated(mgmt: &sqlx::MySqlPool, conn_id: u64) -> bool {
    for _ in 0..CONFIRM_ATTEMPTS {
        // conn_id 源自 CONNECTION_ID()（数值），SQL 内联无注入面；
        // information_schema 表带参预编译在部分语句上解析失败（ER 1054）。
        let gone: Result<Option<(i64,)>, _> = sqlx::query_as(&format!(
            "SELECT COUNT(*) FROM information_schema.processlist WHERE id = {conn_id}"
        ))
        .fetch_optional(mgmt)
        .await;
        if let Ok(Some((0,))) = gone {
            // 连接已消失；再确认事务视图（防御性双确认）。
            let trx: Result<Option<(i64,)>, _> = sqlx::query_as(&format!(
                "SELECT COUNT(*) FROM information_schema.innodb_trx \
                 WHERE trx_mysql_thread_id = {conn_id}"
            ))
            .fetch_optional(mgmt)
            .await;
            if let Ok(Some((0,))) = trx {
                return true;
            }
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    false
}

/// 滞留事务校验（ABANDONED 防误杀）：目标连接在 `innodb_trx` 中仍有
/// 活动事务。复用连接不可能带未结束事务（sqlx 归还链 flush ROLLBACK
/// 后才进入空闲队列）——有事务即滞留事务，KILL 安全。
#[cfg(feature = "mysql")]
async fn has_stale_trx(mgmt: &sqlx::MySqlPool, conn_id: u64) -> bool {
    match sqlx::query_as::<_, (i64,)>(&format!(
        "SELECT COUNT(*) FROM information_schema.innodb_trx WHERE trx_mysql_thread_id = {conn_id}"
    ))
    .fetch_one(mgmt)
    .await
    {
        Ok((n,)) => n > 0,
        Err(_) => true, // 查询失败按"可能有滞留事务"处理（保守 → 仍杀）
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tx_total_timeout_marker_is_recognized() {
        let e = tx_total_timeout("total duration exceeded; connection killed");
        assert!(is_tx_total_timeout(&e));
        assert!(super::super::executor::is_lock_or_statement_timeout(&e));
        // 其他 IO 超时 / 非 watchdog 错误不误判。
        assert!(!is_tx_total_timeout(&Error::Io(std::io::Error::new(
            std::io::ErrorKind::TimedOut,
            "some other timeout",
        ))));
        assert!(!is_tx_total_timeout(&Error::Configuration("x".into())));
    }

    #[test]
    fn termination_unknown_marker_is_not_retryable() {
        let e = termination_unknown("kill unconfirmed");
        assert!(is_termination_unknown(&e));
        // 绝不被可重试 409 分类命中（映射内部错误 500）。
        assert!(!is_tx_total_timeout(&e));
        assert!(!super::super::executor::is_lock_or_statement_timeout(&e));
    }

    #[test]
    fn total_timeout_less_than_lease() {
        // 总时长上限必须小于执行租约（90s），否则 watchdog 形同虚设。
        assert!(
            TX_TOTAL_TIMEOUT_SECS < super::super::executor::LEASE_SECS as u64,
            "watchdog deadline {} must be below lease {}",
            TX_TOTAL_TIMEOUT_SECS,
            super::super::executor::LEASE_SECS
        );
    }

    #[test]
    fn state_values_are_distinct() {
        use watchdog_state::*;
        let all = [
            RUNNING,
            COMMITTING,
            ROLLING_BACK,
            COMPLETED,
            TIMED_OUT,
            KILLED,
            TERMINATION_UNKNOWN,
            ABANDONED,
        ];
        for (i, a) in all.iter().enumerate() {
            for b in all.iter().skip(i + 1) {
                assert_ne!(a, b);
            }
        }
    }
}
