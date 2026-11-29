//! ensure-grants 批量操作事务原子性验证（WP-BOOTSTRAP-01-SIMPLIFY-FIX-R1 / P2-01）。
//!
//! `handle_ensure_grants` 把整个 `SYSTEM_GRANTS` 集合的 Check/Insert/Verify
//! 放在单个普通事务内：模拟**第二条** Grant 插入失败（触发器注入双方言），
//! 断言第一条也已回滚（不留部分成功数据）；注入解除后重试补齐全部缺失
//! Grant。已存在 active / disabled 行的语义由 `bootstrap_fresh_deploy_test`
//! 与 `service_jwt_grant_test` 覆盖，此处不重复。
//!
//! 注入方式：BEFORE INSERT 触发器按 owner 判定，对第二条系统 Grant
//!（`notification-service`）`SIGNAL SQLSTATE '45000'` / `RAISE EXCEPTION`。
//! 触发器名带 UUID 后缀防重名；注入与还原都发生在本测试自己的库内。

mod common;

use axum::Json;
use digua_common_db::{db_fetch_scalar, DbPool};
use token_service::models::service_jwt_grant as grant;
use token_service::routes::internal_bootstrap::{handle_ensure_grants, EnsureGrantsRequest};

/// 第二条系统 Grant 的 owner（注入目标；SYSTEM_GRANTS[1]）。
const SECOND_OWNER: &str = "notification-service";

async fn call_ensure(
    state: &token_service::TokenServerState,
) -> Result<
    axum::Json<token_service::routes::internal_bootstrap::EnsureGrantsResponse>,
    (axum::http::StatusCode, String),
> {
    handle_ensure_grants(
        axum::extract::State(state.clone()),
        Json(EnsureGrantsRequest::default()),
    )
    .await
}

async fn grant_count(pool: &DbPool) -> i64 {
    db_fetch_scalar!(pool, i64, "SELECT COUNT(*) FROM token_service_jwt_grants")
        .expect("count grants")
}

// ── MySQL ────────────────────────────────────────────────────────────────

/// 注入触发器：owner = notification-service 的 INSERT 一律失败。
async fn inject_mysql_failure(pool: &sqlx::MySqlPool) -> String {
    let trigger = format!("ensure_grants_inject_{}", uuid::Uuid::new_v4().simple());
    // CREATE TRIGGER 不支持 prepared 协议（ER 1295）：走 raw_sql 文本执行；
    // 体内分号是服务端 compound statement 语法，无需客户端 DELIMITER。
    sqlx::raw_sql(&format!(
        "CREATE TRIGGER {trigger} BEFORE INSERT ON token_service_jwt_grants \
         FOR EACH ROW \
         BEGIN \
           IF NEW.owner = '{SECOND_OWNER}' THEN \
             SIGNAL SQLSTATE '45000' SET MESSAGE_TEXT = 'injected failure'; \
           END IF; \
         END"
    ))
    .execute(pool)
    .await
    .expect("create inject trigger");
    trigger
}

async fn remove_mysql_trigger(pool: &sqlx::MySqlPool, trigger: &str) {
    sqlx::raw_sql(&format!("DROP TRIGGER IF EXISTS {trigger}"))
        .execute(pool)
        .await
        .expect("drop inject trigger");
}

#[tokio::test]
async fn mysql_second_grant_failure_rolls_back_first_and_retry_succeeds() {
    let pool = common::spawn_mysql().await;
    let state = common::build_state(pool.clone());
    let p = pool.as_mysql().expect("mysql pool");

    let trigger = inject_mysql_failure(p).await;
    let outcome = call_ensure(&state).await;
    remove_mysql_trigger(p, &trigger).await;

    // 第二条插入失败 → 整体 500，第一条（iam-service→token-service）不留行。
    let (status, body) = outcome.expect_err("injected failure must surface as error");
    assert_eq!(status, axum::http::StatusCode::INTERNAL_SERVER_ERROR);
    assert!(body.contains("injected failure"), "body: {body}");
    assert_eq!(grant_count(&pool).await, 0, "no partial grant may survive");

    // 重试：注入解除后补齐全部缺失 Grant。
    let ensure = call_ensure(&state).await.expect("retry ensure ok");
    assert!(ensure.conflicts.is_empty());
    assert_eq!(ensure.ensured.len(), grant::SYSTEM_GRANTS.len());
    assert_eq!(grant_count(&pool).await, grant::SYSTEM_GRANTS.len() as i64);
}

// ── PostgreSQL ───────────────────────────────────────────────────────────

#[cfg(feature = "postgres")]
mod pg {
    use super::*;

    fn test_pg_url() -> Option<String> {
        match std::env::var("TEST_PG_URL") {
            Ok(url) if !url.trim().is_empty() => Some(url),
            _ => {
                eprintln!("[ensure_grants_atomicity_pg] TEST_PG_URL not set — skipped");
                None
            }
        }
    }

    async fn fresh_pg_db() -> Option<DbPool> {
        let url = test_pg_url()?;
        let db_name = format!(
            "test_tok_ens_{}_{}",
            std::process::id(),
            uuid::Uuid::new_v4().simple()
        );
        let admin = sqlx::PgPool::connect(&url).await.expect("admin connect pg");
        sqlx::query(&format!("CREATE DATABASE \"{db_name}\""))
            .execute(&admin)
            .await
            .expect("create test database");
        admin.close().await;
        let (base, _) = url.rsplit_once('/').expect("TEST_PG_URL must contain /db");
        let pool = digua_common_db::init_pool_with(&format!("{base}/{db_name}"), 5)
            .await
            .expect("connect fresh pg db");
        Some(pool)
    }

    /// grant 表的建表 DDL：token-service 的 V004（MySQL/PG 语义一致的最小
    /// 子集——本测试只关心 grants 行为，无需完整迁移链）。
    async fn create_grants_table(pool: &DbPool) {
        let sql = "CREATE TABLE IF NOT EXISTS token_service_jwt_grants (\
                   owner VARCHAR(64) NOT NULL, \
                   audience VARCHAR(64) NOT NULL, \
                   status VARCHAR(16) NOT NULL, \
                   system_managed BOOLEAN NOT NULL DEFAULT FALSE, \
                   created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(), \
                   updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW(), \
                   PRIMARY KEY (owner, audience))";
        digua_common_db::db_execute!(pool, sql).expect("create grants table");
    }

    async fn inject_pg_failure(pool: &DbPool) -> String {
        let name = format!("ensure_grants_inject_{}", uuid::Uuid::new_v4().simple());
        let func = format!("{name}_fn");
        // dollar-quote 体作为单条 query 发送（不走迁移执行器的分号切分）。
        digua_common_db::db_execute!(
            pool,
            format!(
                "CREATE FUNCTION {func}() RETURNS trigger AS $$ \
                 BEGIN \
                   IF NEW.owner = '{SECOND_OWNER}' THEN \
                     RAISE EXCEPTION 'injected failure'; \
                   END IF; \
                   RETURN NEW; \
                 END; \
                 $$ LANGUAGE plpgsql"
            )
        )
        .expect("create inject function");
        digua_common_db::db_execute!(
            pool,
            format!(
                "CREATE TRIGGER {name} BEFORE INSERT ON token_service_jwt_grants \
                 FOR EACH ROW EXECUTE FUNCTION {func}()"
            )
        )
        .expect("create inject trigger");
        name
    }

    async fn remove_pg_trigger(pool: &DbPool, name: &str) {
        let func = format!("{name}_fn");
        digua_common_db::db_execute!(
            pool,
            format!("DROP TRIGGER IF EXISTS {name} ON token_service_jwt_grants")
        )
        .expect("drop inject trigger");
        digua_common_db::db_execute!(pool, format!("DROP FUNCTION IF EXISTS {func}()"))
            .expect("drop inject function");
    }

    #[tokio::test]
    async fn pg_second_grant_failure_rolls_back_first_and_retry_succeeds() {
        let Some(pool) = fresh_pg_db().await else {
            return;
        };
        create_grants_table(&pool).await;
        let state = common::build_state(pool.clone());

        let name = inject_pg_failure(&pool).await;
        let outcome = call_ensure(&state).await;
        remove_pg_trigger(&pool, &name).await;

        let (status, body) = outcome.expect_err("injected failure must surface as error");
        assert_eq!(status, axum::http::StatusCode::INTERNAL_SERVER_ERROR);
        assert!(body.contains("injected failure"), "body: {body}");
        assert_eq!(grant_count(&pool).await, 0, "no partial grant may survive");

        let ensure = call_ensure(&state).await.expect("retry ensure ok");
        assert!(ensure.conflicts.is_empty());
        assert_eq!(ensure.ensured.len(), grant::SYSTEM_GRANTS.len());
        assert_eq!(grant_count(&pool).await, grant::SYSTEM_GRANTS.len() as i64);
    }
}
