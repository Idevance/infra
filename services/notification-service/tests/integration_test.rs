//! 端到端 DB 流程（需要 MySQL/Redis env，CI 或本地共享容器跑）：
//! 创建（写 tenant_id）→ 投递 → 已读（投递关系校验）→ 未读数 Redis 联动。

use digua_jwt_ctx::TenantScope;
use notification_service::config::AppConfig;
use notification_service::db::{Db, ReadOutcome};
use notification_service::models::{CreateAnnouncement, ScopeInput, ScopeType};
use notification_service::redis_cli::RedisCli;

#[tokio::test]
#[ignore = "requires MySQL/Redis + DATABASE_URL/REDIS_URL env; run with --include-ignored"]
async fn create_then_deliver_then_read_flow() {
    let cfg = AppConfig::load().expect("DATABASE_URL and REDIS_URL must be set");
    let db = Db::connect(&cfg.mysql.url, cfg.mysql.max_connections)
        .await
        .unwrap();
    let r = RedisCli::connect(&cfg.redis.url).await.unwrap();
    let id = db
        .create_announcement(
            &CreateAnnouncement {
                title: "T".into(),
                body: "B".into(),
                publish_at: chrono::Utc::now() - chrono::Duration::seconds(1),
                expire_at: None,
                pinned: true,
                popover: true,
                recipients: vec![ScopeInput {
                    scope_type: ScopeType::User,
                    scope_id: "42".into(),
                }],
            },
            1,
            "9001".into(),
        )
        .await
        .unwrap();
    // 事实校验：INSERT 落了可信 tenant_id（不再依赖 DB DEFAULT 1）。
    let ann = db
        .get_in_tenant(id, &TenantScope::Single(1))
        .await
        .unwrap()
        .expect("row must exist");
    assert_eq!(ann.title, "T");

    // 已读必须以投递为前提：未投递时 0 行。
    let not_delivered = db.mark_delivered_read(id, "42", 1).await.unwrap();
    assert_eq!(
        not_delivered,
        ReadOutcome::Inaccessible,
        "未投递用户不得创建 read 记录"
    );

    let mut users = std::collections::HashSet::new();
    users.insert("42".to_string());
    db.insert_deliveries(id, &users).await.unwrap();
    let delivered = db.mark_delivered_read(id, "42", 1).await.unwrap();
    assert_eq!(
        delivered,
        ReadOutcome::NewlyRead,
        "已投递用户首次已读新增记录"
    );

    r.decr_unread_floor0("42".into()).await.unwrap();
    assert!(r.get_unread("42".into()).await.unwrap() <= 0);
}
