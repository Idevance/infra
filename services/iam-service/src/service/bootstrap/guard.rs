//! Bootstrap 事务生命周期守卫（WP-BOOTSTRAP-01-R3 / R3-01 + R3-02）。
//!
//! 每一个 Bootstrap 事务（gate admit/close、claim、租约、fencing 写、
//! S02~S04 业务事务）都必须经由 [`BoundedTx`] 构造，禁止直接
//! `pool.begin()`。清理责任集中在这里，覆盖所有退出路径：
//!
//! ```text
//! begin(): BEGIN → apply_bounded_timeouts（锁前）
//!          → MySQL: 读 CONNECTION_ID + 武装 watchdog（总时长上限）
//! body:    业务语句（&mut *guard 即 &mut Transaction）
//! commit()/rollback(): disarm watchdog → restore 会话变量 → 提交/回滚
//!          恢复失败 → KILL 自身连接（淘汰）→ 不提交 → 返回可重试超时错误
//! drop():  兜底（? 传播 / panic / 任务取消）→ abort watchdog → tx 自然
//!          drop → sqlx 排队 ROLLBACK（归还 ping 时 flush）→ 会话变量
//!          残留由连接池 `after_release` 兜底检测并淘汰该连接
//! ```
//!
//! # MySQL 会话变量安全不变量（R3-01）
//!
//! `SET innodb_lock_wait_timeout` 是**会话级**：COMMIT/ROLLBACK 不会还原
//! 它，sqlx 的 `Transaction::drop` 也不会（只排队 ROLLBACK）。因此：
//!
//! 1. 设置过临时值的连接，恢复正常值之前**禁止提交**业务事务；
//! 2. 恢复失败的连接**不得作为正常连接回到池**——守卫用
//!    `KILL CONNECTION <自身 id>` 从池内另一连接终止它（经 sqlx 归还时
//!    ping 失败 → `close_hard()` 丢弃，源码验证的官方淘汰路径）；
//! 3. 任何早退（`?`、取消）由 Drop 兜底：事务回滚由 sqlx 归还链保证，
//!    会话变量残留由连接池 `after_release` 回调（`init_pool_with`，
//!    第二道防线）检测并丢弃连接——污染连接不进入空闲队列。
//!
//! # MySQL 事务总时长上限（R3-02）
//!
//! `innodb_lock_wait_timeout` 只限制锁等待，不限制普通语句执行。
//! watchdog 在 [`TX_TOTAL_TIMEOUT_SECS`] 后从**另一条**池连接发送
//! `KILL CONNECTION <victim>`：数据库服务器端终止正在执行的语句并回滚
//! 整个事务、释放行锁（真机实证：`information_schema.innodb_trx` 清空、
//! 行锁立即可获取、客户端收到连接断开）。客户端收到错误后被 watchdog
//! 标记（`killed`），统一替换为 [`tx_total_timeout`] 可重试超时错误，
//! 与普通数据库故障区分（R3-03 映射 409）。
//!
//! disarm 与 KILL 之间存在毫秒级竞态（deadline 恰撞 commit 阶段）：
//! commit 结果此时未知——上层**不假定回滚**，返回可重试 409，由幂等
//! 恢复协议（Check-first + 唯一约束 + admin 认领单值列）对权威数据库
//! 状态重新裁决。正常事务是毫秒级短事务，15s 上限使该窗口概率趋零。
//!
//! # PostgreSQL
//!
//! PG 使用事务级 `SET LOCAL`（R2），随事务结束自动失效：无需 restore、
//! 无需淘汰、无 watchdog（`statement_timeout` 已由服务器强制单语句上限）。
//! 守卫对 PG 是零开销直通（rollback/commit 直通）。

use std::sync::atomic::{AtomicBool, Ordering};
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

/// watchdog `KILL CONNECTION` 的重试次数与间隔（池瞬时耗尽时等待后重试；
/// 池 `min_connections ≥ 1` 保证总有连接可用，重试仅覆盖极端并发）。
const KILL_ATTEMPTS: u32 = 3;
const KILL_RETRY_DELAY_MS: u64 = 100;

/// 事务总时长超限（watchdog 已在数据库端终止）或会话恢复失败（连接已
/// 淘汰）的统一可重试错误标记。形态：`Error::Io(TimedOut)` + 固定标记
/// 文本，由 `executor::is_lock_or_statement_timeout` 识别并映射为可重试
/// 409（R3-03）。
pub fn tx_total_timeout(reason: &str) -> Error {
    Error::Io(std::io::Error::new(
        std::io::ErrorKind::TimedOut,
        format!("bootstrap transaction watchdog: {reason}"),
    ))
}

/// 判定错误是否为本守卫产生的标记错误（总时长超限 / 恢复失败淘汰）。
pub fn is_tx_total_timeout(e: &Error) -> bool {
    matches!(e, Error::Io(err) if err.kind() == std::io::ErrorKind::TimedOut
        && err.to_string().contains("bootstrap transaction watchdog"))
}

/// Bootstrap 事务生命周期守卫（MySQL 全量管理；PG 直通）。
///
/// 用法：`let guard = BoundedTx::begin(&pool).await?;` → 业务体用
/// `&mut *guard` → 收尾必须走 [`commit`](Self::commit) /
/// [`rollback`](Self::rollback)（或 gate 的业务回滚分支）。直接 drop
/// 时走兜底清理（不会带着未恢复的会话变量返回池）。
pub struct BoundedTx<'a> {
    pool: DbPool,
    tx: Option<Transaction<'a>>,
    /// MySQL 连接 id（`SELECT CONNECTION_ID()`；watchdog 目标与自淘汰
    /// 目标）。PG 为 None。
    conn_id: Option<u64>,
    /// watchdog 任务句柄（总时长超限时从另一连接 KILL 本事务连接）。
    watchdog: Option<tokio::task::JoinHandle<()>>,
    /// armed：watchdog 是否仍应执行 KILL（disarm 后不再触发）。
    armed: Arc<AtomicBool>,
    /// killed：watchdog 已经（或正在）KILL 本事务连接——此后任何客户端
    /// 错误都按总时长超限归因，不当作普通数据库故障。
    killed: Arc<AtomicBool>,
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

        let (conn_id, watchdog, armed, killed) = match pool {
            #[cfg(feature = "mysql")]
            DbPool::Mysql(p) => {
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
                let armed = Arc::new(AtomicBool::new(true));
                let killed = Arc::new(AtomicBool::new(false));
                let watchdog =
                    spawn_watchdog(p.clone(), conn_id, armed.clone(), killed.clone(), deadline);
                (Some(conn_id), Some(watchdog), armed, killed)
            }
            _ => (
                None,
                None,
                Arc::new(AtomicBool::new(false)),
                Arc::new(AtomicBool::new(false)),
            ),
        };

        Ok(Self {
            pool: pool.clone(),
            tx: Some(tx),
            conn_id,
            watchdog,
            armed,
            killed,
            force_restore_fail: false,
        })
    }

    /// 测试注入：把 restore 步骤标记为必失败（真实数据库上验证
    /// "恢复失败 → 禁止提交 + 连接淘汰"）。
    #[doc(hidden)]
    pub fn force_restore_fail_for_test(&mut self) {
        self.force_restore_fail = true;
    }

    /// watchdog 是否已（或正在）KILL 本事务连接。
    #[doc(hidden)]
    pub fn is_killed_by_watchdog(&self) -> bool {
        self.killed.load(Ordering::Acquire)
    }

    /// 本事务连接的 MySQL 连接 id（测试断言连接淘汰用）。
    #[doc(hidden)]
    pub fn conn_id_for_test(&self) -> Option<u64> {
        self.conn_id
    }

    /// 统一收尾：disarm watchdog →（MySQL）restore 会话变量 → 按模式
    /// 提交/回滚。恢复失败时：禁止提交（提交模式）、KILL 自身连接淘汰、
    /// 返回 [`tx_total_timeout`]（可重试语义）。
    async fn finish(mut self, mode: Finish) -> Result<(), Error> {
        // 1. disarm：正常收尾阶段 watchdog 不得再触发 KILL（防误杀正在
        //    commit 的连接）。毫秒级竞态（disarm 后 watchdog 才醒来）由
        //    幂等恢复协议兜底，见模块 doc。
        if let Some(h) = self.watchdog.take() {
            h.abort();
        }
        self.armed.store(false, Ordering::Release);

        // 2. watchdog 已 KILL：连接已死、事务已被服务器回滚（MySQL 实证
        //    innodb_trx 清空），restore 无意义；统一返回总时长超限标记。
        //    commit 模式下业务结果同样不可信（可能恰撞 commit 阶段）——
        //    交给幂等恢复裁决，绝不向客户端报成功。
        if self.killed.load(Ordering::Acquire) {
            let _ = self.tx.take(); // drop：回池路径 ping 失败 → 丢弃
            return Err(tx_total_timeout(
                "total duration exceeded; connection killed",
            ));
        }

        // 3. MySQL：restore 会话变量（恢复失败 → 淘汰 + 不提交）。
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
            // 连接作为正常连接返回池。KILL 自身连接（池内另一连接发送；
            // 经 sqlx 归还 ping 失败 → close_hard 丢弃）。
            tx_drop_disarm(&mut tx);
            self.evict_connection().await;
            return Err(tx_total_timeout(
                "session variable restore failed; connection evicted",
            ));
        }

        // 4. 提交 / 回滚。
        match mode {
            Finish::Commit => tx.commit().await,
            Finish::Rollback => {
                tx.rollback().await?;
                Ok(())
            }
            Finish::RollbackQuiet => {
                let _ = tx.rollback().await;
                Ok(())
            }
        }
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

    /// 从池内另一连接 `KILL CONNECTION <自身>`（恢复失败 / Drop 兜底
    /// 清理失败的连接淘汰）。KILL 自身后响应不可达——忽略执行错误。
    async fn evict_connection(&self) {
        if let (DbPool::Mysql(p), Some(id)) = (&self.pool, self.conn_id) {
            let sql = format!("KILL CONNECTION {id}");
            for _ in 0..KILL_ATTEMPTS {
                match p.acquire().await {
                    Ok(mut conn) => {
                        let _ = sqlx::query(&sql).execute(&mut *conn).await;
                        return;
                    }
                    Err(_) => {
                        tokio::time::sleep(Duration::from_millis(KILL_RETRY_DELAY_MS)).await;
                    }
                }
            }
        }
    }

    /// 成功路径：restore 成功后提交。
    pub async fn commit(self) -> Result<(), Error> {
        self.finish(Finish::Commit).await
    }

    /// 失败路径：回滚并向上传播调用方给定的业务错误（业务错误优先于
    /// 清理错误——超时/故障分类以触发失败的原始原因为准；watchdog 已
    /// KILL 或恢复失败时替换为可重试超时标记）。
    pub async fn rollback_with<T>(self, business_err: Error) -> Result<T, Error> {
        match self.finish(Finish::Rollback).await {
            Ok(()) => Err(business_err),
            Err(cleanup) => {
                if is_tx_total_timeout(&cleanup) || is_tx_total_timeout(&business_err) {
                    Err(tx_total_timeout(
                        "transaction terminated; state rolled back",
                    ))
                } else {
                    Err(business_err)
                }
            }
        }
    }

    /// 业务回滚但返回业务值（gate 的 Rejected 分支：回滚事务 + 返回
    /// 业务结局）。恢复失败在此路径同样淘汰连接并返回 Err。
    pub async fn rollback_with_value<T>(self, value: T) -> Result<T, Error> {
        self.finish(Finish::Rollback).await.map(|_| value)
    }

    /// 静默回滚（内部收尾，丢弃清理错误——用于 Drop 兜底与测试）。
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

/// 把 Transaction 标记为待回滚并阻断归还（sqlx Drop 语义：排队
/// ROLLBACK）。守卫不再持有它时的中性收尾。
fn tx_drop_disarm(tx: &mut Transaction<'_>) {
    // 显式无法 await 的路径（恢复失败淘汰）：让 sqlx 的 drop 排队回滚；
    // 连接随后被 KILL / ping 失败 → 池丢弃。
    let _ = tx;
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
        // 兜底路径：业务体中途 `?` / panic / 任务取消导致守卫未走显式
        // 收尾。同步 Drop 无法 await（sqlx 事务也无法转入 'static 的
        // spawn 清理任务），安全链由三层既有机制闭合：
        //
        // 1. abort watchdog：显式收尾未发生 → 不再对（可能已归还/复用
        //    的）连接发 KILL，防误杀；
        // 2. tx 出作用域 drop → sqlx `Transaction::drop` 排队 ROLLBACK
        //    → 连接归还池时由 on-release ping flush 到服务器（未提交
        //    事务保证回滚，无残留行锁）；
        // 3. MySQL 会话变量残留（`innodb_lock_wait_timeout=5`）由连接池
        //    `after_release` 兜底检测（见 `digua_common_db::init_pool_with`）：
        //    偏离基线 → `Err` → sqlx `close_hard()` 丢弃该连接，绝不复用
        //    （sqlx 0.8.6 `PoolConnection::return_to_pool` 官方淘汰路径）。
        if let Some(h) = self.watchdog.take() {
            h.abort();
        }
        self.armed.store(false, Ordering::Release);
        // self.tx 出作用域 drop（见上）。
    }
}

/// spawn 总时长 watchdog：deadline 后若仍 armed，则从池内**另一条**
/// 连接发送 `KILL CONNECTION <victim>`（数据库端终止语句 + 回滚事务 +
/// 释放行锁），并置 killed 供收尾归因。
#[cfg(feature = "mysql")]
fn spawn_watchdog(
    pool: sqlx::MySqlPool,
    conn_id: u64,
    armed: Arc<AtomicBool>,
    killed: Arc<AtomicBool>,
    deadline: Duration,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        tokio::time::sleep(deadline).await;
        // disarm（正常收尾）先于我们醒来 → 不触发。
        if !armed.swap(false, Ordering::AcqRel) {
            return;
        }
        killed.store(true, Ordering::Release);
        let sql = format!("KILL CONNECTION {conn_id}");
        for _ in 0..KILL_ATTEMPTS {
            match pool.acquire().await {
                Ok(mut conn) => {
                    let _ = sqlx::query(&sql).execute(&mut *conn).await;
                    return;
                }
                Err(_) => {
                    tokio::time::sleep(Duration::from_millis(KILL_RETRY_DELAY_MS)).await;
                }
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tx_total_timeout_marker_is_recognized() {
        let e = tx_total_timeout("total duration exceeded; connection killed");
        assert!(is_tx_total_timeout(&e));
        // 其他 IO 超时 / 非 watchdog 错误不误判。
        assert!(!is_tx_total_timeout(&Error::Io(std::io::Error::new(
            std::io::ErrorKind::TimedOut,
            "some other timeout",
        ))));
        assert!(!is_tx_total_timeout(&Error::Configuration("x".into())));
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
}
