//! WP-LMMS-FILE-SERVICE-CORRECTNESS-FIX1（PostgreSQL 侧）:
//! 在真实 PG 上验证 service 层修复——
//! - 3.1 CrossTenant 上传显式拒绝（fail-closed，不落租户 1）
//! - 3.2 query_files 过滤（user_id / filename / CrossTenant 收窄）真正进 SQL
//! - 3.3 COUNT 与列表同过滤集，total = 完整匹配数
//! - 3.4 upload 持久化内容 SHA-256
//! - 租户隔离（读/删/查）在 PG 方言下同样成立
//!
//! 走 TEST_PG_URL 外部容器模式（与 pg_roundtrip_test 相同）；未设时 skip。
#![cfg(feature = "postgres")]

use bytes::Bytes;
use chrono::{Duration, Utc};
use idevance_common_jwt::JWKSCache;
use idevance_jwt_ctx::TenantScope;
use file_service::models::file_info::{QueryFiles, UploadFileMeta};
use file_service::services::FileService;
use file_service::storage::ObjectStore;
use jwt_simple::prelude::*;
use sha2::{Digest, Sha256};
use std::sync::Arc;

fn test_pg_url() -> Option<String> {
    match std::env::var("TEST_PG_URL") {
        Ok(url) if !url.trim().is_empty() => Some(url),
        _ => {
            eprintln!("[pg_correctness] TEST_PG_URL not set — skipped");
            None
        }
    }
}

fn with_db(url: &str, db: &str) -> String {
    let (base, _) = url.rsplit_once('/').expect("TEST_PG_URL must contain /db");
    format!("{base}/{db}")
}

async fn fresh_pg_pool() -> Option<idevance_common_db::DbPool> {
    let url = test_pg_url()?;
    let db_name = format!(
        "test_file_fix1_{}_{}",
        std::process::id(),
        uuid::Uuid::new_v4().simple()
    );
    let admin = sqlx::PgPool::connect(&url).await.expect("admin connect pg");
    sqlx::query(&format!("CREATE DATABASE \"{db_name}\""))
        .execute(&admin)
        .await
        .expect("create test database");
    let pool = file_service::db::init_pool(&with_db(&url, &db_name))
        .await
        .expect("init_pool");
    file_service::db::ensure_schema(&pool)
        .await
        .expect("ensure_schema");
    Some(pool)
}

fn make_service(pool: idevance_common_db::DbPool) -> FileService {
    let key_pair = RS256KeyPair::generate(2048).unwrap();
    let jwks = Arc::new(JWKSCache::from_pem(&key_pair.public_key().to_pem().unwrap()).unwrap());
    let dir = tempfile::tempdir().expect("tempdir");
    let storage = Arc::new(file_service::storage::LocalStorage::new(
        dir.path().to_str().unwrap(),
    )) as Arc<dyn ObjectStore>;
    std::mem::forget(dir); // 测试进程存活期间保持 storage 目录存在
    FileService::new(pool, storage, String::new(), 100 * 1024 * 1024, jwks)
}

fn meta(filename: &str, user_id: Option<&str>) -> UploadFileMeta {
    UploadFileMeta {
        filename: filename.to_string(),
        content_type: Some("text/plain".to_string()),
        tenant_id: None,
        user_id: user_id.map(str::to_string),
        is_temporary: None,
        expires_in_seconds: None,
    }
}

fn sha256_hex(data: &[u8]) -> String {
    let digest = Sha256::digest(data);
    format!("{digest:x}")
}

/// 递增 created_at（n 越大越新）保证排序确定。
async fn seed(
    pool: &idevance_common_db::DbPool,
    n: i64,
    tenant_id: i64,
    user_id: &str,
    filename: &str,
) -> String {
    let id = uuid::Uuid::new_v4().to_string();
    let ts = Utc::now() - Duration::minutes(1000 - n);
    idevance_common_db::db_execute!(
        pool,
        r#"INSERT INTO file_files
           (id, filename, content_type, size, hash, storage_path, tenant_id, user_id, is_temporary, expires_at, created_at, updated_at)
           VALUES (?, ?, 'text/plain', 10, NULL, ?, ?, ?, false, NULL, ?, ?)"#,
        &id,
        filename,
        format!("seed/{id}"),
        tenant_id,
        user_id,
        ts,
        ts
    )
    .expect("seed on pg");
    id
}

async fn seed_dataset(pool: &idevance_common_db::DbPool) {
    for n in 1..=3 {
        seed(pool, n, 1, "u1", "alpha.txt").await;
    }
    for n in 4..=5 {
        seed(pool, n, 1, "u1", "beta.txt").await;
    }
    for n in 6..=7 {
        seed(pool, n, 1, "u2", "alpha.txt").await;
    }
    for n in 1..=4 {
        seed(pool, n, 2, "u1", "alpha.txt").await;
    }
}

fn q(user_id: Option<&str>, filename: Option<&str>, page: u32, size: u32) -> QueryFiles {
    QueryFiles {
        tenant_id: None,
        user_id: user_id.map(str::to_string),
        filename: filename.map(str::to_string),
        page: Some(page),
        size: Some(size),
    }
}

#[tokio::test]
async fn pg_upload_persists_sha256_and_rejects_cross_tenant() {
    let Some(pool) = fresh_pg_pool().await else {
        return;
    };
    let svc = make_service(pool.clone());

    // 3.4：已知内容 → SHA-256 持久化（DB 读回校验）
    let content = b"hello world";
    let info = svc
        .upload(
            Bytes::from_static(b"hello world"),
            meta("known.txt", Some("u1")),
            &TenantScope::Single(3),
        )
        .await
        .expect("upload on pg");
    let expected = sha256_hex(content);
    assert_eq!(info.hash.as_deref(), Some(expected.as_str()));
    assert_eq!(info.tenant_id, 3, "tenant_id 来自 scope");

    let (db_hash, db_tenant): (Option<String>, i64) =
        sqlx::query_as("SELECT hash, tenant_id FROM file_files WHERE id = $1")
            .bind(&info.id)
            .fetch_one(pool.as_postgres().expect("pg pool"))
            .await
            .expect("fetch row on pg");
    assert_eq!(db_hash.as_deref(), Some(expected.as_str()));
    assert_eq!(db_tenant, 3);

    // 3.1：CrossTenant 上传显式拒绝，不落租户 1（回归 unwrap_or(1)）
    let before = count_rows(&pool).await;
    let err = svc
        .upload(
            Bytes::from_static(b"cross tenant bytes"),
            meta("x.txt", None),
            &TenantScope::CrossTenant,
        )
        .await
        .expect_err("CrossTenant upload must be rejected");
    assert_eq!(err.code(), "FILE_ITEM_1002");
    assert_eq!(count_rows(&pool).await, before, "拒绝后不得产生新记录");

    // 无 tid 场景在 HTTP 层表现为 401（Principal 提取失败），
    // service 层类型上不可能出现"缺失 scope"——枚举无该形态。
}

async fn count_rows(pool: &idevance_common_db::DbPool) -> i64 {
    let (n,): (i64,) = sqlx::query_as("SELECT COUNT(*) FROM file_files")
        .fetch_one(pool.as_postgres().expect("pg pool"))
        .await
        .expect("count on pg");
    n
}

#[tokio::test]
async fn pg_query_files_filters_and_total() {
    let Some(pool) = fresh_pg_pool().await else {
        return;
    };
    let svc = make_service(pool.clone());
    seed_dataset(&pool).await;
    let t1 = TenantScope::Single(1);

    // 只按 user_id
    let r = svc
        .query_files(q(Some("u1"), None, 1, 20), &t1)
        .await
        .unwrap();
    assert_eq!((r.total, r.items.len()), (5, 5));

    // 只按 filename（模糊，PG 大小写敏感 LIKE）
    let r = svc
        .query_files(q(None, Some("lph"), 1, 20), &t1)
        .await
        .unwrap();
    assert_eq!((r.total, r.items.len()), (5, 5));

    // 组合
    let r = svc
        .query_files(q(Some("u1"), Some("alpha.txt"), 1, 20), &t1)
        .await
        .unwrap();
    assert_eq!((r.total, r.items.len()), (3, 3));

    // 空结果
    let r = svc
        .query_files(q(None, Some("no-such.bin"), 1, 20), &t1)
        .await
        .unwrap();
    assert_eq!((r.total, r.items.len()), (0, 0));

    // 分页：7 条 size=4 → page1=4/total=7, page2=3/total=7, page3=0/total=7
    for (page, expect_items) in [(1, 4usize), (2, 3), (3, 0)] {
        let r = svc.query_files(q(None, None, page, 4), &t1).await.unwrap();
        assert_eq!(r.total, 7, "page={page}");
        assert_eq!(r.items.len(), expect_items, "page={page}");
    }

    // CrossTenant 收窄：admin + tenant_id="2" → 只租户 2 的 4 条
    let mut query = q(None, None, 1, 20);
    query.tenant_id = Some("2".to_string());
    let r = svc
        .query_files(query, &TenantScope::CrossTenant)
        .await
        .unwrap();
    assert_eq!(r.total, 4);
    assert!(r.items.iter().all(|i| i.tenant_id == 2));

    // CrossTenant 不传 → 全量 11
    let r = svc
        .query_files(q(None, None, 1, 20), &TenantScope::CrossTenant)
        .await
        .unwrap();
    assert_eq!(r.total, 11);

    // CrossTenant 非法 tenant_id → 400（FILE_QUERY_2005）
    let mut query = q(None, None, 1, 20);
    query.tenant_id = Some("abc".to_string());
    let err = svc
        .query_files(query, &TenantScope::CrossTenant)
        .await
        .expect_err("invalid tenant_id must 400");
    assert_eq!(err.code(), "FILE_QUERY_2005");
}

#[tokio::test]
async fn pg_tenant_isolation_on_read_delete_and_query() {
    let Some(pool) = fresh_pg_pool().await else {
        return;
    };
    let svc = make_service(pool.clone());
    seed_dataset(&pool).await;

    let t1_only = seed(&pool, 50, 1, "u1", "private-t1.txt").await;

    // Single(2) 读不到租户 1 的文件
    let err = svc
        .get_file_info(&t1_only, &TenantScope::Single(2))
        .await
        .expect_err("cross-tenant read must fail");
    assert_eq!(err.code(), "FILE_ITEM_1001");

    // Single(2) 删不掉租户 1 的文件（内部 get 先行，404 短路）
    let err = svc
        .delete(&t1_only, &TenantScope::Single(2))
        .await
        .expect_err("cross-tenant delete must fail");
    assert_eq!(err.code(), "FILE_ITEM_1001");

    // 行仍在
    let (n,): (i64,) = sqlx::query_as("SELECT COUNT(*) FROM file_files WHERE id = $1")
        .bind(&t1_only)
        .fetch_one(pool.as_postgres().expect("pg pool"))
        .await
        .unwrap();
    assert_eq!(n, 1, "租户 1 的文件必须原样保留");

    // Single(1) 正常读
    let info = svc
        .get_file_info(&t1_only, &TenantScope::Single(1))
        .await
        .expect("own-tenant read ok");
    assert_eq!(info.filename, "private-t1.txt");

    // Single(2) 的列表 total 不包含租户 1 数据
    let r = svc
        .query_files(q(None, None, 1, 20), &TenantScope::Single(2))
        .await
        .unwrap();
    assert_eq!(r.total, 4);
    assert!(r.items.iter().all(|i| i.tenant_id == 2));
}
