//! Integration test helper (WP-1C-S4 contract MySQL arm): connect shared
//! MySQL, create unique `test_<pkg>_<pid>_<uuid>` DB, run prue ensure_schema.
//! Falls back to a local testcontainers MySQL container when env vars are
//! absent.
#![allow(dead_code)]
use digua_common_db::DbPool;
use sqlx::MySqlPool;
use std::time::Duration;

pub async fn spawn_mysql() -> DbPool {
    match (
        std::env::var("TEST_MYSQL_HOST").ok(),
        std::env::var("TEST_MYSQL_PORT").ok(),
    ) {
        (Some(host), Some(port)) => spawn_shared(host, port).await,
        _ => spawn_local().await,
    }
}

async fn spawn_shared(host: String, port: String) -> DbPool {
    let port: u16 = port.parse().expect("TEST_MYSQL_PORT must be u16");
    let db_name = format!(
        "test_{}_{}_{}",
        env!("CARGO_PKG_NAME"),
        std::process::id(),
        uuid::Uuid::new_v4().simple()
    );

    let admin_url = format!("mysql://root@{host}:{port}/");
    let admin = MySqlPool::connect(&admin_url)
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
    let pool = build_pool(&url).await;
    prue_backend::db::ensure_schema(&pool)
        .await
        .expect("ensure prue schema");
    pool
}

async fn spawn_local() -> DbPool {
    use testcontainers::runners::AsyncRunner;
    use testcontainers::ImageExt;
    use testcontainers_modules::mysql::Mysql;
    let c = Mysql::default()
        .with_cmd(["--innodb-use-native-aio=0"])
        .start()
        .await
        .expect("start local mysql container");
    let host = c.get_host().await.expect("mysql host");
    let port = c.get_host_port_ipv4(3306).await.expect("mysql port");
    let url = format!("mysql://root@{host}:{port}/test");
    let pool = build_pool(&url).await;
    // 防止容器在函数返回后被 drop 回收
    std::mem::forget(c);
    prue_backend::db::ensure_schema(&pool)
        .await
        .expect("ensure prue schema");
    pool
}

async fn build_pool(url: &str) -> DbPool {
    let opts = sqlx::pool::PoolOptions::<sqlx::MySql>::new()
        .max_connections(4)
        .acquire_timeout(Duration::from_secs(5))
        .after_connect(|conn, _meta| {
            Box::pin(async move {
                sqlx::query("SET time_zone = '+00:00'")
                    .execute(conn)
                    .await?;
                Ok(())
            })
        });
    let pool = opts.connect(url).await.expect("connect mysql");
    DbPool::from(pool)
}
