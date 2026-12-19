//! WP-LMMS-NOTIFICATION-SECURITY-CLOSURE 租户安全集成测试（MySQL 共享容器）。
//!
//! 覆盖规范 §3.8 全部场景：
//! 1. 租户 A 创建公告 → tenant_id 落库正确（不依赖 DEFAULT 1）
//! 2. 租户 B（普通用户 / 管理员）无法读取租户 A 的公告
//! 3. 租户 B 管理员无法撤销租户 A 的公告（UPDATE 双条件 id+tenant）
//! 4. 未接收用户无法读取公告详情（404 语义：None，不泄露存在性）
//! 5. 未接收用户无法标记公告已读（INSERT..SELECT 校验投递关系）
//! 6. 已发布公告可被接收用户读取
//! 7. pinned / active 查询过滤生效
//! 8. 未读数与数据库记录一致（deliveries − reads 差集）
//! 9. Redis 不可用 → DB 回退计数不误报 0（unread_count_db 即事实查询）
//!
//! 附：分页 total 语义（过滤命中总数，非当前页行数）。
//!
//! 本文件用 `create_announcement` / `get_delivered` / `revoke_in_tenant` /
//! `mark_delivered_read` / `list_for_user` / `unread_count_db` **真实服务端
//! 代码路径**驱动，手写 SQL 仅用于造数（改 expire_at）与行数断言。

mod common;

use idevance_jwt_ctx::TenantScope;
use notification_service::db::{Db, ReadOutcome};
use notification_service::models::{CreateAnnouncement, ScopeInput, ScopeType};

const TENANT_A: i64 = 7;
const TENANT_B: i64 = 8;

async fn setup_db() -> (Db, Option<common::MysqlContainer>) {
    let h = common::spawn_db().await;
    (h.db, h.container)
}

fn req(title: &str, recipients: Vec<ScopeInput>) -> CreateAnnouncement {
    CreateAnnouncement {
        title: title.into(),
        body: "security fixture".into(),
        publish_at: chrono::Utc::now() - chrono::Duration::seconds(1), // 立即 published
        expire_at: None,
        pinned: false,
        popover: false,
        recipients,
    }
}

fn to_user(uid: &str) -> ScopeInput {
    ScopeInput {
        scope_type: ScopeType::User,
        scope_id: uid.into(),
    }
}

/// 把公告置为已过期（造 active=false 场景；create_announcement 本身不支持）。
async fn expire_now(db: &Db, ann_id: i64) {
    let pool = common::mysql_pool(db);
    sqlx::query("UPDATE ntf_announcements SET expire_at = NOW() - INTERVAL 1 SECOND WHERE id = ?")
        .bind(ann_id)
        .execute(&pool)
        .await
        .unwrap();
}

async fn status_of(db: &Db, ann_id: i64) -> String {
    let pool = common::mysql_pool(db);
    let (st,): (String,) = sqlx::query_as("SELECT status FROM ntf_announcements WHERE id = ?")
        .bind(ann_id)
        .fetch_one(&pool)
        .await
        .unwrap();
    st
}

async fn reads_count(db: &Db, ann_id: i64, user_id: &str) -> i64 {
    let pool = common::mysql_pool(db);
    let (n,): (i64,) = sqlx::query_as(
        "SELECT COUNT(*) FROM ntf_announcement_reads WHERE announcement_id = ? AND user_id = ?",
    )
    .bind(ann_id)
    .bind(user_id)
    .fetch_one(&pool)
    .await
    .unwrap();
    n
}

async fn deliveries_count(db: &Db, ann_id: i64) -> i64 {
    let pool = common::mysql_pool(db);
    let (n,): (i64,) = sqlx::query_as(
        "SELECT COUNT(*) FROM ntf_announcement_deliveries WHERE announcement_id = ?",
    )
    .bind(ann_id)
    .fetch_one(&pool)
    .await
    .unwrap();
    n
}

// ── 1. 创建必须写入可信 tenant_id ─────────────────────────────────────────

#[tokio::test]
async fn create_writes_verified_tenant_id() {
    let (db, _c) = setup_db().await;
    let id = db
        .create_announcement(
            &req("A 公告", vec![to_user("a1")]),
            TENANT_A,
            "boss-a".into(),
        )
        .await
        .unwrap();

    // 租户 A 可见、租户 B 不可见 —— tenant_id 来自参数而非 DEFAULT 1。
    let in_a = db
        .get_in_tenant(id, &TenantScope::Single(TENANT_A))
        .await
        .unwrap();
    assert!(in_a.is_some(), "租户 A 应能读到自己的公告");
    let in_b = db
        .get_in_tenant(id, &TenantScope::Single(TENANT_B))
        .await
        .unwrap();
    assert!(in_b.is_none(), "租户 B 的管理员点查不得命中租户 A 公告");

    let pool = common::mysql_pool(&db);
    let (tid,): (i64,) = sqlx::query_as("SELECT tenant_id FROM ntf_announcements WHERE id = ?")
        .bind(id)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(tid, TENANT_A, "tenant_id 必须落库为创建者租户");
}

// ── 2+4. 跨租户 / 未接收用户不可读 ────────────────────────────────────────

#[tokio::test]
async fn cross_tenant_and_undelivered_users_cannot_read_detail() {
    let (db, _c) = setup_db().await;
    let id = db
        .create_announcement(
            &req("A 公告", vec![to_user("a1")]),
            TENANT_A,
            "boss-a".into(),
        )
        .await
        .unwrap();
    let mut users = std::collections::HashSet::new();
    users.insert("a1".to_string());
    db.insert_deliveries(id, &users).await.unwrap();

    // 租户 B 普通用户（即便伪造已投递记录也不属于其租户）
    assert!(
        db.get_delivered(id, TENANT_B, "a1")
            .await
            .unwrap()
            .is_none(),
        "跨租户用户不可读"
    );
    // 租户 A 内未接收用户
    assert!(
        db.get_delivered(id, TENANT_A, "stranger")
            .await
            .unwrap()
            .is_none(),
        "未接收用户不可读（不泄露存在性）"
    );
    // 接收用户可读
    let got = db.get_delivered(id, TENANT_A, "a1").await.unwrap();
    assert!(got.is_some(), "已接收用户可读已发布公告");
}

// ── 3. 跨租户撤销必须失效 ────────────────────────────────────────────────

#[tokio::test]
async fn cross_tenant_revoke_is_rejected() {
    let (db, _c) = setup_db().await;
    let id = db
        .create_announcement(
            &req("A 公告", vec![to_user("a1")]),
            TENANT_A,
            "boss-a".into(),
        )
        .await
        .unwrap();

    // 租户 B 管理员枚举 id 撤销 → 0 行受影响，状态不变
    let affected = db
        .revoke_in_tenant(id, &TenantScope::Single(TENANT_B))
        .await
        .unwrap();
    assert_eq!(affected, 0, "租户 B 撤销租户 A 公告必须 0 行");
    assert_eq!(
        status_of(&db, id).await,
        "published",
        "状态不得被跨租户篡改"
    );

    // 本租户撤销生效
    let affected = db
        .revoke_in_tenant(id, &TenantScope::Single(TENANT_A))
        .await
        .unwrap();
    assert_eq!(affected, 1, "本租户撤销应命中 1 行");
    assert_eq!(status_of(&db, id).await, "revoked");
}

// ── 5. 未接收用户不得创建 read 记录 ──────────────────────────────────────

#[tokio::test]
async fn undelivered_user_cannot_mark_read() {
    let (db, _c) = setup_db().await;
    let id = db
        .create_announcement(
            &req("A 公告", vec![to_user("a1")]),
            TENANT_A,
            "boss-a".into(),
        )
        .await
        .unwrap();
    let mut users = std::collections::HashSet::new();
    users.insert("a1".to_string());
    db.insert_deliveries(id, &users).await.unwrap();

    // 同租户未接收用户
    let outcome = db
        .mark_delivered_read(id, "stranger", TENANT_A)
        .await
        .unwrap();
    assert_eq!(
        outcome,
        ReadOutcome::Inaccessible,
        "未接收用户不得创建 read 记录"
    );
    assert_eq!(reads_count(&db, id, "stranger").await, 0);

    // 跨租户用户（tenant 参数错误）
    let outcome = db.mark_delivered_read(id, "a1", TENANT_B).await.unwrap();
    assert_eq!(
        outcome,
        ReadOutcome::Inaccessible,
        "租户参数不符时不得创建 read 记录"
    );
    assert_eq!(reads_count(&db, id, "a1").await, 0);

    // 接收用户 + 正确租户 → 新增 1 行
    let outcome = db.mark_delivered_read(id, "a1", TENANT_A).await.unwrap();
    assert_eq!(outcome, ReadOutcome::NewlyRead);
    assert_eq!(reads_count(&db, id, "a1").await, 1);

    // 重复已读 → 幂等，判定为 AlreadyRead 而非 Inaccessible，且不产生第二行
    let outcome = db.mark_delivered_read(id, "a1", TENANT_A).await.unwrap();
    assert_eq!(outcome, ReadOutcome::AlreadyRead);
    assert_eq!(reads_count(&db, id, "a1").await, 1);
}

// ── 5b. 已读三态 × 过期过滤（FIX-02 / FIX-03）───────────────────────────

/// 造一条投递给 `user` 的公告；`publish_at`（过去=published / 未来=scheduled）与
/// `expire_at`（过去=已过期 / None=永不过期）由调用方给定 —— 全程走生产 API 造数。
async fn deliver_announcement(
    db: &Db,
    tenant: i64,
    user: &str,
    publish_at: chrono::DateTime<chrono::Utc>,
    expire_at: Option<chrono::DateTime<chrono::Utc>>,
) -> i64 {
    let id = db
        .create_announcement(
            &CreateAnnouncement {
                publish_at,
                expire_at,
                ..req("三态", vec![to_user(user)])
            },
            tenant,
            "boss".into(),
        )
        .await
        .unwrap();
    let mut users = std::collections::HashSet::new();
    users.insert(user.to_string());
    db.insert_deliveries(id, &users).await.unwrap();
    id
}

#[tokio::test]
async fn mark_read_three_states_respect_expiry_and_visibility() {
    let (db, _c) = setup_db().await;
    let past = chrono::Utc::now() - chrono::Duration::days(2);
    let future = chrono::Utc::now() + chrono::Duration::days(1);

    // (1) 未过期 + 已投递 → 首次 NewlyRead，重复 AlreadyRead
    let fresh = deliver_announcement(&db, TENANT_A, "a1", past, None).await;
    assert_eq!(
        db.mark_delivered_read(fresh, "a1", TENANT_A).await.unwrap(),
        ReadOutcome::NewlyRead
    );
    assert_eq!(reads_count(&db, fresh, "a1").await, 1);
    assert_eq!(
        db.mark_delivered_read(fresh, "a1", TENANT_A).await.unwrap(),
        ReadOutcome::AlreadyRead
    );
    assert_eq!(
        reads_count(&db, fresh, "a1").await,
        1,
        "重复已读不得产生第二行"
    );

    // (2) 已过期 + 已投递 → Inaccessible，不新增 read 行
    let expired = deliver_announcement(&db, TENANT_A, "a1", past, Some(past)).await;
    assert_eq!(
        db.mark_delivered_read(expired, "a1", TENANT_A)
            .await
            .unwrap(),
        ReadOutcome::Inaccessible,
        "过期公告不能新增已读记录"
    );
    assert_eq!(reads_count(&db, expired, "a1").await, 0);

    // (3) 未投递（同租户另一用户）→ Inaccessible
    assert_eq!(
        db.mark_delivered_read(fresh, "stranger", TENANT_A)
            .await
            .unwrap(),
        ReadOutcome::Inaccessible
    );

    // (4) 跨租户 → Inaccessible
    assert_eq!(
        db.mark_delivered_read(fresh, "a1", TENANT_B).await.unwrap(),
        ReadOutcome::Inaccessible
    );

    // (5) 不存在 → Inaccessible
    assert_eq!(
        db.mark_delivered_read(999_999, "a1", TENANT_A)
            .await
            .unwrap(),
        ReadOutcome::Inaccessible
    );

    // (6) 未发布（publish_at 在未来 → scheduled）→ Inaccessible
    let scheduled = deliver_announcement(&db, TENANT_A, "a1", future, None).await;
    assert_eq!(status_of(&db, scheduled).await, "scheduled");
    assert_eq!(
        db.mark_delivered_read(scheduled, "a1", TENANT_A)
            .await
            .unwrap(),
        ReadOutcome::Inaccessible
    );

    // (7) 已撤销 → Inaccessible
    db.revoke_in_tenant(scheduled, &TenantScope::Single(TENANT_A))
        .await
        .unwrap();
    assert_eq!(status_of(&db, scheduled).await, "revoked");
    assert_eq!(
        db.mark_delivered_read(scheduled, "a1", TENANT_A)
            .await
            .unwrap(),
        ReadOutcome::Inaccessible
    );

    // (8) 先读后过期：曾有 read 行，过期后再次标记也统一表现为不可访问
    let then_expired = deliver_announcement(&db, TENANT_A, "a1", past, Some(future)).await;
    assert_eq!(
        db.mark_delivered_read(then_expired, "a1", TENANT_A)
            .await
            .unwrap(),
        ReadOutcome::NewlyRead
    );
    // 把 expire_at 改到过去（方言无关：经 db_execute! 宏按后端改写占位符）
    idevance_common_db::db_execute!(
        &db.pool,
        "UPDATE ntf_announcements SET expire_at = ? WHERE id = ?",
        past,
        then_expired
    )
    .unwrap();
    assert_eq!(
        db.mark_delivered_read(then_expired, "a1", TENANT_A)
            .await
            .unwrap(),
        ReadOutcome::Inaccessible,
        "过期后即使曾有 read 行也统一不可访问"
    );
}

// ── 6. read_all 严格限定投递 + 本租户 ───────────────────────────────────

#[tokio::test]
async fn read_all_limits_to_delivered_published_same_tenant() {
    let (db, _c) = setup_db().await;
    let visible = db
        .create_announcement(&req("A1", vec![to_user("a1")]), TENANT_A, "boss".into())
        .await
        .unwrap();
    let foreign = db
        .create_announcement(&req("B1", vec![to_user("a1")]), TENANT_B, "boss".into())
        .await
        .unwrap();
    let mut users = std::collections::HashSet::new();
    users.insert("a1".to_string());
    db.insert_deliveries(visible, &users).await.unwrap();
    db.insert_deliveries(foreign, &users).await.unwrap();

    let changed = db.mark_all_read("a1", TENANT_A).await.unwrap();
    assert_eq!(changed, 1, "只标记本租户已投递公告");
    assert_eq!(reads_count(&db, visible, "a1").await, 1);
    assert_eq!(
        reads_count(&db, foreign, "a1").await,
        0,
        "跨租户公告不得被标记"
    );
}

// ── 7. pinned / active 过滤 ──────────────────────────────────────────────

#[tokio::test]
async fn list_filters_pinned_and_active() {
    let (db, _c) = setup_db().await;
    let pinned = db
        .create_announcement(
            &CreateAnnouncement {
                pinned: true,
                ..req("置顶", vec![to_user("a1")])
            },
            TENANT_A,
            "boss".into(),
        )
        .await
        .unwrap();
    let normal = db
        .create_announcement(&req("普通", vec![to_user("a1")]), TENANT_A, "boss".into())
        .await
        .unwrap();
    let expired = db
        .create_announcement(&req("过期", vec![to_user("a1")]), TENANT_A, "boss".into())
        .await
        .unwrap();
    expire_now(&db, expired).await;

    let mut users = std::collections::HashSet::new();
    for id in [pinned, normal, expired] {
        users.clear();
        users.insert("a1".to_string());
        db.insert_deliveries(id, &users).await.unwrap();
    }

    // pinned=true → 仅置顶
    let (items, total) = db
        .list_for_user("a1", TENANT_A, Some(true), true, 1, 100)
        .await
        .unwrap();
    assert_eq!(total, 1);
    assert_eq!(items[0].id, pinned);

    // pinned=false → 非置顶（含已过期历史）
    let (_, total) = db
        .list_for_user("a1", TENANT_A, Some(false), false, 1, 100)
        .await
        .unwrap();
    assert_eq!(total, 2, "pinned=false 应含普通+过期，不含置顶");

    // active=true → 只看未过期（置顶+普通）
    let (_, total) = db
        .list_for_user("a1", TENANT_A, None, true, 1, 100)
        .await
        .unwrap();
    assert_eq!(total, 2, "active=true 应排除已过期");

    // active=false → 含已过期历史（全部 3 条）
    let (_, total) = db
        .list_for_user("a1", TENANT_A, None, false, 1, 100)
        .await
        .unwrap();
    assert_eq!(total, 3);
}

// ── 附：分页 total 语义 ──────────────────────────────────────────────────

#[tokio::test]
async fn pagination_total_counts_all_matches_not_page_size() {
    let (db, _c) = setup_db().await;
    let mut ids = Vec::new();
    for i in 0..5 {
        let id = db
            .create_announcement(
                &req(&format!("n{i}"), vec![to_user("a1")]),
                TENANT_A,
                "boss".into(),
            )
            .await
            .unwrap();
        ids.push(id);
    }
    let mut users = std::collections::HashSet::new();
    users.insert("a1".to_string());
    for id in &ids {
        db.insert_deliveries(*id, &users).await.unwrap();
    }

    // size=2 → 第一页 2 条，但 total 是过滤命中总数 5
    let (items, total) = db
        .list_for_user("a1", TENANT_A, None, true, 1, 2)
        .await
        .unwrap();
    assert_eq!(items.len(), 2);
    assert_eq!(total, 5, "total 必须是命中总数而非页内行数");

    // 第二页
    let (items2, total2) = db
        .list_for_user("a1", TENANT_A, None, true, 2, 2)
        .await
        .unwrap();
    assert_eq!(total2, 5);
    assert_eq!(items2.len(), 2);
    let seen: std::collections::HashSet<i64> = items.iter().map(|a| a.id).collect();
    for a in &items2 {
        assert!(!seen.contains(&a.id), "翻页不得重复");
    }

    // 越界页 → 空 items，total 仍 5
    let (items3, total3) = db
        .list_for_user("a1", TENANT_A, None, true, 9, 2)
        .await
        .unwrap();
    assert!(items3.is_empty());
    assert_eq!(total3, 5);
}

// ── 8+9. 未读数 = DB 事实（deliveries − reads），Redis 失效也正确 ────────

#[tokio::test]
async fn unread_count_db_matches_deliveries_minus_reads() {
    let (db, _c) = setup_db().await;
    let a = db
        .create_announcement(&req("a", vec![to_user("a1")]), TENANT_A, "boss".into())
        .await
        .unwrap();
    let b = db
        .create_announcement(&req("b", vec![to_user("a1")]), TENANT_A, "boss".into())
        .await
        .unwrap();
    let c_foreign = db
        .create_announcement(&req("c", vec![to_user("a1")]), TENANT_B, "boss".into())
        .await
        .unwrap();
    let d_expired = db
        .create_announcement(&req("d", vec![to_user("a1")]), TENANT_A, "boss".into())
        .await
        .unwrap();
    expire_now(&db, d_expired).await;

    let mut users = std::collections::HashSet::new();
    users.insert("a1".to_string());
    for id in [a, b, c_foreign, d_expired] {
        db.insert_deliveries(id, &users).await.unwrap();
    }

    // 4 条投递，但只有 a/b 计入（跨租户 + 已过期排除）
    assert_eq!(db.unread_count_db("a1", TENANT_A).await.unwrap(), 2);
    assert_eq!(
        deliveries_count(&db, c_foreign).await,
        1,
        "跨租户公告有投递但不计入"
    );

    // 读掉 a → 未读剩 1（DB 是事实源，与 Redis 无关 —— Redis 不可用时回退到这里）
    db.mark_delivered_read(a, "a1", TENANT_A).await.unwrap();
    assert_eq!(db.unread_count_db("a1", TENANT_A).await.unwrap(), 1);

    // 其他租户用户不受影响
    assert_eq!(db.unread_count_db("nobody", TENANT_A).await.unwrap(), 0);
}
