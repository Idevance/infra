//! `POST /notification/internal/notifications` 的领域校验与单事务落库。
//!
//! 语义与 `ensure_welcome_for_user`（`iam.user.created` → 欢迎公告）同款：
//! 同一数据库事务内完成「幂等占位（tenant_id + dedupe_key） + `published` 公告 +
//! recipients(user) + deliveries + outbox `NotificationAnnouncementPublished`」。
//! 显式双臂（MySQL / PostgreSQL）：基座层没有跨方言事务抽象。
//!
//! 协议：`IVP-AI-PM-NOTIFICATION-001`。

use chrono::{DateTime, SecondsFormat, Utc};
use idevance_common_db::DbPool;
use idevance_common_event::events::NotificationAnnouncementPublished;
use idevance_common_event::{AnyTx, Envelope, MySqlOutboxRepo, OutboxRepo};
use sha2::{Digest, Sha256};
use std::collections::HashSet;

pub const MAX_DEDUPE_KEY_CHARS: usize = 200;
pub const MAX_TITLE_CHARS: usize = 200;
pub const MAX_BODY_CHARS: usize = 4000;
pub const MAX_RECIPIENTS: usize = 500;
pub const MAX_USER_ID_CHARS: usize = 32;
pub const MAX_CREATED_BY_CHARS: usize = 32;
pub const DEFAULT_CREATED_BY: &str = "system";

/// 线路层解析后的原始请求（尚未校验）。
#[derive(Debug, Clone)]
pub struct InternalNotificationDraft {
    pub dedupe_key: String,
    pub title: String,
    pub body: String,
    /// `recipients[].user_id` 原样列表（可能含重复 / 空白项）。
    pub recipients: Vec<String>,
    pub pinned: bool,
    pub popover: bool,
    pub created_by: Option<String>,
    pub publish_at: Option<DateTime<Utc>>,
    pub expire_at: Option<DateTime<Utc>>,
}

/// 校验并归一化后的投递输入。
#[derive(Debug, Clone)]
pub struct NewInternalNotification {
    pub dedupe_key: String,
    pub title: String,
    pub body: String,
    /// 去重后的收件人（保留首次出现顺序）。
    pub recipients: Vec<String>,
    pub pinned: bool,
    pub popover: bool,
    pub created_by: String,
    pub expire_at: Option<DateTime<Utc>>,
    /// 归一化载荷的 sha256 十六进制指纹（同一 dedupe_key 载荷不一致 → 409）。
    pub fingerprint: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InternalNotificationOutcome {
    /// 本次新建并发布。
    Created {
        id: i64,
        published_at: DateTime<Utc>,
        recipient_count: i64,
    },
    /// 幂等命中：同 tenant + dedupe_key + 同载荷指纹，返回既有记录。
    Duplicate {
        id: i64,
        published_at: DateTime<Utc>,
        recipient_count: i64,
    },
    /// 同 tenant + dedupe_key 已存在但载荷指纹不同。
    Conflict,
}

#[derive(Debug)]
pub enum InternalNotificationStoreError {
    Database(sqlx::Error),
    Outbox(String),
    UnsupportedDialect(String),
}

impl From<sqlx::Error> for InternalNotificationStoreError {
    fn from(e: sqlx::Error) -> Self {
        Self::Database(e)
    }
}

impl std::fmt::Display for InternalNotificationStoreError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Database(e) => write!(f, "database: {e}"),
            Self::Outbox(e) => write!(f, "outbox: {e}"),
            Self::UnsupportedDialect(d) => write!(f, "dialect {d} is not enabled"),
        }
    }
}

impl std::error::Error for InternalNotificationStoreError {}

/// 校验并归一化内部投递请求。错误信息面向调用方（400 INVALID_ARGUMENT）。
pub fn validate_internal_notification(
    draft: InternalNotificationDraft,
    now: DateTime<Utc>,
) -> Result<NewInternalNotification, String> {
    if draft.dedupe_key.trim().is_empty() {
        return Err("dedupe_key is required".into());
    }
    if draft.dedupe_key.chars().count() > MAX_DEDUPE_KEY_CHARS {
        return Err(format!(
            "dedupe_key must be at most {MAX_DEDUPE_KEY_CHARS} characters"
        ));
    }
    if draft.dedupe_key.chars().any(|c| c.is_control()) {
        return Err("dedupe_key must not contain control characters".into());
    }

    if draft.title.trim().is_empty() {
        return Err("title is required".into());
    }
    if draft.title.chars().count() > MAX_TITLE_CHARS {
        return Err(format!(
            "title must be at most {MAX_TITLE_CHARS} characters"
        ));
    }

    if draft.body.trim().is_empty() {
        return Err("body is required".into());
    }
    if draft.body.chars().count() > MAX_BODY_CHARS {
        return Err(format!("body must be at most {MAX_BODY_CHARS} characters"));
    }

    if draft.recipients.is_empty() || draft.recipients.len() > MAX_RECIPIENTS {
        return Err(format!(
            "recipients must contain between 1 and {MAX_RECIPIENTS} items"
        ));
    }
    let mut seen: HashSet<String> = HashSet::with_capacity(draft.recipients.len());
    let mut recipients: Vec<String> = Vec::with_capacity(draft.recipients.len());
    for user_id in draft.recipients {
        if user_id.trim().is_empty() {
            return Err("recipients[].user_id is required".into());
        }
        if user_id.chars().count() > MAX_USER_ID_CHARS {
            return Err(format!(
                "recipients[].user_id must be at most {MAX_USER_ID_CHARS} characters"
            ));
        }
        if user_id.chars().any(|c| c.is_control()) {
            return Err("recipients[].user_id must not contain control characters".into());
        }
        if seen.insert(user_id.clone()) {
            recipients.push(user_id);
        }
    }

    let created_by = match draft.created_by {
        None => DEFAULT_CREATED_BY.to_string(),
        Some(cb) => {
            if cb.trim().is_empty() {
                return Err("created_by must not be empty when provided".into());
            }
            if cb.chars().count() > MAX_CREATED_BY_CHARS {
                return Err(format!(
                    "created_by must be at most {MAX_CREATED_BY_CHARS} characters"
                ));
            }
            if cb.chars().any(|c| c.is_control()) {
                return Err("created_by must not contain control characters".into());
            }
            cb
        }
    };

    // v0.1 只支持即时发布：未来 publish_at 的调度语义（TBD-6）不在本端点范围内，
    // 显式拒绝而不是悄悄提前发布。
    if let Some(publish_at) = draft.publish_at {
        if publish_at > now {
            return Err("publish_at in the future is not supported in v0.1".into());
        }
    }
    if let Some(expire_at) = draft.expire_at {
        if expire_at <= now {
            return Err("expire_at must be later than publish_at".into());
        }
    }

    let fingerprint = payload_fingerprint(
        &draft.title,
        &draft.body,
        &recipients,
        draft.pinned,
        draft.popover,
        &created_by,
        draft.publish_at,
        draft.expire_at,
    );

    Ok(NewInternalNotification {
        dedupe_key: draft.dedupe_key,
        title: draft.title,
        body: draft.body,
        recipients,
        pinned: draft.pinned,
        popover: draft.popover,
        created_by,
        expire_at: draft.expire_at,
        fingerprint,
    })
}

/// 归一化载荷指纹：收件人集合按字典序排序（与顺序无关），时间戳归一化为 UTC 秒级 RFC 3339。
#[allow(clippy::too_many_arguments)]
pub fn payload_fingerprint(
    title: &str,
    body: &str,
    recipients: &[String],
    pinned: bool,
    popover: bool,
    created_by: &str,
    publish_at: Option<DateTime<Utc>>,
    expire_at: Option<DateTime<Utc>>,
) -> String {
    let mut sorted_recipients: Vec<&str> = recipients.iter().map(String::as_str).collect();
    sorted_recipients.sort_unstable();
    let fmt_ts = |t: Option<DateTime<Utc>>| t.map(|t| t.to_rfc3339_opts(SecondsFormat::Secs, true));
    let canonical = serde_json::json!({
        "v": 1,
        "title": title,
        "body": body,
        "recipients": sorted_recipients,
        "pinned": pinned,
        "popover": popover,
        "created_by": created_by,
        "publish_at": fmt_ts(publish_at),
        "expire_at": fmt_ts(expire_at),
    });
    let bytes = serde_json::to_vec(&canonical).expect("canonical payload is always serializable");
    let digest = Sha256::digest(&bytes);
    let mut hex = String::with_capacity(digest.len() * 2);
    for b in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut hex, "{b:02x}");
    }
    hex
}

/// 单事务创建或取回内部通知。
///
/// `published_at` 由调用方传入（已截断到秒），保证首次写入、outbox 与幂等重放读到同一时间值。
pub async fn create_or_get_internal_notification(
    pool: &DbPool,
    outbox_repo: &MySqlOutboxRepo,
    tenant_id: i64,
    input: &NewInternalNotification,
    published_at: DateTime<Utc>,
) -> Result<InternalNotificationOutcome, InternalNotificationStoreError> {
    match pool {
        #[cfg(feature = "mysql")]
        DbPool::Mysql(p) => {
            create_or_get_internal_notification_mysql(
                p,
                outbox_repo,
                tenant_id,
                input,
                published_at,
            )
            .await
        }
        #[cfg(feature = "postgres")]
        DbPool::Postgres(p) => {
            create_or_get_internal_notification_pg(p, outbox_repo, tenant_id, input, published_at)
                .await
        }
        other => Err(InternalNotificationStoreError::UnsupportedDialect(format!(
            "{other:?}"
        ))),
    }
}

#[cfg(feature = "mysql")]
async fn create_or_get_internal_notification_mysql(
    pool: &sqlx::MySqlPool,
    outbox_repo: &MySqlOutboxRepo,
    tenant_id: i64,
    input: &NewInternalNotification,
    published_at: DateTime<Utc>,
) -> Result<InternalNotificationOutcome, InternalNotificationStoreError> {
    let mut tx = pool.begin().await?;

    // 1. 幂等占位：同 (tenant_id, dedupe_key) 已存在时为空更新（不改任何列）。
    //    注意：不依赖 rows_affected 判定重复——sqlx 的 MySQL 连接启用
    //    CLIENT_FOUND_ROWS，空更新在驱动层仍可能报告受影响行数；改由下一步
    //    锁定读 announcement_id 是否为 0 区分「本次插入的占位」与「既有已提交记录」。
    sqlx::query(
        "INSERT INTO ntf_internal_notification_dedupe \
         (tenant_id, dedupe_key, payload_fingerprint, announcement_id, recipient_count, published_at, created_at) \
         VALUES (?, ?, ?, 0, 0, ?, NOW()) \
         ON DUPLICATE KEY UPDATE tenant_id = tenant_id",
    )
    .bind(tenant_id)
    .bind(&input.dedupe_key)
    .bind(&input.fingerprint)
    .bind(published_at)
    .execute(&mut *tx)
    .await?;

    // 2. 锁定读占位行（FOR UPDATE 读最新已提交版本；并发同键时在此等待先到事务提交）：
    //    announcement_id == 0 → 本事务刚插入的占位，继续创建；
    //    announcement_id > 0  → 既有已提交记录，按载荷指纹返回幂等命中或冲突。
    let (stored_fp, existing_ann_id, existing_count, existing_published_at): (
        String,
        i64,
        i64,
        DateTime<Utc>,
    ) = sqlx::query_as(
        "SELECT payload_fingerprint, announcement_id, recipient_count, published_at \
         FROM ntf_internal_notification_dedupe \
         WHERE tenant_id = ? AND dedupe_key = ? FOR UPDATE",
    )
    .bind(tenant_id)
    .bind(&input.dedupe_key)
    .fetch_one(&mut *tx)
    .await?;
    if existing_ann_id > 0 {
        tx.rollback().await?;
        return Ok(dedupe_outcome(
            stored_fp,
            existing_ann_id,
            existing_count,
            existing_published_at,
            &input.fingerprint,
        ));
    }
    // 3. 创建 published 公告（publish_at = 生效时间 = published_at）。
    let res = sqlx::query(
        "INSERT INTO ntf_announcements \
         (tenant_id, title, body, publish_at, expire_at, pinned, popover, status, created_by, created_at) \
         VALUES (?, ?, ?, ?, ?, ?, ?, 'published', ?, NOW())",
    )
    .bind(tenant_id)
    .bind(&input.title)
    .bind(&input.body)
    .bind(published_at)
    .bind(input.expire_at)
    .bind(input.pinned)
    .bind(input.popover)
    .bind(&input.created_by)
    .execute(&mut *tx)
    .await?;
    let ann_id = res.last_insert_id() as i64;

    // 4. 收件人范围（scope_type=user，原样投递）。
    for user_id in &input.recipients {
        sqlx::query(
            "INSERT INTO ntf_announcement_recipients (announcement_id, scope_type, scope_id) \
             VALUES (?, 'user', ?)",
        )
        .bind(ann_id)
        .bind(user_id)
        .execute(&mut *tx)
        .await?;
    }

    // 5. 投递记录。
    insert_deliveries_mysql(&mut tx, ann_id, &input.recipients).await?;

    // 6. 回填幂等占位的结果字段。
    let recipient_count = input.recipients.len() as i64;
    sqlx::query(
        "UPDATE ntf_internal_notification_dedupe \
         SET announcement_id = ?, recipient_count = ? \
         WHERE tenant_id = ? AND dedupe_key = ?",
    )
    .bind(ann_id)
    .bind(recipient_count)
    .bind(tenant_id)
    .bind(&input.dedupe_key)
    .execute(&mut *tx)
    .await?;

    // 7. 同事务 outbox 事件（既有 announcement consumer 负责 WS 推送）。
    let mut envelope = Envelope::new(
        "notification-service",
        NotificationAnnouncementPublished {
            announcement_id: ann_id,
            title: input.title.clone(),
            pinned: input.pinned,
            popover: input.popover,
            user_ids: serde_json::json!(input.recipients),
        },
    );
    outbox_repo
        .enqueue(&mut AnyTx::Mysql(&mut tx), &mut envelope)
        .await
        .map_err(|e| InternalNotificationStoreError::Outbox(e.to_string()))?;

    tx.commit().await?;
    Ok(InternalNotificationOutcome::Created {
        id: ann_id,
        published_at,
        recipient_count,
    })
}

/// 既有已提交的幂等记录 → 幂等命中（同指纹）或冲突（异指纹）。
fn dedupe_outcome(
    stored_fingerprint: String,
    announcement_id: i64,
    recipient_count: i64,
    published_at: DateTime<Utc>,
    incoming_fingerprint: &str,
) -> InternalNotificationOutcome {
    if stored_fingerprint != incoming_fingerprint {
        return InternalNotificationOutcome::Conflict;
    }
    InternalNotificationOutcome::Duplicate {
        id: announcement_id,
        published_at,
        recipient_count,
    }
}

#[cfg(feature = "mysql")]
async fn insert_deliveries_mysql(
    conn: &mut sqlx::MySqlConnection,
    ann_id: i64,
    users: &[String],
) -> Result<(), sqlx::Error> {
    if users.is_empty() {
        return Ok(());
    }
    let mut qb = sqlx::QueryBuilder::<sqlx::MySql>::new(
        "INSERT IGNORE INTO ntf_announcement_deliveries \
         (announcement_id, user_id, delivered_at) ",
    );
    qb.push_values(users.iter(), |mut b, uid| {
        b.push_bind(ann_id).push_bind(uid).push("NOW()");
    });
    qb.build().execute(conn).await?;
    Ok(())
}

#[cfg(feature = "postgres")]
async fn create_or_get_internal_notification_pg(
    pool: &sqlx::PgPool,
    outbox_repo: &MySqlOutboxRepo,
    tenant_id: i64,
    input: &NewInternalNotification,
    published_at: DateTime<Utc>,
) -> Result<InternalNotificationOutcome, InternalNotificationStoreError> {
    let mut tx = pool.begin().await?;

    // 1. 幂等占位：ON CONFLICT DO NOTHING（并发同键时在此等待先到事务提交/回滚）。
    sqlx::query(
        "INSERT INTO ntf_internal_notification_dedupe \
         (tenant_id, dedupe_key, payload_fingerprint, announcement_id, recipient_count, published_at, created_at) \
         VALUES ($1, $2, $3, 0, 0, $4, NOW()) \
         ON CONFLICT (tenant_id, dedupe_key) DO NOTHING",
    )
    .bind(tenant_id)
    .bind(&input.dedupe_key)
    .bind(&input.fingerprint)
    .bind(published_at)
    .execute(&mut *tx)
    .await?;

    // 2. 锁定读占位行（与 MySQL 臂同一判定：announcement_id == 0 为本次新占位，
    //    > 0 为既有已提交记录）。
    let (stored_fp, existing_ann_id, existing_count, existing_published_at): (
        String,
        i64,
        i64,
        DateTime<Utc>,
    ) = sqlx::query_as(
        "SELECT payload_fingerprint, announcement_id, recipient_count, published_at \
         FROM ntf_internal_notification_dedupe \
         WHERE tenant_id = $1 AND dedupe_key = $2 FOR UPDATE",
    )
    .bind(tenant_id)
    .bind(&input.dedupe_key)
    .fetch_one(&mut *tx)
    .await?;
    if existing_ann_id > 0 {
        tx.rollback().await?;
        return Ok(dedupe_outcome(
            stored_fp,
            existing_ann_id,
            existing_count,
            existing_published_at,
            &input.fingerprint,
        ));
    }

    // 3. 创建 published 公告（PG 无 last_insert_id()：RETURNING id）。
    let (ann_id,): (i64,) = sqlx::query_as(
        "INSERT INTO ntf_announcements \
         (tenant_id, title, body, publish_at, expire_at, pinned, popover, status, created_by, created_at) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, 'published', $8, NOW()) RETURNING id",
    )
    .bind(tenant_id)
    .bind(&input.title)
    .bind(&input.body)
    .bind(published_at)
    .bind(input.expire_at)
    .bind(input.pinned)
    .bind(input.popover)
    .bind(&input.created_by)
    .fetch_one(&mut *tx)
    .await?;

    // 4. 收件人范围（scope_type=user）。
    for user_id in &input.recipients {
        sqlx::query(
            "INSERT INTO ntf_announcement_recipients (announcement_id, scope_type, scope_id) \
             VALUES ($1, 'user', $2)",
        )
        .bind(ann_id)
        .bind(user_id)
        .execute(&mut *tx)
        .await?;
    }

    // 5. 投递记录（ON CONFLICT DO NOTHING 幂等批插）。
    insert_deliveries_pg(&mut tx, ann_id, &input.recipients).await?;

    // 6. 回填幂等占位的结果字段。
    let recipient_count = input.recipients.len() as i64;
    sqlx::query(
        "UPDATE ntf_internal_notification_dedupe \
         SET announcement_id = $1, recipient_count = $2 \
         WHERE tenant_id = $3 AND dedupe_key = $4",
    )
    .bind(ann_id)
    .bind(recipient_count)
    .bind(tenant_id)
    .bind(&input.dedupe_key)
    .execute(&mut *tx)
    .await?;

    // 7. 同事务 outbox 事件。
    let mut envelope = Envelope::new(
        "notification-service",
        NotificationAnnouncementPublished {
            announcement_id: ann_id,
            title: input.title.clone(),
            pinned: input.pinned,
            popover: input.popover,
            user_ids: serde_json::json!(input.recipients),
        },
    );
    outbox_repo
        .enqueue(&mut AnyTx::Postgres(&mut tx), &mut envelope)
        .await
        .map_err(|e| InternalNotificationStoreError::Outbox(e.to_string()))?;

    tx.commit().await?;
    Ok(InternalNotificationOutcome::Created {
        id: ann_id,
        published_at,
        recipient_count,
    })
}

#[cfg(feature = "postgres")]
async fn insert_deliveries_pg(
    conn: &mut sqlx::PgConnection,
    ann_id: i64,
    users: &[String],
) -> Result<(), sqlx::Error> {
    if users.is_empty() {
        return Ok(());
    }
    let mut qb = sqlx::QueryBuilder::<sqlx::Postgres>::new(
        "INSERT INTO ntf_announcement_deliveries \
         (announcement_id, user_id, delivered_at) ",
    );
    qb.push_values(users.iter(), |mut b, uid| {
        b.push_bind(ann_id).push_bind(uid).push("NOW()");
    });
    qb.push(" ON CONFLICT DO NOTHING");
    qb.build().execute(conn).await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    fn now() -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2027, 1, 2, 8, 0, 0).unwrap()
    }

    fn draft() -> InternalNotificationDraft {
        InternalNotificationDraft {
            dedupe_key: "pm:notification:abc".into(),
            title: "任务执行完成".into(),
            body: "项目 alpha 的 Run 已完成。".into(),
            recipients: vec!["u1".into(), "u2".into()],
            pinned: false,
            popover: false,
            created_by: Some("pm-api".into()),
            publish_at: None,
            expire_at: None,
        }
    }

    #[test]
    fn validate_normalizes_defaults_and_dedupes_recipients() {
        let mut d = draft();
        d.created_by = None;
        d.recipients = vec!["u1".into(), "u2".into(), "u1".into()];
        let out = validate_internal_notification(d, now()).unwrap();
        assert_eq!(out.created_by, "system");
        assert_eq!(out.recipients, vec!["u1".to_string(), "u2".to_string()]);
        assert_eq!(out.fingerprint.len(), 64);
    }

    #[test]
    fn fingerprint_is_order_insensitive_but_payload_sensitive() {
        let a = validate_internal_notification(draft(), now()).unwrap();
        let mut d = draft();
        d.recipients = vec!["u2".into(), "u1".into()];
        let b = validate_internal_notification(d, now()).unwrap();
        assert_eq!(a.fingerprint, b.fingerprint);

        let mut d = draft();
        d.title = "另一个标题".into();
        let c = validate_internal_notification(d, now()).unwrap();
        assert_ne!(a.fingerprint, c.fingerprint);
    }

    #[test]
    fn validate_rejects_invalid_fields() {
        let mut d = draft();
        d.title = "   ".into();
        assert!(validate_internal_notification(d, now()).is_err());

        let mut d = draft();
        d.body = "x".repeat(MAX_BODY_CHARS + 1);
        assert!(validate_internal_notification(d, now()).is_err());

        let mut d = draft();
        d.title = "x".repeat(MAX_TITLE_CHARS + 1);
        assert!(validate_internal_notification(d, now()).is_err());

        let mut d = draft();
        d.dedupe_key = "k".repeat(MAX_DEDUPE_KEY_CHARS + 1);
        assert!(validate_internal_notification(d, now()).is_err());

        let mut d = draft();
        d.recipients = vec![];
        assert!(validate_internal_notification(d, now()).is_err());

        let mut d = draft();
        d.recipients = (0..=MAX_RECIPIENTS).map(|i| format!("u{i}")).collect();
        assert!(validate_internal_notification(d, now()).is_err());

        let mut d = draft();
        d.recipients = vec!["u".repeat(MAX_USER_ID_CHARS + 1)];
        assert!(validate_internal_notification(d, now()).is_err());

        let mut d = draft();
        d.created_by = Some("  ".into());
        assert!(validate_internal_notification(d, now()).is_err());

        let mut d = draft();
        d.publish_at = Some(now() + chrono::Duration::seconds(60));
        assert!(validate_internal_notification(d, now()).is_err());

        let mut d = draft();
        d.expire_at = Some(now() - chrono::Duration::seconds(1));
        assert!(validate_internal_notification(d, now()).is_err());
    }

    #[test]
    fn past_publish_at_is_accepted() {
        let mut d = draft();
        d.publish_at = Some(now() - chrono::Duration::seconds(30));
        d.expire_at = Some(now() + chrono::Duration::hours(1));
        assert!(validate_internal_notification(d, now()).is_ok());
    }
}
