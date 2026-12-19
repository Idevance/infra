use crate::models::Announcement;
use crate::store::{AnnouncementReadStore, AnnouncementReadStoreError, ReadOutcome};
use async_trait::async_trait;
use idevance_common_db::dialect::DialectKind;
use idevance_common_db::{db_execute, db_fetch_all, db_fetch_scalar, DbPool};
use sqlx::QueryBuilder;
use std::collections::HashSet;

/// `mark_delivered_read` 的写入与判定两条语句**共用**的"对当前用户可访问"条件
/// 片段：已投递给本人 + 本租户 + published + **未过期**（与 `get_delivered` /
/// `list_for_user(active=true)` / `unread_count` 同一组口径）。别名固定为
/// `d`（deliveries）与 `a`（announcements），占位符顺序：`d.user_id`、`a.tenant_id`。
/// （自 `db.rs` 逐字迁入，WP-1C-S3。）
const DELIVERED_ACCESSIBLE: &str = "d.user_id = ? AND a.tenant_id = ? AND a.status = 'published' \
     AND (a.expire_at IS NULL OR a.expire_at > NOW())";

/// `list_for_user` 的 SELECT 列与 JOIN 片段（自 `db.rs` 逐字迁入）。
const SELECT_COLS: &str = "SELECT a.id, a.title, a.body, a.publish_at, a.expire_at, \
       a.pinned, a.popover, a.status, a.created_by, a.created_at ";
const FROM_JOINS: &str = "FROM ntf_announcements a \
     JOIN ntf_announcement_deliveries d ON d.announcement_id = a.id";

/// SQL-backed `AnnouncementReadStore` implementation (MySQL / PostgreSQL via
/// `DbPool`). Preserves the exact SQL statements and semantics of the
/// original `db.rs` read-view functions: QueryBuilder listing with
/// COUNT==list shared predicates, `INSERT IGNORE` / `ON CONFLICT DO NOTHING`
/// read upserts, the write-first-then-classify `mark_delivered_read` flow,
/// and the anti-join unread count. Database-side `NOW()` predicates are kept
/// verbatim (not re-bound).
pub struct SqlAnnouncementReadStore {
    pool: DbPool,
}

impl SqlAnnouncementReadStore {
    pub fn new(pool: DbPool) -> Self {
        Self { pool }
    }

    pub fn pool(&self) -> &DbPool {
        &self.pool
    }
}

/// `list_for_user` 的共享 WHERE 谓词（自 `db.rs` 的 `push_user_filters` 逐字迁入）。
fn push_user_filters<'a, DB>(
    qb: &mut QueryBuilder<'a, DB>,
    user_id: &'a str,
    tenant_id: i64,
    pinned: Option<bool>,
    active: bool,
) where
    DB: sqlx::Database,
    DB::Arguments<'a>: sqlx::IntoArguments<'a, DB>,
    &'a str: sqlx::Encode<'a, DB> + sqlx::Type<DB>,
    i64: sqlx::Encode<'a, DB> + sqlx::Type<DB>,
    bool: sqlx::Encode<'a, DB> + sqlx::Type<DB>,
{
    qb.push(" WHERE d.user_id = ").push_bind(user_id);
    qb.push(" AND a.tenant_id = ").push_bind(tenant_id);
    qb.push(" AND a.status = 'published'");
    if let Some(p) = pinned {
        qb.push(" AND a.pinned = ").push_bind(p);
    }
    if active {
        qb.push(" AND (a.expire_at IS NULL OR a.expire_at > NOW())");
    }
}

#[async_trait]
impl AnnouncementReadStore for SqlAnnouncementReadStore {
    async fn list_for_user(
        &self,
        user_id: &str,
        tenant_id: i64,
        pinned: Option<bool>,
        active: bool,
        page: u32,
        size: u32,
    ) -> Result<(Vec<Announcement>, i64), AnnouncementReadStoreError> {
        let offset = ((page - 1) * size) as i64;
        let (mut items, total) = match &self.pool {
            #[cfg(feature = "mysql")]
            DbPool::Mysql(p) => {
                let mut cq = QueryBuilder::<sqlx::MySql>::new("SELECT COUNT(*) ");
                cq.push(FROM_JOINS);
                push_user_filters(&mut cq, user_id, tenant_id, pinned, active);
                let (total,): (i64,) = cq.build_query_as().fetch_one(p).await?;

                let mut pq = QueryBuilder::<sqlx::MySql>::new(SELECT_COLS);
                pq.push(FROM_JOINS);
                push_user_filters(&mut pq, user_id, tenant_id, pinned, active);
                pq.push(" ORDER BY a.pinned DESC, a.publish_at DESC, a.id DESC LIMIT ")
                    .push_bind(i64::from(size))
                    .push(" OFFSET ")
                    .push_bind(offset);
                let items: Vec<Announcement> = pq.build_query_as().fetch_all(p).await?;
                (items, total)
            }
            #[cfg(feature = "postgres")]
            DbPool::Postgres(p) => {
                let mut cq = QueryBuilder::<sqlx::Postgres>::new("SELECT COUNT(*) ");
                cq.push(FROM_JOINS);
                push_user_filters(&mut cq, user_id, tenant_id, pinned, active);
                let (total,): (i64,) = cq.build_query_as().fetch_one(p).await?;

                let mut pq = QueryBuilder::<sqlx::Postgres>::new(SELECT_COLS);
                pq.push(FROM_JOINS);
                push_user_filters(&mut pq, user_id, tenant_id, pinned, active);
                pq.push(" ORDER BY a.pinned DESC, a.publish_at DESC, a.id DESC LIMIT ")
                    .push_bind(i64::from(size))
                    .push(" OFFSET ")
                    .push_bind(offset);
                let items: Vec<Announcement> = pq.build_query_as().fetch_all(p).await?;
                (items, total)
            }
            other => {
                return Err(AnnouncementReadStoreError::Backend(format!(
                    "notification-service: dialect {other:?} is not enabled for list_for_user"
                )))
            }
        };
        // `read` 非存储列：批量填已读标记（用户 read 记录量级有限，HashSet 足够）。
        let read_ids: Vec<(i64,)> = db_fetch_all!(
            &self.pool,
            (i64,),
            "SELECT announcement_id FROM ntf_announcement_reads WHERE user_id = ?",
            user_id
        )?;
        let read_ids: HashSet<i64> = read_ids.into_iter().map(|(id,)| id).collect();
        for item in &mut items {
            item.read = read_ids.contains(&item.id);
        }
        Ok((items, total))
    }

    async fn mark_all_read(
        &self,
        user_id: &str,
        tenant_id: i64,
    ) -> Result<u64, AnnouncementReadStoreError> {
        const SQL_MYSQL: &str = "INSERT IGNORE INTO ntf_announcement_reads \
             (announcement_id, user_id, read_at) \
             SELECT a.id, ?, NOW() FROM ntf_announcements a \
             JOIN ntf_announcement_deliveries d ON d.announcement_id = a.id \
             WHERE d.user_id = ? AND a.tenant_id = ? AND a.status='published' \
               AND (a.expire_at IS NULL OR a.expire_at > NOW())";
        const SQL_PG: &str = "INSERT INTO ntf_announcement_reads \
             (announcement_id, user_id, read_at) \
             SELECT a.id, ?, NOW() FROM ntf_announcements a \
             JOIN ntf_announcement_deliveries d ON d.announcement_id = a.id \
             WHERE d.user_id = ? AND a.tenant_id = ? AND a.status='published' \
               AND (a.expire_at IS NULL OR a.expire_at > NOW()) \
             ON CONFLICT (announcement_id, user_id) DO NOTHING";

        let sql = match self.pool.dialect() {
            DialectKind::Postgres => SQL_PG,
            _ => SQL_MYSQL,
        };
        Ok(db_execute!(&self.pool, sql, user_id, user_id, tenant_id)?)
    }

    async fn mark_delivered_read(
        &self,
        ann_id: i64,
        user_id: &str,
        tenant_id: i64,
    ) -> Result<ReadOutcome, AnnouncementReadStoreError> {
        // 归属表 #8：INSERT IGNORE 仅 MySQL 有；PG 用 ON CONFLICT DO NOTHING。
        let insert_sql = match self.pool.dialect() {
            DialectKind::Postgres => format!(
                "INSERT INTO ntf_announcement_reads \
                 (announcement_id, user_id, read_at) \
                 SELECT d.announcement_id, ?, NOW() \
                 FROM ntf_announcement_deliveries d \
                 JOIN ntf_announcements a ON a.id = d.announcement_id \
                 WHERE d.announcement_id = ? AND {DELIVERED_ACCESSIBLE} \
                 ON CONFLICT (announcement_id, user_id) DO NOTHING"
            ),
            _ => format!(
                "INSERT IGNORE INTO ntf_announcement_reads \
                 (announcement_id, user_id, read_at) \
                 SELECT d.announcement_id, ?, NOW() \
                 FROM ntf_announcement_deliveries d \
                 JOIN ntf_announcements a ON a.id = d.announcement_id \
                 WHERE d.announcement_id = ? AND {DELIVERED_ACCESSIBLE}"
            ),
        };
        let affected = db_execute!(&self.pool, insert_sql, user_id, ann_id, user_id, tenant_id)?;
        if affected > 0 {
            return Ok(ReadOutcome::NewlyRead);
        }
        let already_read: i64 = db_fetch_scalar!(
            &self.pool,
            i64,
            format!(
                "SELECT COUNT(*) FROM ntf_announcement_reads r \
                 JOIN ntf_announcement_deliveries d \
                   ON d.announcement_id = r.announcement_id AND d.user_id = r.user_id \
                 JOIN ntf_announcements a ON a.id = r.announcement_id \
                 WHERE r.announcement_id = ? AND {DELIVERED_ACCESSIBLE}"
            ),
            ann_id,
            user_id,
            tenant_id
        )?;
        Ok(if already_read > 0 {
            ReadOutcome::AlreadyRead
        } else {
            ReadOutcome::Inaccessible
        })
    }

    async fn unread_count(
        &self,
        user_id: &str,
        tenant_id: i64,
    ) -> Result<i64, AnnouncementReadStoreError> {
        let rows: Vec<(i64,)> = db_fetch_all!(
            &self.pool,
            (i64,),
            "SELECT COUNT(*) FROM ntf_announcement_deliveries d \
             JOIN ntf_announcements a ON a.id = d.announcement_id \
             LEFT JOIN ntf_announcement_reads r \
               ON r.announcement_id = d.announcement_id AND r.user_id = d.user_id \
             WHERE d.user_id = ? AND a.tenant_id = ? AND a.status = 'published' \
               AND (a.expire_at IS NULL OR a.expire_at > NOW()) \
               AND r.announcement_id IS NULL",
            user_id,
            tenant_id
        )?;
        Ok(rows.into_iter().next().map(|(c,)| c).unwrap_or(0))
    }
}
