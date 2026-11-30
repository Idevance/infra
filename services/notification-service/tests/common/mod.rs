//! Integration test helper: 启动/连接 MySQL，建 ntf schema。
//!
//! 两条路径：
//! 1. 环境变量 `TEST_MYSQL_HOST` + `TEST_MYSQL_PORT` 存在时，连共享 MySQL 容器，
//!    建独立 `test_<svc>_<pid>_<uuid>` database。
//!    用于 `scripts/run-tests-docker.js` 的共享模式（一个 mysql 容器供所有 service）。
//! 2. 否则回退到本地 testcontainers 自己起一个 mysql 容器（保留 `cargo test` 单跑体验）。
use notification_service::db::Db;
use testcontainers::runners::AsyncRunner;
use testcontainers::ImageExt;
use testcontainers_modules::mysql::Mysql;

pub type MysqlContainer = testcontainers::ContainerAsync<Mysql>;

pub struct DbHandle {
    pub db: Db,
    /// `None` 表示共享模式（容器由 `run-tests-docker.js` 管理生命周期）。
    #[allow(dead_code)] // held to keep the local testcontainer alive past the spawn function.
    pub container: Option<MysqlContainer>,
}

/// 既有集成用例的 seed / 断言 SQL 是 MySQL 方言（`JSON_EXTRACT`、`CAST(? AS JSON)` 等），
/// 而 `Db.pool` 已改为方言无关 `DbPool`。这里经 `as_mysql()` 取回底层 MySQL 池，
/// 让旧 SQL 原样跑在共享 MySQL 容器上（PG 往返由 `pg_roundtrip_test.rs` 单独覆盖，
/// 其断言走 `as_postgres()` + PG 方言 SQL）。
// common/mod.rs 按测试二进制各编译一份，不用它的用例（membership_projection_test）会报 dead_code。
#[allow(dead_code)]
pub fn mysql_pool(db: &Db) -> sqlx::MySqlPool {
    db.pool
        .as_mysql()
        .cloned()
        .expect("mysql pool (these tests run against the shared mysql container)")
}

pub async fn spawn_db() -> DbHandle {
    match (
        std::env::var("TEST_MYSQL_HOST").ok(),
        std::env::var("TEST_MYSQL_PORT").ok(),
    ) {
        (Some(host), Some(port)) => spawn_shared(host, port).await,
        _ => spawn_local().await,
    }
}

async fn spawn_shared(host: String, port: String) -> DbHandle {
    let port: u16 = port.parse().expect("TEST_MYSQL_PORT must be u16");
    let db_name = format!(
        "test_{}_{}_{}",
        env!("CARGO_PKG_NAME"),
        std::process::id(),
        uuid::Uuid::new_v4().simple()
    );

    let admin_url = format!("mysql://root@{host}:{port}/");
    let admin = sqlx::MySqlPool::connect(&admin_url)
        .await
        .expect("admin connect to shared mysql");
    sqlx::query(&format!(
        "CREATE DATABASE `{db_name}` CHARACTER SET utf8mb4"
    ))
    .execute(&admin)
    .await
    .expect("create test database");
    admin.close().await;

    let url = format!("mysql://root@{host}:{port}/{db_name}");
    let db = Db::connect(&url, 5).await.expect("connect test database");
    db.ensure_schema().await.expect("ensure ntf schema");

    DbHandle {
        db,
        container: None,
    }
}

async fn spawn_local() -> DbHandle {
    let c = Mysql::default()
        .with_cmd(["--innodb-use-native-aio=0"])
        .start()
        .await
        .expect("start local mysql container");
    let host = c.get_host().await.expect("mysql host");
    let port = c.get_host_port_ipv4(3306).await.expect("mysql port");
    let url = format!("mysql://root@{host}:{port}/test");
    let db = Db::connect(&url, 5).await.expect("connect local mysql");
    db.ensure_schema().await.expect("ensure ntf schema");

    DbHandle {
        db,
        container: Some(c),
    }
}

/// 双方言通用的取库入口（供本身不写方言 SQL 的用例使用，如 handler 级测试）：
/// 设了 `TEST_PG_URL`（与 `pg_roundtrip_test.rs` 同一约定，需 `--features postgres`）
/// 时建独立 PG 库；否则走 [`spawn_db`] 的 MySQL 路径。
/// 注意 CI 的 MySQL job 不跑 notification_service，而 PG job 两种 env 都设了，
/// 所以本函数在 CI 上恒走 PG —— MySQL 侧要在不设 `TEST_PG_URL` 的环境里另行执行。
// common/mod.rs 按测试二进制各编译一份，不用它的用例会报 dead_code。
#[allow(dead_code)]
pub async fn spawn_db_env() -> DbHandle {
    match std::env::var("TEST_PG_URL")
        .ok()
        .filter(|u| !u.trim().is_empty())
    {
        Some(url) => spawn_pg_or_mysql(&url).await,
        None => spawn_db().await,
    }
}

#[cfg(feature = "postgres")]
async fn spawn_pg_or_mysql(url: &str) -> DbHandle {
    let db_name = format!(
        "test_ntf_{}_{}",
        std::process::id(),
        uuid::Uuid::new_v4().simple()
    );
    let admin = sqlx::PgPool::connect(url).await.expect("admin connect pg");
    sqlx::query(&format!("CREATE DATABASE \"{db_name}\""))
        .execute(&admin)
        .await
        .expect("create test database");
    admin.close().await;

    let (base, _old) = url
        .rsplit_once('/')
        .expect("TEST_PG_URL must contain a /db");
    let db = Db::connect(&format!("{base}/{db_name}"), 5)
        .await
        .expect("connect fresh pg db");
    db.ensure_schema().await.expect("ensure ntf schema on pg");

    DbHandle {
        db,
        container: None,
    }
}

#[cfg(not(feature = "postgres"))]
async fn spawn_pg_or_mysql(_url: &str) -> DbHandle {
    spawn_db().await
}
