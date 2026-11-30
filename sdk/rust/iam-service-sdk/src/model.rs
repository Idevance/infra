use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize)]
pub struct LoginRequest {
    pub username: String,
    pub password: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tenant_slug: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct LoginResponse {
    pub access_token: String,
    pub refresh_token: String,
    pub token_type: String,
    pub expires_in: i64,
    pub user: UserInfo,
}

#[derive(Debug, Clone, Serialize)]
pub struct RefreshRequest {
    pub refresh_token: String,
}

/// `POST /iam/auth/refresh` 的响应。服务端 refresh 与 login 同构（LoginResponse，
/// 含 user），见 services/iam-service/src/routes/auth.rs。
#[derive(Debug, Clone, Deserialize)]
pub struct RefreshResponse {
    pub access_token: String,
    pub refresh_token: String,
    pub token_type: String,
    pub expires_in: i64,
    #[serde(default)]
    pub user: Option<UserInfo>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ChangePasswordRequest {
    pub old_password: String,
    pub new_password: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct UserInfo {
    pub id: String,
    pub username: String,
    pub nickname: String,
    pub roles: Vec<String>,
    pub permissions: Vec<String>,
    #[serde(default)]
    pub avatar: Option<String>,
    #[serde(default)]
    pub email: Option<String>,
    #[serde(default)]
    pub phone: Option<String>,
}

/// 服务端 `UserResponse`（services/iam-service/src/dto/user.rs）对齐。
/// 无 `dept_id` 字段（用户与部门的关联经 org-unit / membership 维护）。
#[derive(Debug, Clone, Deserialize)]
pub struct UserResponse {
    pub id: String,
    pub username: String,
    pub nickname: String,
    #[serde(default)]
    pub email: Option<String>,
    #[serde(default)]
    pub phone: Option<String>,
    #[serde(default)]
    pub avatar: Option<String>,
    #[serde(default)]
    pub status: Option<String>,
    #[serde(default)]
    pub email_verified: bool,
    #[serde(default)]
    pub phone_verified: bool,
    #[serde(default)]
    pub last_login_at: Option<DateTime<Utc>>,
    #[serde(default)]
    pub last_login_ip: Option<String>,
    #[serde(default)]
    pub created_at: Option<DateTime<Utc>>,
    #[serde(default)]
    pub updated_at: Option<DateTime<Utc>>,
}

/// 服务端 `CreateUserRequest`（dto/user.rs）对齐：`password` 可省略
///（省略时创建无密码账号并发邀请邮件，除非 `send_invitation=false`）。
/// 服务端无 `tenant_slug` 字段（租户由认证上下文决定）。
#[derive(Debug, Clone, Default, Serialize)]
pub struct CreateUserRequest {
    pub username: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub password: Option<String>,
    pub nickname: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub email: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub phone: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub avatar: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub role_ids: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub send_invitation: Option<bool>,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct UpdateUserRequest {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub nickname: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub email: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub phone: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub avatar: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub struct ListUsersQuery {
    pub keyword: Option<String>,
    /// 服务端参数名是 `org_unit_id`（UserQuery，dto/user.rs）；此前 SDK 误用
    /// `dept_id`，服务端会忽略未知参数导致过滤静默失效。
    pub org_unit_id: Option<String>,
    pub status: Option<String>,
    pub page: Option<u32>,
    pub size: Option<u32>,
}

impl ListUsersQuery {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn keyword(mut self, v: impl Into<String>) -> Self {
        self.keyword = Some(v.into());
        self
    }
    pub fn org_unit_id(mut self, v: impl Into<String>) -> Self {
        self.org_unit_id = Some(v.into());
        self
    }
    pub fn status(mut self, v: impl Into<String>) -> Self {
        self.status = Some(v.into());
        self
    }
    pub fn page(mut self, v: u32) -> Self {
        self.page = Some(v);
        self
    }
    pub fn size(mut self, v: u32) -> Self {
        self.size = Some(v);
        self
    }
    pub(crate) fn to_query_string(&self) -> String {
        let mut out = String::new();
        if let Some(v) = &self.keyword {
            out.push_str(&format!("keyword={}&", url_encode(v)));
        }
        if let Some(v) = &self.org_unit_id {
            out.push_str(&format!("org_unit_id={}&", url_encode(v)));
        }
        if let Some(v) = &self.status {
            out.push_str(&format!("status={}&", url_encode(v)));
        }
        if let Some(v) = self.page {
            out.push_str(&format!("page={}&", v));
        }
        // Server UserQuery.page/size are required. Match the service defaults used
        // by the public API and always emit both parameters, even for Query::new().
        out.push_str(&format!(
            "page={}&size={}",
            self.page.unwrap_or(1),
            self.size.unwrap_or(20)
        ));
        out
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct UserListResponse {
    pub items: Vec<UserResponse>,
    pub total: i64,
    pub page: u32,
    pub size: u32,
}

/// 服务端 `RoleResponse`（dto/role.rs）对齐：响应中 `data_scope` 是
/// String（"0".."3"），请求侧才是 i32。
#[derive(Debug, Clone, Deserialize)]
pub struct RoleResponse {
    pub id: String,
    pub name: String,
    pub code: String,
    pub data_scope: String,
    pub status: String,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub created_at: Option<DateTime<Utc>>,
    #[serde(default)]
    pub updated_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, Serialize)]
pub struct CreateRoleRequest {
    pub name: String,
    pub code: String,
    pub data_scope: i32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct UpdateRoleRequest {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub data_scope: Option<i32>,
}

#[derive(Debug, Clone, Default)]
pub struct ListRolesQuery {
    pub keyword: Option<String>,
    pub status: Option<String>,
    pub page: Option<u32>,
    pub size: Option<u32>,
}

impl ListRolesQuery {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn keyword(mut self, v: impl Into<String>) -> Self {
        self.keyword = Some(v.into());
        self
    }
    pub fn status(mut self, v: impl Into<String>) -> Self {
        self.status = Some(v.into());
        self
    }
    pub fn page(mut self, v: u32) -> Self {
        self.page = Some(v);
        self
    }
    pub fn size(mut self, v: u32) -> Self {
        self.size = Some(v);
        self
    }
    pub(crate) fn to_query_string(&self) -> String {
        let mut out = String::new();
        if let Some(v) = &self.keyword {
            out.push_str(&format!("keyword={}&", url_encode(v)));
        }
        if let Some(v) = &self.status {
            out.push_str(&format!("status={}&", url_encode(v)));
        }
        if let Some(v) = self.page {
            out.push_str(&format!("page={}&", v));
        }
        if let Some(v) = self.size {
            out.push_str(&format!("size={}&", v));
        }
        out
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct RoleListResponse {
    pub items: Vec<RoleResponse>,
    pub total: i64,
    pub page: u32,
    pub size: u32,
}

/// 服务端 `PermissionResponse`（dto/permission.rs）对齐：响应中 `category`
/// 是 String（"0".."2"），请求侧才是 i32。
#[derive(Debug, Clone, Deserialize)]
pub struct PermissionResponse {
    pub id: String,
    pub code: String,
    pub name: String,
    pub category: String,
    pub sort_order: i32,
    pub status: String,
    #[serde(default)]
    pub action: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub resource: Option<String>,
    #[serde(default)]
    pub created_at: Option<DateTime<Utc>>,
    #[serde(default)]
    pub updated_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct PermissionListResponse {
    pub items: Vec<PermissionResponse>,
    pub total: i64,
    pub page: u32,
    pub size: u32,
}

/// `GET /iam/permissions` 的查询参数。服务端 `PermissionQuery` 的
/// `page`/`size` 无 default —— **必填**，缺省会被 axum 拒绝为 400。
#[derive(Debug, Clone, Default)]
pub struct ListPermissionsQuery {
    pub keyword: Option<String>,
    pub category: Option<i32>,
    pub page: Option<u32>,
    pub size: Option<u32>,
}

impl ListPermissionsQuery {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn keyword(mut self, v: impl Into<String>) -> Self {
        self.keyword = Some(v.into());
        self
    }
    pub fn category(mut self, v: i32) -> Self {
        self.category = Some(v);
        self
    }
    pub fn page(mut self, v: u32) -> Self {
        self.page = Some(v);
        self
    }
    pub fn size(mut self, v: u32) -> Self {
        self.size = Some(v);
        self
    }
    pub(crate) fn to_query_string(&self) -> String {
        let mut out = String::new();
        if let Some(v) = &self.keyword {
            out.push_str(&format!("keyword={}&", url_encode(v)));
        }
        if let Some(v) = self.category {
            out.push_str(&format!("category={}&", v));
        }
        if let Some(v) = self.page {
            out.push_str(&format!("page={}&", v));
        }
        if let Some(v) = self.size {
            out.push_str(&format!("size={}&", v));
        }
        out
    }
}

fn url_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char)
            }
            _ => out.push_str(&format!("%{:02X}", b)),
        }
    }
    out
}


#[cfg(test)]
mod pagination_query_tests {
    use super::{ListPermissionsQuery, ListRolesQuery, ListUsersQuery};

    #[test]
    fn list_users_query_always_emits_required_pagination() {
        assert_eq!(
            ListUsersQuery::new().to_query_string(),
            "page=1&size=20"
        );
        assert_eq!(
            ListUsersQuery::new().page(3).size(50).to_query_string(),
            "page=3&size=50"
        );
    }

    #[test]
    fn list_roles_query_always_emits_required_pagination() {
        assert_eq!(
            ListRolesQuery::new().to_query_string(),
            "page=1&size=20"
        );
        assert_eq!(
            ListRolesQuery::new().page(2).size(25).to_query_string(),
            "page=2&size=25"
        );
    }

    #[test]
    fn list_permissions_query_always_emits_required_pagination() {
        assert_eq!(
            ListPermissionsQuery::new().to_query_string(),
            "page=1&size=20"
        );
        assert_eq!(
            ListPermissionsQuery::new().page(4).size(40).to_query_string(),
            "page=4&size=40"
        );
    }
}
