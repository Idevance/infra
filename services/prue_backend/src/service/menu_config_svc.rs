//! 菜单配置服务（prue_backend）。
//!
//! # 三方言（MySQL / PostgreSQL / SQLite）
//!
//! WP-1C-S4 起 SQL 层收敛到 [`crate::store::MenuConfigStore`]
//! （`src/store/`：方言差异只出现在 SQL 实现的三个纯文本 helper 与 publish
//! 的三方言事务分支里，全部自本文件的原始实现**逐字迁移**）。本文件只保留
//! 业务逻辑：校验、nanoid/etag 生成、draft/etag 守卫、clone 命名、软删守卫、
//! sanitize 与 DTO 转换。

use crate::{
    dto::{
        validate_routes_json, CreateMenuConfigRequest, MenuConfigDetail, MenuConfigListResponse,
        MenuConfigSummary, UpdateMenuConfigRequest,
    },
    error::{AppError, AppResult},
    service::{etag, sanitize},
    state::AppState,
    store::{MenuConfigRow, MenuConfigStore, NewMenuConfig, SqlMenuConfigStore},
};
use nanoid::nanoid;
use serde_json::Value;

pub struct MenuConfigService {
    state: AppState,
}

impl MenuConfigService {
    pub fn new(state: AppState) -> Self {
        Self { state }
    }

    fn store(&self) -> SqlMenuConfigStore {
        SqlMenuConfigStore::new((*self.state.db).clone())
    }

    pub async fn list(&self) -> AppResult<MenuConfigListResponse> {
        let rows = self.store().list().await?;

        let total = rows.len() as u64;
        let items = rows.into_iter().map(Self::to_summary).collect();

        Ok(MenuConfigListResponse { items, total })
    }

    pub async fn create(&self, req: CreateMenuConfigRequest) -> AppResult<MenuConfigDetail> {
        validate_routes_json(&req.routes_json).map_err(AppError::Validation)?;

        let id = nanoid!();
        let next_version = self.next_version().await?;
        let routes_etag = etag::compute(&req.routes_json);
        let routes_json = serde_json::to_string(&req.routes_json)
            .map_err(|e| AppError::Validation(e.to_string()))?;

        self.store()
            .insert_draft(&NewMenuConfig {
                id: id.clone(),
                version: next_version,
                name: req.name,
                description: req.description,
                routes_json,
                routes_etag,
                created_by: req.created_by,
            })
            .await?;

        self.get(&id).await
    }

    pub async fn get(&self, id: &str) -> AppResult<MenuConfigDetail> {
        let row = self.get_row(id).await?;
        Self::to_detail(row)
    }

    pub async fn update(
        &self,
        id: &str,
        req: UpdateMenuConfigRequest,
    ) -> AppResult<MenuConfigDetail> {
        let existing = self.get_row(id).await?;
        if existing.status != "draft" {
            return Err(AppError::Conflict(
                "only draft menu configs can be updated".to_string(),
            ));
        }

        let if_match = req
            .if_match_etag
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                AppError::Validation("if_match_etag is required for updates".to_string())
            })?;

        if if_match != existing.routes_etag {
            return Err(AppError::EtagConflict {
                current_etag: existing.routes_etag.clone(),
                updated_at: existing.updated_at,
            });
        }

        let routes_value = match req.routes_json {
            Some(value) => {
                validate_routes_json(&value).map_err(AppError::Validation)?;
                value
            }
            None => serde_json::from_str(&existing.routes_json)
                .map_err(|e| AppError::Validation(e.to_string()))?,
        };

        let name = req.name.unwrap_or(existing.name);
        let description = req.description.or(existing.description);
        let new_etag = etag::compute(&routes_value);
        let routes_json = serde_json::to_string(&routes_value)
            .map_err(|e| AppError::Validation(e.to_string()))?;

        self.store()
            .update_draft(
                id,
                name,
                description,
                routes_json,
                new_etag,
                &existing.routes_etag,
            )
            .await?;

        self.get(id).await
    }

    pub async fn publish(&self, id: &str) -> AppResult<MenuConfigDetail> {
        let existing = self.get_row(id).await?;
        let routes_value: Value = serde_json::from_str(&existing.routes_json)
            .map_err(|e| AppError::Validation(e.to_string()))?;
        validate_routes_json(&routes_value).map_err(AppError::Validation)?;

        // 原子切换在 SQL 实现的事务内（三方言，逐字保留——survey 04 §1.4 白名单）。
        self.store().publish(id).await?;

        self.get(id).await
    }

    pub async fn clone_config(&self, id: &str) -> AppResult<MenuConfigDetail> {
        let existing = self.get_row(id).await?;
        let new_id = nanoid!();
        let next_version = self.next_version().await?;
        let cloned_name = format!("{} copy", existing.name);

        self.store()
            .insert_draft(&NewMenuConfig {
                id: new_id.clone(),
                version: next_version,
                name: cloned_name,
                description: existing.description.clone(),
                routes_json: existing.routes_json.clone(),
                routes_etag: existing.routes_etag.clone(),
                created_by: existing.created_by.clone(),
            })
            .await?;

        self.get(&new_id).await
    }

    pub async fn delete(&self, id: &str) -> AppResult<()> {
        let existing = self.get_row(id).await?;
        if existing.status == "published" || existing.is_active {
            return Err(AppError::Conflict(
                "published menu configs cannot be deleted".to_string(),
            ));
        }

        let deleted = self.store().soft_delete(id).await?;
        if !deleted {
            return Err(AppError::NotFound);
        }

        Ok(())
    }

    pub async fn active_routes(&self) -> AppResult<Value> {
        let row = self.store().active_routes().await?;

        match row {
            Some(routes_json) => {
                let mut value: Value = serde_json::from_str(&routes_json)
                    .map_err(|e| AppError::Validation(e.to_string()))?;
                sanitize::strip_internal_fields(&mut value);
                Ok(value)
            }
            None => Ok(Value::Array(vec![])),
        }
    }

    async fn next_version(&self) -> AppResult<i64> {
        // Includes soft-deleted rows: version never reuses a number, otherwise
        // rewind-after-delete collides with UNIQUE(version).
        Ok(self.store().max_version().await? + 1)
    }

    async fn get_row(&self, id: &str) -> AppResult<MenuConfigRow> {
        self.store().get(id).await?.ok_or(AppError::NotFound)
    }

    fn to_summary(row: MenuConfigRow) -> MenuConfigSummary {
        MenuConfigSummary {
            id: row.id,
            version: row.version,
            name: row.name,
            description: row.description,
            status: row.status,
            is_active: row.is_active,
            created_by: row.created_by,
            created_at: row.created_at,
            updated_at: row.updated_at,
            published_at: row.published_at,
            routes_etag: row.routes_etag,
        }
    }

    fn to_detail(row: MenuConfigRow) -> AppResult<MenuConfigDetail> {
        let routes_json = serde_json::from_str(&row.routes_json)
            .map_err(|e| AppError::Validation(e.to_string()))?;

        Ok(MenuConfigDetail {
            id: row.id,
            version: row.version,
            name: row.name,
            description: row.description,
            routes_json,
            status: row.status,
            is_active: row.is_active,
            created_by: row.created_by,
            created_at: row.created_at,
            updated_at: row.updated_at,
            published_at: row.published_at,
            routes_etag: row.routes_etag,
        })
    }
}
