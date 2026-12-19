//! Shared contract test suite verifying behavioral parity between the
//! InMemory audit stores and the SQL stores (MySQL) — WP-1C-S5.

mod common;

use audit_service::models::OperationLog;
use audit_service::store::in_memory::{InMemoryAuditEventStore, InMemoryOperationLogStore};
use audit_service::store::{
    AuditEventStore, OperationLogStore, SqlAuditEventStore, SqlOperationLogStore,
};
use chrono::{Duration, Utc};
use idevance_common_event::Envelope;
use serde_json::json;

fn envelope(event_id: uuid::Uuid) -> Envelope<serde_json::Value> {
    Envelope {
        event_id,
        event_type: "iam.user.updated".to_string(),
        schema_version: 1,
        occurred_at: Utc::now(),
        trace_id: Some("trace-contract".to_string()),
        tenant_id: Some("7".to_string()),
        producer: "iam-service".to_string(),
        payload: json!({ "k": "v-contract" }),
    }
}

async fn assert_audit_event_store_contract<S: AuditEventStore + Sync>(
    store: &S,
    pool: Option<&sqlx::MySqlPool>,
) {
    // upsert idempotency: same event_id twice → still exactly one row
    let id = uuid::Uuid::now_v7();
    store.persist(&envelope(id)).await.unwrap();
    store.persist(&envelope(id)).await.unwrap();
    let n: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM audit_events WHERE event_id = ?")
        .bind(id.to_string())
        .fetch_one(pool.expect("mysql pool for contract count check"))
        .await
        .expect("count audit_events");
    assert_eq!(n, 1, "同 event_id 幂等 upsert：仍 1 行");
}

async fn assert_operation_log_store_contract<S: OperationLogStore + Sync>(store: &S) {
    // (rows are seeded by each arm before calling this function)
    let now = Utc::now();

    assert_eq!(store.count(Some("cu1"), None, None).await.unwrap(), 2);
    assert_eq!(store.count(None, None, Some("user")).await.unwrap(), 1);
    let logs = store.get_user_logs("cu1", 10).await.unwrap();
    assert_eq!(logs.iter().map(|l| l.id).collect::<Vec<_>>(), vec![1, 2]);
    let got = store.get_by_id(3).await.unwrap().unwrap();
    assert_eq!(got.resource_id.as_deref(), Some("res-3"));
    let page = store
        .query(Some("cu1"), None, None, None, None, 1, 1)
        .await
        .unwrap();
    assert_eq!(page.len(), 1);
    assert_eq!(page[0].id, 2);
    let counts = store
        .retention_counts(
            now - Duration::minutes(15),
            now - Duration::minutes(25),
            now - Duration::minutes(35),
        )
        .await
        .unwrap();
    assert_eq!(
        (counts.hot, counts.warm, counts.cold, counts.expired),
        (1, 1, 1, 0)
    );
}

fn contract_dataset() -> Vec<OperationLog> {
    let now = Utc::now();
    let mk = |id, user: &str, action: &str, resource: &str, age_min: i64| OperationLog {
        id,
        tenant_id: 1,
        user_id: user.to_string(),
        action: action.to_string(),
        resource: resource.to_string(),
        resource_id: Some(format!("res-{id}")),
        before_value: None,
        after_value: None,
        request_id: format!("req-{id}"),
        ip_address: Some("127.0.0.1".to_string()),
        user_agent: None,
        created_at: now - Duration::minutes(age_min),
    };
    vec![
        mk(1, "cu1", "create", "role", 10),
        mk(2, "cu1", "delete", "role", 20),
        mk(3, "cu2", "create", "user", 30),
    ]
}

#[tokio::test]
async fn contract_inmemory_audit_stores() {
    let events = InMemoryAuditEventStore::new();
    let id = uuid::Uuid::now_v7();
    events.persist(&envelope(id)).await.unwrap();
    events.persist(&envelope(id)).await.unwrap();
    assert_eq!(events.event_count(), 1);

    let logs = InMemoryOperationLogStore::new();
    for r in contract_dataset() {
        logs.seed_log(r);
    }
    assert_operation_log_store_contract(&logs).await;
}

#[tokio::test]
async fn contract_mysql_audit_stores() {
    let pool = common::spawn_mysql().await;
    let mysql_pool = pool.as_mysql().cloned().expect("mysql pool");

    let events = SqlAuditEventStore::new(pool.clone());
    assert_audit_event_store_contract(&events, Some(&mysql_pool)).await;

    // seed via bare INSERT (SQL-arm dataset seeding)
    for r in contract_dataset() {
        sqlx::query(
            "INSERT INTO audit_operation_logs \
             (id, user_id, action, resource, resource_id, before_value, after_value, request_id, ip_address, user_agent, created_at) \
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(r.id)
        .bind(&r.user_id)
        .bind(&r.action)
        .bind(&r.resource)
        .bind(&r.resource_id)
        .bind(&r.before_value)
        .bind(&r.after_value)
        .bind(&r.request_id)
        .bind(&r.ip_address)
        .bind(&r.user_agent)
        .bind(r.created_at)
        .execute(&mysql_pool)
        .await
        .expect("seed audit_operation_logs row");
    }

    let logs = SqlOperationLogStore::new(pool.clone());
    assert_operation_log_store_contract(&logs).await;
}
