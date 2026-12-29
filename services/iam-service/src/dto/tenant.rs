use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use sqlx::FromRow;
use utoipa::{IntoParams, ToSchema};
use validator::{Validate, ValidationError};

#[derive(Debug, Deserialize, Validate, ToSchema)]
pub struct CreateTenantRequest {
    #[validate(custom(function = "validate_slug"))]
    pub tenant_slug: String,
    #[validate(length(min = 1, max = 128))]
    pub display_name: String,
    #[validate(length(min = 1, max = 50))]
    pub admin_username: String,
    #[validate(length(min = 8, max = 128))]
    pub admin_password: String,
    #[validate(email)]
    pub admin_email: Option<String>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct CreateTenantResponse {
    pub tenant_id: i64,
    pub admin_user_id: String,
}

/// 平台管理员租户（团队）列表查询参数（`GET /iam/tenants`）。
#[derive(Debug, Deserialize, IntoParams, ToSchema)]
pub struct TenantQuery {
    /// 按 slug / display_name 模糊匹配
    pub keyword: Option<String>,
    /// 按状态过滤（如 active）
    pub status: Option<String>,
    #[serde(default = "default_page")]
    pub page: u32,
    #[serde(default = "default_size")]
    pub size: u32,
}

#[derive(Debug, Serialize, ToSchema, FromRow)]
pub struct TenantResponse {
    pub id: i64,
    pub slug: String,
    pub display_name: String,
    pub status: String,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct TenantListResponse {
    pub items: Vec<TenantResponse>,
    pub total: u64,
    pub page: u32,
    pub size: u32,
}

fn default_page() -> u32 {
    1
}

fn default_size() -> u32 {
    20
}

fn validate_slug(s: &str) -> Result<(), ValidationError> {
    if s.len() < 2 || s.len() > 64 {
        return Err(ValidationError::new("slug_len"));
    }
    let first = s.chars().next().unwrap();
    let last = s.chars().last().unwrap();
    if !(first.is_ascii_lowercase() || first.is_ascii_digit())
        || !(last.is_ascii_lowercase() || last.is_ascii_digit())
    {
        return Err(ValidationError::new("slug_edge"));
    }
    if !s
        .chars()
        .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
    {
        return Err(ValidationError::new("slug_char"));
    }
    Ok(())
}
