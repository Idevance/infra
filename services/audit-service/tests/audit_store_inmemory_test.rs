//! InMemory-backed business tests for audit stores (WP-1C-S5).
//! Zero DB / upsert idempotency / query filters / retention tiers.

use audit_service::store::in_memory::{InMemoryAuditEventStore, InMemoryOperationLogStore};
use audit_service::store::{AuditEventStore, OperationLogStore};
use chrono::{Duration, Utc};
use idevance_common_event::Envelope;
use serde_json::json;

fn envelope(event_id: uuid::Uuid) -> Envelope<serde_json::Value> {
    Envelope {
        event_id,
        event_type: "iam.user.updated".to_string(),
        schema_version: 1,
        occurred_at: Utc::now(),
        trace_id: Some("trace-1".to_string()),
        tenant_id: Some("7".to_string()),
        producer: "iam-service".to_string(),
        payload: json!({ "k": "v" }),
    }
}

#[tokio::test]
async fn persist_is_idempotent_on_duplicate_event_id() {
    let store = InMemoryAuditEventStore::new();
    let id = uuid::Uuid::now_v7();
    store.persist(&envelope(id)).await.unwrap();
    store.persist(&envelope(id)).await.unwrap();
    assert_eq!(store.event_count(), 1, "同 event_id 幂等：仍 1 行");
    // 不同 event_id 新增
    store
        .persist(&envelope(uuid::Uuid::now_v7()))
        .await
        .unwrap();
    assert_eq!(store.event_count(), 2);
}

#[tokio::test]
async fn forced_error_surfaces_as_backend_error() {
    let events = InMemoryAuditEventStore::new();
    let logs = InMemoryOperationLogStore::new();
    events.set_forced_error(Some("injected".into()));
    logs.set_forced_error(Some("injected".into()));
    assert!(events
        .persist(&envelope(uuid::Uuid::now_v7()))
        .await
        .is_err());
    assert!(logs.count(Some("u"), None, None).await.is_err());
    events.set_forced_error(None);
    logs.set_forced_error(None);
    assert!(events
        .persist(&envelope(uuid::Uuid::now_v7()))
        .await
        .is_ok());
}

fn log(
    id: i64,
    user_id: &str,
    action: &str,
    resource: &str,
    age_days: i64,
) -> audit_service::models::OperationLog {
    audit_service::models::OperationLog {
        id,
        tenant_id: 1,
        user_id: user_id.to_string(),
        action: action.to_string(),
        resource: resource.to_string(),
        resource_id: None,
        before_value: None,
        after_value: None,
        request_id: format!("req-{id}"),
        ip_address: None,
        user_agent: None,
        created_at: Utc::now() - Duration::days(age_days),
    }
}

#[tokio::test]
async fn query_filters_and_time_bounds() {
    let store = InMemoryOperationLogStore::new();
    store.seed_log(log(1, "u1", "create", "role", 0));
    store.seed_log(log(2, "u1", "delete", "role", 1));
    store.seed_log(log(3, "u2", "create", "user", 2));

    // exact-match filters
    assert_eq!(store.count(Some("u1"), None, None).await.unwrap(), 2);
    assert_eq!(
        store.count(Some("u1"), Some("create"), None).await.unwrap(),
        1
    );
    assert_eq!(store.count(None, None, Some("role")).await.unwrap(), 2);
    assert_eq!(store.count(None, None, None).await.unwrap(), 3);

    // get_user_logs: newest first
    let logs = store.get_user_logs("u1", 10).await.unwrap();
    assert_eq!(logs.iter().map(|l| l.id).collect::<Vec<_>>(), vec![1, 2]);
    let limited = store.get_user_logs("u1", 1).await.unwrap();
    assert_eq!(limited.len(), 1);
    assert_eq!(limited[0].id, 1);

    // get_by_id
    assert_eq!(store.get_by_id(2).await.unwrap().unwrap().action, "delete");
    assert!(store.get_by_id(99).await.unwrap().is_none());

    // time bounds: only id 1 within [now-12h, now]
    let now = Utc::now();
    let rows = store
        .query(
            None,
            None,
            None,
            Some(now - Duration::hours(12)),
            Some(now),
            10,
            0,
        )
        .await
        .unwrap();
    assert_eq!(rows.iter().map(|l| l.id).collect::<Vec<_>>(), vec![1]);

    // pagination: offset 1 limit 1 over newest-first = id 2
    let rows = store
        .query(Some("u1"), None, None, None, None, 1, 1)
        .await
        .unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].id, 2);
}

#[tokio::test]
async fn retention_counts_tiers() {
    let store = InMemoryOperationLogStore::new();
    let now = Utc::now();
    // hot (>= hot): age 1d ; warm [warm, hot): 20d ; cold [cold, warm): 100d ; expired (< cold): 400d
    store.seed_log(log(1, "u", "a", "r", 1));
    store.seed_log(log(2, "u", "a", "r", 20));
    store.seed_log(log(3, "u", "a", "r", 100));
    store.seed_log(log(4, "u", "a", "r", 400));

    let counts = store
        .retention_counts(
            now - Duration::days(7),
            now - Duration::days(90),
            now - Duration::days(365),
        )
        .await
        .unwrap();
    assert_eq!(counts.hot, 1);
    assert_eq!(counts.warm, 1);
    assert_eq!(counts.cold, 1);
    assert_eq!(counts.expired, 1);
}
