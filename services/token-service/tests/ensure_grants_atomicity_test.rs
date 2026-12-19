//! ensure-grants 批量操作事务原子性验证（WP-BOOTSTRAP-01-SIMPLIFY-FIX-R1 / P2-01）。
//!
//! `handle_ensure_grants` 把整个 `SYSTEM_GRANTS` 集合的 Check/Insert/Verify
//! 放在单个普通事务内。MySQL 与 PostgreSQL 各跑同一组场景（真数据库）：
//!
//! | 场景 | 断言 |
//! |---|---|
//! | 全部不存在 | 全部创建成功，每行 active + system_managed |
//! | 全部不存在 + 第二条插入被注入失败 | 整体 500，第一条不留行；注入解除后重试全部创建 |
//! | 第二条插入成功但以 disabled 落库 | 事务内 Verify 识别 → 整体 500，两条都不留行；注入解除后重试全部创建 |
//! | 全部已存在且 active | 幂等成功，既有行一字不改 |
//! | 部分已存在 | 只补齐缺失项，既有行一字不改 |
//! | 一条 disabled + 一条缺失 | disabled 上报 conflict 且不被启用；缺失项照常写入并提交 |
//!
//! 注入方式：BEFORE INSERT 触发器按 owner 判定，对第二条系统 Grant
//! `SIGNAL SQLSTATE '45000'` / `RAISE EXCEPTION`。触发器名带 UUID 后缀防重名，
//! 注入与还原都发生在本测试自己的库内。
//!
//! SQL 一律写成单行字符串：字符串续行符在部分写入路径下会被按字面保留。

mod common;

use axum::Json;
use idevance_common_db::{db_execute, db_fetch_optional, db_fetch_scalar, DbPool};
use token_service::models::service_jwt_grant as grant;
use token_service::routes::internal_bootstrap::{
    handle_ensure_grants, EnsureGrantsRequest, EnsureGrantsResponse,
};
use token_service::TokenServerState;

/// 一条系统 Grant 的主键。
type GrantKey = (&'static str, &'static str);

/// 第一条系统 Grant（事务里先处理的那条）。
fn first() -> GrantKey {
    grant::SYSTEM_GRANTS[0]
}

/// 第二条系统 Grant（注入失败的那条）。
fn second() -> GrantKey {
    grant::SYSTEM_GRANTS[1]
}

/// 一行 grant 的可比较快照（status / system_managed / updated_at）。
type RowState = (String, bool, chrono::DateTime<chrono::Utc>);

async fn call_ensure(
    state: &TokenServerState,
) -> Result<EnsureGrantsResponse, (axum::http::StatusCode, String)> {
    handle_ensure_grants(
        axum::extract::State(state.clone()),
        Json(EnsureGrantsRequest::default()),
    )
    .await
    .map(|Json(resp)| resp)
}

async fn row_state(pool: &DbPool, key: GrantKey) -> Option<RowState> {
    db_fetch_optional!(
        pool,
        RowState,
        "SELECT status, system_managed, updated_at FROM token_service_jwt_grants WHERE owner = ? AND audience = ?",
        key.0,
        key.1
    )
    .expect("read grant row")
}

async fn grant_count(pool: &DbPool) -> i64 {
    db_fetch_scalar!(pool, i64, "SELECT COUNT(*) FROM token_service_jwt_grants")
        .expect("count grants")
}

/// 把一行的 `updated_at` 钉到过去：之后任何改写都会让它变化。MySQL 的
/// `updated_at` 是秒级 `ON UPDATE CURRENT_TIMESTAMP`，不钉的话同一秒内的
/// 改写测不出来。字面量双方言通用（PG 会话时区固定为 UTC）。
async fn pin_updated_at(pool: &DbPool, key: GrantKey) {
    db_execute!(
        pool,
        "UPDATE token_service_jwt_grants SET updated_at = '2020-01-01 00:00:00' WHERE owner = ? AND audience = ?",
        key.0,
        key.1
    )
    .expect("pin updated_at");
}

async fn delete_grant(pool: &DbPool, key: GrantKey) {
    db_execute!(
        pool,
        "DELETE FROM token_service_jwt_grants WHERE owner = ? AND audience = ?",
        key.0,
        key.1
    )
    .expect("delete grant");
}

async fn disable_grant(pool: &DbPool, key: GrantKey) {
    db_execute!(
        pool,
        "UPDATE token_service_jwt_grants SET status = 'disabled' WHERE owner = ? AND audience = ?",
        key.0,
        key.1
    )
    .expect("disable grant");
}

/// 模拟 token-service 启动 seed：全部系统 Grant 就位（fixture 必须从空表开始）。
async fn seed_all(pool: &DbPool) {
    assert_eq!(
        grant_count(pool).await,
        0,
        "fixture must start from an empty grant table"
    );
    let n = grant::ensure_system_grants(pool)
        .await
        .expect("seed system grants");
    assert_eq!(n as usize, grant::SYSTEM_GRANTS.len());
}

fn find_grant(
    resp: &EnsureGrantsResponse,
    key: GrantKey,
) -> Option<&token_service::routes::internal_bootstrap::InternalGrantState> {
    resp.ensured
        .iter()
        .chain(resp.conflicts.iter())
        .find(|g| g.owner == key.0 && g.audience == key.1)
}

// ── 场景（双方言共用）────────────────────────────────────────────────────

/// 全部不存在：全部创建成功，响应与落库行一致。
async fn all_missing_are_created(pool: &DbPool, state: &TokenServerState) {
    assert_eq!(grant_count(pool).await, 0, "fixture must start empty");

    let resp = call_ensure(state).await.expect("ensure ok");
    assert!(resp.conflicts.is_empty(), "{:?}", resp.conflicts);
    assert_eq!(resp.ensured.len(), grant::SYSTEM_GRANTS.len());

    for key in grant::SYSTEM_GRANTS.iter().copied() {
        let g = find_grant(&resp, key).expect("grant reported as ensured");
        assert!(g.exists);
        assert_eq!(g.status.as_deref(), Some("active"));
        assert_eq!(g.system_managed, Some(true));

        let row = row_state(pool, key).await.expect("row persisted");
        assert_eq!(row.0, "active");
        assert!(row.1, "system grant must be system_managed");
    }
    assert_eq!(grant_count(pool).await, grant::SYSTEM_GRANTS.len() as i64);
}

/// 全部已存在且 active：幂等成功，既有行一字不改。
async fn all_active_is_idempotent(pool: &DbPool, state: &TokenServerState) {
    seed_all(pool).await;
    pin_updated_at(pool, first()).await;
    let before = row_state(pool, first()).await;

    let resp = call_ensure(state).await.expect("ensure ok");
    assert!(resp.conflicts.is_empty(), "{:?}", resp.conflicts);
    assert_eq!(resp.ensured.len(), grant::SYSTEM_GRANTS.len());
    assert_eq!(
        row_state(pool, first()).await,
        before,
        "existing active row must not be rewritten"
    );
    assert_eq!(grant_count(pool).await, grant::SYSTEM_GRANTS.len() as i64);
}

/// 部分已存在：只补齐缺失项，既有行一字不改。
async fn partial_existing_provisions_only_missing(pool: &DbPool, state: &TokenServerState) {
    seed_all(pool).await;
    delete_grant(pool, second()).await;
    pin_updated_at(pool, first()).await;
    let before = row_state(pool, first()).await;

    let resp = call_ensure(state).await.expect("ensure ok");
    assert!(resp.conflicts.is_empty(), "{:?}", resp.conflicts);
    assert_eq!(resp.ensured.len(), grant::SYSTEM_GRANTS.len());
    assert_eq!(
        row_state(pool, first()).await,
        before,
        "existing row must not be rewritten"
    );
    assert_eq!(
        row_state(pool, second()).await.map(|r| r.0),
        Some("active".into())
    );
    assert_eq!(grant_count(pool).await, grant::SYSTEM_GRANTS.len() as i64);
}

/// 一条 disabled + 一条缺失：disabled 不被启用、上报 conflict；conflict 是
/// 正常业务结果，不触发回滚——缺失项照常写入并提交。
async fn disabled_conflict_commits_missing(pool: &DbPool, state: &TokenServerState) {
    seed_all(pool).await;
    disable_grant(pool, first()).await;
    delete_grant(pool, second()).await;

    let resp = call_ensure(state)
        .await
        .expect("conflict is a normal outcome, not an error");
    assert_eq!(resp.conflicts.len(), 1, "{:?}", resp.conflicts);
    assert_eq!(
        resp.ensured.len(),
        grant::SYSTEM_GRANTS.len() - 1,
        "{:?}",
        resp.ensured
    );

    let conflict = find_grant(&resp, first()).expect("disabled grant reported");
    assert_eq!(conflict.status.as_deref(), Some("disabled"));
    assert_eq!(
        row_state(pool, first()).await.map(|r| r.0),
        Some("disabled".into())
    );

    let ensured = find_grant(&resp, second()).expect("missing grant provisioned");
    assert_eq!(ensured.status.as_deref(), Some("active"));
    assert_eq!(
        row_state(pool, second()).await.map(|r| r.0),
        Some("active".into())
    );
}

/// 第二条 INSERT 被注入失败：整体 500，第一条不留行。
async fn assert_insert_failure(
    outcome: Result<EnsureGrantsResponse, (axum::http::StatusCode, String)>,
    pool: &DbPool,
) {
    let (status, body) = outcome.expect_err("injected failure must surface as error");
    assert_eq!(status, axum::http::StatusCode::INTERNAL_SERVER_ERROR);
    assert!(body.contains("injected failure"), "body: {body}");
    assert_eq!(grant_count(pool).await, 0, "no partial grant may survive");
}

/// 第二条 INSERT 成功但以 disabled 落库：事务内 Verify 必须识别，让整个
/// 批量操作失败回滚——既不把未经核实的行上报为 ensured，也不留下第一条。
async fn assert_verify_failure(
    outcome: Result<EnsureGrantsResponse, (axum::http::StatusCode, String)>,
    pool: &DbPool,
) {
    let (status, body) = outcome.expect_err("unverified write must surface as error");
    assert_eq!(status, axum::http::StatusCode::INTERNAL_SERVER_ERROR);
    assert!(body.contains("verify failed"), "body: {body}");
    assert_eq!(
        grant_count(pool).await,
        0,
        "neither the mis-written row nor the earlier one may survive"
    );
}

/// 注入解除后的重试：全部补齐、无冲突。
async fn retry_after_injection_cleared(pool: &DbPool, state: &TokenServerState) {
    let ensure = call_ensure(state).await.expect("retry ensure ok");
    assert!(ensure.conflicts.is_empty(), "{:?}", ensure.conflicts);
    assert_eq!(ensure.ensured.len(), grant::SYSTEM_GRANTS.len());
    assert_eq!(grant_count(pool).await, grant::SYSTEM_GRANTS.len() as i64);
}

/// BEFORE INSERT 触发器对第二条系统 Grant 的注入行为。
#[derive(Clone, Copy)]
enum Injection {
    /// INSERT 直接失败（模拟写入中途出错）。
    FailInsert,
    /// INSERT 成功，但行以 disabled 落库（模拟「写进去了但不是预期结果」）。
    WriteDisabled,
}

// ── MySQL ────────────────────────────────────────────────────────────────

/// 注入触发器：按 [`Injection`] 改写第二条系统 Grant 的 INSERT。
async fn inject_mysql_trigger(pool: &sqlx::MySqlPool, injection: Injection) -> String {
    let trigger = format!("ensure_grants_inject_{}", uuid::Uuid::new_v4().simple());
    let action = match injection {
        Injection::FailInsert => "SIGNAL SQLSTATE '45000' SET MESSAGE_TEXT = 'injected failure'",
        Injection::WriteDisabled => "SET NEW.status = 'disabled'",
    };
    // CREATE TRIGGER 不支持 prepared 协议（ER 1295）：走 raw_sql 文本执行；
    // 体内分号是服务端 compound statement 语法，无需客户端 DELIMITER。
    let ddl = format!(
        "CREATE TRIGGER {trigger} BEFORE INSERT ON token_service_jwt_grants FOR EACH ROW BEGIN IF NEW.owner = '{}' THEN {action}; END IF; END",
        second().0
    );
    sqlx::raw_sql(&ddl)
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

async fn mysql_case() -> (DbPool, TokenServerState) {
    let pool = common::spawn_mysql().await;
    let state = common::build_state(pool.clone());
    (pool, state)
}

#[tokio::test]
async fn mysql_all_missing_are_created() {
    let (pool, state) = mysql_case().await;
    all_missing_are_created(&pool, &state).await;
}

#[tokio::test]
async fn mysql_second_grant_failure_rolls_back_first_and_retry_succeeds() {
    let (pool, state) = mysql_case().await;
    let p = pool.as_mysql().expect("mysql pool");

    let trigger = inject_mysql_trigger(p, Injection::FailInsert).await;
    let outcome = call_ensure(&state).await;
    remove_mysql_trigger(p, &trigger).await;

    assert_insert_failure(outcome, &pool).await;
    retry_after_injection_cleared(&pool, &state).await;
}

#[tokio::test]
async fn mysql_verify_failure_rolls_back_and_retry_succeeds() {
    let (pool, state) = mysql_case().await;
    let p = pool.as_mysql().expect("mysql pool");

    let trigger = inject_mysql_trigger(p, Injection::WriteDisabled).await;
    let outcome = call_ensure(&state).await;
    remove_mysql_trigger(p, &trigger).await;

    assert_verify_failure(outcome, &pool).await;
    retry_after_injection_cleared(&pool, &state).await;
}

#[tokio::test]
async fn mysql_all_active_is_idempotent() {
    let (pool, state) = mysql_case().await;
    all_active_is_idempotent(&pool, &state).await;
}

#[tokio::test]
async fn mysql_partial_existing_provisions_only_missing() {
    let (pool, state) = mysql_case().await;
    partial_existing_provisions_only_missing(&pool, &state).await;
}

#[tokio::test]
async fn mysql_disabled_conflict_commits_missing() {
    let (pool, state) = mysql_case().await;
    disabled_conflict_commits_missing(&pool, &state).await;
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
        let pool = idevance_common_db::init_pool_with(&format!("{base}/{db_name}"), 5)
            .await
            .expect("connect fresh pg db");
        Some(pool)
    }

    /// grant 表的建表 DDL：token-service V004 中 grant 表的最小子集
    ///（MySQL / PG 语义一致——本测试只关心 grants 行为）。
    async fn create_grants_table(pool: &DbPool) {
        let ddl = concat!(
            "CREATE TABLE IF NOT EXISTS token_service_jwt_grants (",
            "owner VARCHAR(64) NOT NULL, ",
            "audience VARCHAR(64) NOT NULL, ",
            "status VARCHAR(16) NOT NULL, ",
            "system_managed BOOLEAN NOT NULL DEFAULT FALSE, ",
            "created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(), ",
            "updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW(), ",
            "PRIMARY KEY (owner, audience))"
        );
        idevance_common_db::db_execute!(pool, ddl).expect("create grants table");
    }

    async fn pg_case() -> Option<(DbPool, TokenServerState)> {
        let pool = fresh_pg_db().await?;
        create_grants_table(&pool).await;
        let state = common::build_state(pool.clone());
        Some((pool, state))
    }

    /// 注入：按 [`Injection`] 改写第二条系统 Grant 的 INSERT。
    async fn inject_pg_trigger(pool: &DbPool, injection: Injection) -> String {
        let name = format!("ensure_grants_inject_{}", uuid::Uuid::new_v4().simple());
        let func = format!("{name}_fn");
        let action = match injection {
            Injection::FailInsert => "RAISE EXCEPTION 'injected failure'",
            Injection::WriteDisabled => "NEW.status := 'disabled'",
        };
        // 函数体作为单条语句发送（不走迁移执行器的分号切分）。
        let body = format!(
            "CREATE FUNCTION {func}() RETURNS trigger AS $$ BEGIN IF NEW.owner = '{owner}' THEN {action}; END IF; RETURN NEW; END; $$ LANGUAGE plpgsql",
            func = func,
            owner = second().0,
            action = action
        );
        idevance_common_db::db_execute!(pool, body).expect("create inject function");
        idevance_common_db::db_execute!(
            pool,
            format!(
                "CREATE TRIGGER {name} BEFORE INSERT ON token_service_jwt_grants FOR EACH ROW EXECUTE FUNCTION {func}()"
            )
        )
        .expect("create inject trigger");
        name
    }

    async fn remove_pg_trigger(pool: &DbPool, name: &str) {
        let func = format!("{name}_fn");
        idevance_common_db::db_execute!(
            pool,
            format!("DROP TRIGGER IF EXISTS {name} ON token_service_jwt_grants")
        )
        .expect("drop inject trigger");
        idevance_common_db::db_execute!(pool, format!("DROP FUNCTION IF EXISTS {func}()"))
            .expect("drop inject function");
    }

    #[tokio::test]
    async fn pg_all_missing_are_created() {
        let Some((pool, state)) = pg_case().await else {
            return;
        };
        all_missing_are_created(&pool, &state).await;
    }

    #[tokio::test]
    async fn pg_second_grant_failure_rolls_back_first_and_retry_succeeds() {
        let Some((pool, state)) = pg_case().await else {
            return;
        };

        let name = inject_pg_trigger(&pool, Injection::FailInsert).await;
        let outcome = call_ensure(&state).await;
        remove_pg_trigger(&pool, &name).await;

        assert_insert_failure(outcome, &pool).await;
        retry_after_injection_cleared(&pool, &state).await;
    }

    #[tokio::test]
    async fn pg_verify_failure_rolls_back_and_retry_succeeds() {
        let Some((pool, state)) = pg_case().await else {
            return;
        };

        let name = inject_pg_trigger(&pool, Injection::WriteDisabled).await;
        let outcome = call_ensure(&state).await;
        remove_pg_trigger(&pool, &name).await;

        assert_verify_failure(outcome, &pool).await;
        retry_after_injection_cleared(&pool, &state).await;
    }

    #[tokio::test]
    async fn pg_all_active_is_idempotent() {
        let Some((pool, state)) = pg_case().await else {
            return;
        };
        all_active_is_idempotent(&pool, &state).await;
    }

    #[tokio::test]
    async fn pg_partial_existing_provisions_only_missing() {
        let Some((pool, state)) = pg_case().await else {
            return;
        };
        partial_existing_provisions_only_missing(&pool, &state).await;
    }

    #[tokio::test]
    async fn pg_disabled_conflict_commits_missing() {
        let Some((pool, state)) = pg_case().await else {
            return;
        };
        disabled_conflict_commits_missing(&pool, &state).await;
    }
}
