use crate::db::DbPool;
use crate::models::oauth_client::Client;
use crate::secret::{hash_client_secret, DEFAULT_DEV_CLIENT_SECRET};
use crate::store::{OAuthClientStore, OAuthClientStoreError, SqlOAuthClientStore};
use rand::distributions::Alphanumeric;
use rand::Rng;

// DTO 已移入 `store`（WP-1C-S1）；此处 re-export 保持路由层引用路径不变
// （`routes/admin.rs` / `routes/api_key.rs` 仍经 `oauth_client_svc::ClientView` 引用）。
pub use crate::store::{ClientPatch, ClientView};

fn sql_store(pool: &DbPool) -> SqlOAuthClientStore {
    SqlOAuthClientStore::new(pool.clone())
}

pub fn generate_client_secret() -> String {
    rand::thread_rng()
        .sample_iter(&Alphanumeric)
        .take(40)
        .map(char::from)
        .collect()
}

pub async fn find_by_id_with_store<S: OAuthClientStore + ?Sized>(
    store: &S,
    client_id: &str,
) -> Result<Option<Client>, OAuthClientStoreError> {
    store.find(client_id).await
}

pub async fn list_with_store<S: OAuthClientStore + ?Sized>(
    store: &S,
    keyword: Option<&str>,
    status: Option<&str>,
    page: u32,
    size: u32,
) -> Result<(Vec<ClientView>, i64), OAuthClientStoreError> {
    store.list(keyword, status, page, size).await
}

pub async fn delete_with_store<S: OAuthClientStore + ?Sized>(
    store: &S,
    client_id: &str,
) -> Result<bool, OAuthClientStoreError> {
    store.delete(client_id).await
}

pub fn generate_client_id(name: &str) -> String {
    let slug: String = name
        .to_lowercase()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect();
    let suffix: String = rand::thread_rng()
        .sample_iter(&Alphanumeric)
        .take(6)
        .map(char::from)
        .collect::<String>()
        .to_lowercase();
    let trimmed = slug.trim_matches('-');
    let base = if trimmed.is_empty() {
        "client"
    } else {
        trimmed
    };
    format!("{}-{}", base, suffix)
}

pub async fn find_by_id(pool: &DbPool, client_id: &str) -> Result<Option<Client>, sqlx::Error> {
    sql_store(pool)
        .find(client_id)
        .await
        .map_err(OAuthClientStoreError::into_sqlx_error)
}

pub async fn insert_with_store<S: OAuthClientStore + ?Sized>(
    store: &S,
    c: &Client,
) -> Result<(), OAuthClientStoreError> {
    store.insert(c).await
}

pub async fn insert(pool: &DbPool, c: &Client) -> Result<(), sqlx::Error> {
    sql_store(pool)
        .insert(c)
        .await
        .map_err(OAuthClientStoreError::into_sqlx_error)
}

fn default_clients() -> Vec<Client> {
    let hash = hash_client_secret(DEFAULT_DEV_CLIENT_SECRET);
    vec![
        Client {
            client_id: "api-gateway".into(),
            client_secret_hash: hash.clone(),
            name: "API Gateway".into(),
            permissions: vec!["token:issue".into(), "token:revoke".into()],
            grant_types: vec!["authorization_code".into(), "refresh_token".into()],
            access_token_ttl_sec: 3600,
            refresh_token_ttl_sec: 2592000,
            status: "active".into(),
            user_id: None,
            expires_at: None,
        },
        Client {
            client_id: "token-service".into(),
            client_secret_hash: hash.clone(),
            name: "Token Service".into(),
            permissions: vec![
                "token:issue".into(),
                "token:revoke".into(),
                "token:refresh".into(),
                "user:read".into(),
            ],
            grant_types: vec!["authorization_code".into(), "refresh_token".into()],
            access_token_ttl_sec: 3600,
            refresh_token_ttl_sec: 2592000,
            status: "active".into(),
            user_id: None,
            expires_at: None,
        },
        Client {
            client_id: "user-service".into(),
            client_secret_hash: hash.clone(),
            name: "User Service".into(),
            permissions: vec![
                "user:read".into(),
                "user:write".into(),
                "role:read".into(),
                "permission:read".into(),
            ],
            grant_types: vec!["client_credentials".into()],
            access_token_ttl_sec: 3600,
            refresh_token_ttl_sec: 2592000,
            status: "active".into(),
            user_id: None,
            expires_at: None,
        },
        Client {
            client_id: "notification-service".into(),
            client_secret_hash: hash,
            name: "Notification Service".into(),
            permissions: vec!["notify:send".into(), "notify:read".into()],
            grant_types: vec!["client_credentials".into()],
            access_token_ttl_sec: 3600,
            refresh_token_ttl_sec: 2592000,
            status: "active".into(),
            user_id: None,
            expires_at: None,
        },
    ]
}

/// 空表时插入 4 条默认客户端；返回 affected rows。已存在则 0。
/// （不加事务——与原实现一致：seed 依赖 count 前置检查 + 主键幂等。）
pub async fn seed_default_clients_with_store<S: OAuthClientStore + ?Sized>(
    store: &S,
) -> Result<u64, OAuthClientStoreError> {
    let n = store.count().await?;
    if n > 0 {
        return Ok(0);
    }
    for c in default_clients() {
        store.insert(&c).await?;
    }
    Ok(4)
}

/// 空表时插入 4 条默认客户端；返回 affected rows。已存在则 0。
pub async fn seed_default_clients(pool: &DbPool) -> Result<u64, sqlx::Error> {
    seed_default_clients_with_store(&sql_store(pool))
        .await
        .map_err(OAuthClientStoreError::into_sqlx_error)
}

pub async fn list(
    pool: &DbPool,
    keyword: Option<&str>,
    status: Option<&str>,
    page: u32,
    size: u32,
) -> Result<(Vec<ClientView>, i64), sqlx::Error> {
    sql_store(pool)
        .list(keyword, status, page, size)
        .await
        .map_err(OAuthClientStoreError::into_sqlx_error)
}

/// Patch 合并逻辑（find → 应用 patch → update_fields）留在 service 层。
pub async fn update_with_store<S: OAuthClientStore + ?Sized>(
    store: &S,
    client_id: &str,
    patch: &ClientPatch,
) -> Result<bool, OAuthClientStoreError> {
    let current = store.find(client_id).await?;
    let Some(mut c) = current else {
        return Ok(false);
    };
    if let Some(v) = &patch.name {
        c.name = v.clone();
    }
    if let Some(v) = &patch.permissions {
        c.permissions = v.clone();
    }
    if let Some(v) = &patch.grant_types {
        c.grant_types = v.clone();
    }
    if let Some(v) = patch.access_token_ttl_sec {
        c.access_token_ttl_sec = v;
    }
    if let Some(v) = patch.refresh_token_ttl_sec {
        c.refresh_token_ttl_sec = v;
    }
    if let Some(v) = &patch.status {
        c.status = v.clone();
    }
    store
        .update_fields(
            client_id,
            c.name,
            c.permissions,
            c.grant_types,
            c.access_token_ttl_sec,
            c.refresh_token_ttl_sec,
            c.status,
        )
        .await
}

pub async fn update(
    pool: &DbPool,
    client_id: &str,
    patch: &ClientPatch,
) -> Result<bool, sqlx::Error> {
    update_with_store(&sql_store(pool), client_id, patch)
        .await
        .map_err(OAuthClientStoreError::into_sqlx_error)
}

pub async fn delete(pool: &DbPool, client_id: &str) -> Result<bool, sqlx::Error> {
    sql_store(pool)
        .delete(client_id)
        .await
        .map_err(OAuthClientStoreError::into_sqlx_error)
}

/// 重置 secret，返回明文 secret；未找到客户端时返回 None。
pub async fn reset_secret_with_store<S: OAuthClientStore + ?Sized>(
    store: &S,
    client_id: &str,
) -> Result<Option<String>, OAuthClientStoreError> {
    let plain = generate_client_secret();
    let hash = hash_client_secret(&plain);
    let updated = store.update_secret_hash(client_id, &hash).await?;
    if updated {
        Ok(Some(plain))
    } else {
        Ok(None)
    }
}

/// 重置 secret，返回明文 secret；未找到客户端时返回 None。
pub async fn reset_secret(pool: &DbPool, client_id: &str) -> Result<Option<String>, sqlx::Error> {
    reset_secret_with_store(&sql_store(pool), client_id)
        .await
        .map_err(OAuthClientStoreError::into_sqlx_error)
}
