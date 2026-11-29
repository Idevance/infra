use digua_common_db::DbPool;
use digua_common_event::events::IamUserCreated;
use digua_common_event::{Envelope, HandlerError, MySqlOutboxRepo};
use tracing::warn;

use crate::redis_cli::RedisCli;
use crate::service::announcement_service::ensure_welcome_for_user;

pub async fn handle_iam_user_created(
    pool: &DbPool,
    redis: &RedisCli,
    outbox_repo: &MySqlOutboxRepo,
    env: &Envelope<IamUserCreated>,
) -> Result<(), HandlerError> {
    // tenant_id 必须来自事件 envelope（IAM 发出时 with_tenant_id 写入），
    // 解析失败 → 丢弃事件（warn 记录），绝不以 DEFAULT 1 兜底落库。
    let Some(tenant_id) = env
        .tenant_id
        .as_deref()
        .and_then(|s| s.parse::<i64>().ok())
    else {
        warn!(
            event_id = %env.event_id,
            user_id = %env.payload.user_id,
            "iam.user.created envelope has no valid tenant_id, skipping welcome announcement"
        );
        return Ok(());
    };
    // ensure_welcome_for_user 已内部按方言用 INSERT IGNORE / ON DUPLICATE KEY
    // （MySQL）或 ON CONFLICT DO NOTHING（PG）吸收幂等冲突；任何漏出的 sqlx
    // 错误都视为 DB 抖动（瞬时），让 broker 重投（bounded 3 次后升 DLQ）。
    ensure_welcome_for_user(
        pool,
        redis,
        outbox_repo,
        env.event_id,
        tenant_id,
        &env.payload.user_id,
        &env.payload,
        env.occurred_at,
    )
    .await
    .map_err(|e| {
        warn!(error = %e, event_id = %env.event_id, "welcome handler failed");
        HandlerError::Transient(e.to_string())
    })?;
    Ok(())
}
