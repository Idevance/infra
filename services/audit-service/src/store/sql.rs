use crate::models::OperationLog;
use crate::store::{AuditEventStore, AuditStoreError, OperationLogStore, RetentionCounts};
use async_trait::async_trait;
use chrono::{DateTime, Utc};
use idevance_common_db::dialect::DialectKind;
use idevance_common_db::{
    db_execute, db_fetch_all, db_fetch_optional, db_fetch_scalar, db_qb_fetch_all, db_qb_fetch_one,
    DbPool,
};
use idevance_common_event::Envelope;

/// MySQL 幂等写入（依赖 `uk_audit_events_event_id`）。
/// WP-RELEASE-FIX-2 (TEN-P0-1)：落库 `env.tenant_id`（不再丢弃）。
const INSERT_EVENT_SQL_MYSQL: &str = "INSERT INTO audit_events \
     (tenant_id, event_id, event_type, occurred_at, trace_id, producer, payload_json) \
     VALUES (?, ?, ?, ?, ?, ?, ?) \
     ON DUPLICATE KEY UPDATE received_at = CURRENT_TIMESTAMP(3)";

/// PostgreSQL 幂等写入（`ON CONFLICT (event_id)` + json 列显式 cast）。
const INSERT_EVENT_SQL_POSTGRES: &str = "INSERT INTO audit_events \
     (tenant_id, event_id, event_type, occurred_at, trace_id, producer, payload_json) \
     VALUES (?, ?, ?, ?, ?, ?, ?::json) \
     ON CONFLICT (event_id) DO UPDATE SET received_at = CURRENT_TIMESTAMP(3)";

/// SQL-backed `AuditEventStore` (MySQL / PostgreSQL). SQL 逐字迁自
/// `consumer.rs`（WP-1C-S5）。
#[derive(Clone)]
pub struct SqlAuditEventStore {
    pool: DbPool,
}

impl SqlAuditEventStore {
    pub fn new(pool: DbPool) -> Self {
        Self { pool }
    }

    pub fn pool(&self) -> &DbPool {
        &self.pool
    }
}

#[async_trait]
impl AuditEventStore for SqlAuditEventStore {
    async fn persist(&self, env: &Envelope<serde_json::Value>) -> Result<(), AuditStoreError> {
        let sql = match self.pool.dialect() {
            DialectKind::Postgres => INSERT_EVENT_SQL_POSTGRES,
            _ => INSERT_EVENT_SQL_MYSQL,
        };

        let tenant_id: i64 = env
            .tenant_id
            .as_deref()
            .and_then(|s| s.parse::<i64>().ok())
            .filter(|t| *t > 0)
            .unwrap_or(1);

        // env.payload is already a serde_json::Value — bind it directly
        // （PG 分支的 `?::json` 由置位符改写器转成 `$7::json`）。
        db_execute!(
            &self.pool,
            sql,
            tenant_id,
            env.event_id.to_string(),
            &env.event_type,
            env.occurred_at,
            &env.trace_id,
            &env.producer,
            &env.payload
        )?;
        Ok(())
    }
}

/// SQL-backed `OperationLogStore` (MySQL / PostgreSQL). SQL 逐字迁自
/// `services/audit.rs`（读路径）与 `services/cleanup.rs`（保留期 COUNT 分档，
/// DELETE 清理路径**不迁**——`cleanup_sql` 字面量时间 C 级留真库）。
#[derive(Clone)]
pub struct SqlOperationLogStore {
    pool: DbPool,
}

impl SqlOperationLogStore {
    pub fn new(pool: DbPool) -> Self {
        Self { pool }
    }

    pub fn pool(&self) -> &DbPool {
        &self.pool
    }
}

#[async_trait]
impl OperationLogStore for SqlOperationLogStore {
    async fn get_user_logs(
        &self,
        user_id: &str,
        limit: i64,
    ) -> Result<Vec<OperationLog>, AuditStoreError> {
        let logs: Vec<OperationLog> = db_fetch_all!(
            &self.pool,
            OperationLog,
            "SELECT * FROM audit_operation_logs \
             WHERE user_id = ? \
             ORDER BY created_at DESC \
             LIMIT ?",
            user_id,
            limit
        )?;
        Ok(logs)
    }

    async fn get_by_id(&self, id: i64) -> Result<Option<OperationLog>, AuditStoreError> {
        let log: Option<OperationLog> = db_fetch_optional!(
            &self.pool,
            OperationLog,
            "SELECT * FROM audit_operation_logs WHERE id = ?",
            id
        )?;
        Ok(log)
    }

    async fn count(
        &self,
        user_id: Option<&str>,
        action: Option<&str>,
        resource: Option<&str>,
    ) -> Result<i64, AuditStoreError> {
        let count: (i64,) = db_qb_fetch_one!(&self.pool, (i64,), |qb| {
            qb.push("SELECT COUNT(*) FROM audit_operation_logs WHERE 1 = 1");
            if let Some(v) = user_id {
                qb.push(" AND user_id = ").push_bind(v);
            }
            if let Some(v) = action {
                qb.push(" AND action = ").push_bind(v);
            }
            if let Some(v) = resource {
                qb.push(" AND resource = ").push_bind(v);
            }
        })?;
        Ok(count.0)
    }

    async fn query(
        &self,
        user_id: Option<&str>,
        action: Option<&str>,
        resource: Option<&str>,
        start_time: Option<DateTime<Utc>>,
        end_time: Option<DateTime<Utc>>,
        limit: i64,
        offset: i64,
    ) -> Result<Vec<OperationLog>, AuditStoreError> {
        let logs: Vec<OperationLog> = db_qb_fetch_all!(&self.pool, OperationLog, |qb| {
            qb.push("SELECT * FROM audit_operation_logs WHERE 1 = 1");
            if let Some(v) = user_id {
                qb.push(" AND user_id = ").push_bind(v);
            }
            if let Some(v) = action {
                qb.push(" AND action = ").push_bind(v);
            }
            if let Some(v) = resource {
                qb.push(" AND resource = ").push_bind(v);
            }
            if let Some(v) = start_time {
                qb.push(" AND created_at >= ").push_bind(v);
            }
            if let Some(v) = end_time {
                qb.push(" AND created_at <= ").push_bind(v);
            }
            qb.push(" ORDER BY created_at DESC LIMIT ").push_bind(limit);
            qb.push(" OFFSET ").push_bind(offset);
        })?;
        Ok(logs)
    }

    async fn retention_counts(
        &self,
        hot_cutoff: DateTime<Utc>,
        warm_cutoff: DateTime<Utc>,
        cold_cutoff: DateTime<Utc>,
    ) -> Result<RetentionCounts, AuditStoreError> {
        let hot: i64 = db_fetch_scalar!(
            &self.pool,
            i64,
            "SELECT COUNT(*) FROM audit_operation_logs WHERE created_at >= ?",
            hot_cutoff
        )?;

        let warm: i64 = db_fetch_scalar!(
            &self.pool,
            i64,
            "SELECT COUNT(*) FROM audit_operation_logs WHERE created_at < ? AND created_at >= ?",
            hot_cutoff,
            warm_cutoff
        )?;

        let cold: i64 = db_fetch_scalar!(
            &self.pool,
            i64,
            "SELECT COUNT(*) FROM audit_operation_logs WHERE created_at < ? AND created_at >= ?",
            warm_cutoff,
            cold_cutoff
        )?;

        let expired: i64 = db_fetch_scalar!(
            &self.pool,
            i64,
            "SELECT COUNT(*) FROM audit_operation_logs WHERE created_at < ?",
            cold_cutoff
        )?;

        Ok(RetentionCounts {
            hot,
            warm,
            cold,
            expired,
        })
    }
}
