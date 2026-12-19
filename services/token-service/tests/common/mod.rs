//! 集成测试公共 helper：起 MySQL 容器 + 跑 migrations
//!
//! 两条路径：
//! 1. 环境变量 `TEST_MYSQL_HOST` + `TEST_MYSQL_PORT` 存在时，连共享 MySQL，
//!    建独立 `test_<svc>_<pid>_<uuid>` database，跑 migrations。
//!    用于 `scripts/run-tests-docker.js` 的共享模式。
//! 2. 否则回退到本地 testcontainers 自己起一个 mysql 容器（保留 `cargo test` 单跑体验）。
// 每个 test target 独立编译一份 common 模块；未被该 target 引用的 helper
// （如 PEM 常量、build_state）在此 target 中即 dead code，属共享模块的预期行为。
#![allow(dead_code)]
use sqlx::mysql::{MySqlPool, MySqlPoolOptions};
use std::time::Duration;
use testcontainers::runners::AsyncRunner;
use testcontainers::ImageExt;
use testcontainers_modules::mysql::Mysql;
use token_service::db::DbPool;

/// 按序执行的迁移列表。直接复用生产代码的 `db::MIGRATIONS`，避免两份清单漂移。
///
/// 测试库每次都是新建的，所以这里无条件按序执行全部迁移，不需要 marker 判定
/// （生产路径的 marker 逻辑由 `tests/migration_marker_test.rs` 单独覆盖）。
pub use token_service::db::MIGRATIONS;

/// 建测试库连接池（**不**跑迁移）。
///
/// 中断恢复测试（WP-02-R2）用它先构造 V001-V004 / 中间态，再单独驱动 V005。
pub async fn spawn_mysql_unmigrated() -> DbPool {
    if let (Ok(host), Ok(port)) = (
        std::env::var("TEST_MYSQL_HOST"),
        std::env::var("TEST_MYSQL_PORT"),
    ) {
        return spawn_shared(host, port).await;
    }

    // 关闭 InnoDB native AIO，规避宿主 aio-max-nr 不足导致的 io_setup() EAGAIN
    let container = Mysql::default()
        .with_cmd(["--innodb-use-native-aio=0"])
        .start()
        .await
        .expect("start mysql");
    let host = container.get_host().await.expect("mysql host");
    let port = container
        .get_host_port_ipv4(3306)
        .await
        .expect("mysql port");
    let url = format!("mysql://root@{}:{}/test", host, port);

    let pool = build_pool(&url).await;
    // 防止容器在函数返回后被 drop 回收，导致后续查询 PoolTimedOut
    std::mem::forget(container);
    DbPool::from(pool)
}

/// 建库 + 跑完全部迁移（rust_step 先于 SQL 脚本，与生产 `init_schema` 同序）。
pub async fn spawn_mysql() -> DbPool {
    let pool = spawn_mysql_unmigrated().await;
    run_migrations(&pool).await;
    pool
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
    DbPool::from(pool)
}

async fn build_pool(url: &str) -> MySqlPool {
    MySqlPoolOptions::new()
        .max_connections(4)
        .acquire_timeout(Duration::from_secs(5))
        .after_connect(|conn, _meta| {
            Box::pin(async move {
                sqlx::query("SET time_zone = '+00:00'")
                    .execute(conn)
                    .await?;
                Ok(())
            })
        })
        .connect(url)
        .await
        .expect("connect mysql")
}

/// 与生产 `init_schema` 同序执行迁移（WP-02-R2）：rust_step 先于 SQL 脚本、
/// 逐条 SQL 自动提交（无迁移级事务，忠实模拟真实执行边界）。
pub async fn run_migrations(pool: &DbPool) {
    let mysql = pool.as_mysql().expect("mysql pool for test migrations");
    for m in MIGRATIONS {
        if let Some(step) = m.rust_step {
            token_service::db::run_rust_step(pool, step)
                .await
                .expect("rust migration step");
        }
        // 先剥离整行注释，避免以 `--` 开头的语句被整条跳过导致建表缺失
        let cleaned = m
            .sql_mysql
            .lines()
            .filter(|l| !l.trim_start().starts_with("--"))
            .collect::<Vec<_>>()
            .join("\n");
        for stmt in cleaned.split(';') {
            let s = stmt.trim();
            if s.is_empty() {
                continue;
            }
            sqlx::query(s).execute(mysql).await.expect("run migration");
        }
    }
}

/// 手工执行一份 MySQL 迁移脚本（与生产 `apply_sql_script` 同口径：剥注释 +
/// 分号切分、逐条自动提交）。中断恢复测试用它构造真实执行边界的前置状态。
pub async fn apply_mysql_script(pool: &sqlx::MySqlPool, script: &str) {
    let cleaned = script
        .lines()
        .filter(|l| !l.trim_start().starts_with("--"))
        .collect::<Vec<_>>()
        .join("\n");
    for stmt in cleaned.split(';') {
        let s = stmt.trim();
        if s.is_empty() {
            continue;
        }
        sqlx::query(s).execute(pool).await.unwrap_or_else(|e| {
            panic!("apply mysql stmt `{}`: {e}", s.lines().next().unwrap_or(""))
        });
    }
}

/// 测试用 PEM（与 workspace 的 libs/common-jwt fixtures 同源）。
pub const TEST_PRIVATE_PEM: &str =
    include_str!("../../../../libs/common-jwt/tests/fixtures/test_private.pem");
pub const TEST_PUBLIC_PEM: &str =
    include_str!("../../../../libs/common-jwt/tests/fixtures/test_public.pem");

/// 构造带真实 DB pool 的 TokenServerState（HTTP 级测试用，oneshot 房规）。
/// `user_service_url` 指向不可达地址 → claims 拉取走降级路径。
///
/// `service_jwt_grant_admins` / `service_jwt_bootstrap_token_admins` 默认均为
/// **空清单**（fail-closed：任何 service-jwt 调 grant / Bootstrap Token 管理
/// 面都会 403）——需要放行的测试用 [`build_state_with_admins`]
///（grant 面）/ [`build_state_with_bootstrap_admins`]（Bootstrap Token 面）。
pub fn build_state(pool: DbPool) -> token_service::TokenServerState {
    build_state_with_bootstrap_admins(pool, Vec::new(), Vec::new())
}

/// 同 [`build_state`]，但可指定 grant 管理员清单
///（WP-LMMS-SERVICE-JWT-AUDIENCE-ADMIN-02 P1-01）。Bootstrap Token 清单为空。
pub fn build_state_with_admins(pool: DbPool, admins: Vec<&str>) -> token_service::TokenServerState {
    build_state_with_bootstrap_admins(pool, admins, Vec::new())
}

/// 同 [`build_state`]，但可分别指定 grant 管理员与 Bootstrap Token 管理员
/// 清单（WP-LMMS-SERVICE-AUTH-FIX1；两份清单相互独立）。
pub fn build_state_with_bootstrap_admins(
    pool: DbPool,
    grant_admins: Vec<&str>,
    bootstrap_admins: Vec<&str>,
) -> token_service::TokenServerState {
    build_state_with_stores(
        pool.clone(),
        grant_admins,
        bootstrap_admins,
        std::sync::Arc::new(token_service::store::SqlTokenStore::new(pool.clone())),
        std::sync::Arc::new(token_service::store::SqlOAuthClientStore::new(pool)),
    )
}

/// [`build_state_with_bootstrap_admins`] with injected stores: tests pass the
/// in-memory implementations to run the HTTP layer without a database.
pub fn build_state_with_stores(
    pool: DbPool,
    grant_admins: Vec<&str>,
    bootstrap_admins: Vec<&str>,
    token_store: std::sync::Arc<dyn token_service::store::TokenStore>,
    oauth_client_store: std::sync::Arc<dyn token_service::store::OAuthClientStore>,
) -> token_service::TokenServerState {
    // fixture PEM 以 legacy kid="default" 进 keystore（内存构造，不落盘），
    // 与 mint_service_bearer / sign_token 的 legacy kid 链路一致。
    let keystore = token_service::keystore::KeyStore::from_legacy_pems(
        TEST_PRIVATE_PEM.to_string(),
        TEST_PUBLIC_PEM.to_string(),
        std::path::Path::new("test-keystore.json"),
        2_592_000,
    )
    .expect("test keystore");
    let jwks = std::sync::Arc::new(
        idevance_common_jwt::JWKSCache::from_pem(TEST_PUBLIC_PEM).expect("jwks from pem"),
    );
    token_service::TokenServerState {
        db: pool,
        issuer: std::sync::Arc::new(
            token_service::TokenIssuer::new(TEST_PRIVATE_PEM, "test-issuer").expect("issuer"),
        ),
        issuer_str: "test-issuer".into(),
        default_resource_ttl_sec: 3600,
        http_client: std::sync::Arc::new(idevance_common_http::ResilientClient::new(
            reqwest::Client::new(),
            idevance_common_http::ResilienceConfig::default(),
            std::sync::Arc::new(idevance_common_http::NoopObserver),
        )),
        user_service_url: "http://iam-service:8081".into(),
        keys: std::sync::Arc::new(std::sync::RwLock::new(keystore)),
        jwks,
        service_jwt_grant_admins: std::sync::Arc::new(
            grant_admins.into_iter().map(String::from).collect(),
        ),
        service_jwt_bootstrap_token_admins: std::sync::Arc::new(
            bootstrap_admins.into_iter().map(String::from).collect(),
        ),
        key_admins: std::sync::Arc::new(Vec::new()),
        oauth_client_admins: std::sync::Arc::new(Vec::new()),
        user_jwt_callers: std::sync::Arc::new(vec!["iam-service".to_string()]),
        internal_bootstrap_callers: std::sync::Arc::new(vec!["iam-service".to_string()]),
        cross_tenant_service_callers: std::sync::Arc::new(vec!["iam-service".to_string()]),
        token_store,
        oauth_client_store,
        blacklist: Some(idevance_common_cache::TokenBlacklistService::new(
            std::sync::Arc::new(idevance_common_cache::MemoryCache::new(1024)),
            "superpowers:",
        )),
    }
}

/// Inert `DbPool` for store-injected tests: lazily connected to an unroutable
/// address with a short acquire timeout. Nothing in the request path should
/// touch it; if something does, the test fails fast instead of silently
/// reaching a real database.
pub fn inert_pool() -> DbPool {
    let pool = MySqlPoolOptions::new()
        .acquire_timeout(Duration::from_millis(500))
        .connect_lazy("mysql://root@127.0.0.1:1/inert")
        .expect("connect_lazy only parses the URL");
    DbPool::from(pool)
}

/// Zero-DB state: HTTP → handler → service → in-memory stores.
pub fn build_state_inmemory() -> token_service::TokenServerState {
    build_state_with_stores(
        inert_pool(),
        Vec::new(),
        Vec::new(),
        std::sync::Arc::new(token_service::store::in_memory::InMemoryTokenStore::default()),
        std::sync::Arc::new(token_service::store::in_memory::InMemoryOAuthClientStore::new()),
    )
}
