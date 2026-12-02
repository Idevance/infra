use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

/// 公告接收范围类型（与服务端 OpenAPI `ScopeType` 对应，小写序列化）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ScopeType {
    User,
    Role,
    Dept,
}

/// 公告接收范围（与服务端 OpenAPI `ScopeInput` 对应）。
#[derive(Debug, Clone, Serialize)]
pub struct ScopeInput {
    pub scope_type: ScopeType,
    pub scope_id: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct CreateAnnouncement {
    pub title: String,
    pub body: String,
    pub publish_at: DateTime<Utc>,
    pub expire_at: Option<DateTime<Utc>>,
    pub pinned: bool,
    pub popover: bool,
    pub recipients: Vec<ScopeInput>,
}

/// 服务端公告详情（`GET /v1/notification/announcements/{id}` 与列表项同构）。
/// `expire_at` / `read` 为服务端真实响应字段，缺省容错旧服务端。
#[derive(Debug, Clone, Deserialize)]
pub struct Announcement {
    pub id: i64,
    pub title: String,
    pub body: String,
    pub publish_at: DateTime<Utc>,
    #[serde(default)]
    pub expire_at: Option<DateTime<Utc>>,
    pub pinned: bool,
    pub popover: bool,
    pub status: String,
    pub created_by: String,
    pub created_at: DateTime<Utc>,
    /// 当前用户是否已读（服务端 list/detail 均返回）。
    #[serde(default)]
    pub read: bool,
}

/// `POST /v1/notification/announcements` 的真实响应：服务端仅返回新公告 id
/// （201 + `{"id": <i64>}`），不是完整 Announcement。
#[derive(Debug, Clone, Deserialize)]
pub struct CreateAnnouncementResponse {
    pub id: i64,
}

/// `POST /v1/notification/announcements/{id}/publish` 的真实响应
/// （rest.rs：`{"id","status","user_count"}`，不是完整 Announcement）。
#[derive(Debug, Clone, Deserialize)]
pub struct PublishResult {
    pub id: i64,
    pub status: String,
    pub user_count: u64,
}

/// `POST /v1/notification/announcements/{id}/revoke` 的真实响应
/// （`{"id","status"}`；受影响 0 行时服务端 404）。
#[derive(Debug, Clone, Deserialize)]
pub struct RevokeResult {
    pub id: i64,
    pub status: String,
}

/// `GET /v1/notification/unread-count` 的真实响应：`{"count": <i64>}`。
#[derive(Debug, Clone, Deserialize)]
pub struct UnreadCountResponse {
    pub count: i64,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct ListAnnouncementsQuery {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub active: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pinned: Option<bool>,
    /// 页码，1 起（与平台分页语义一致）。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub page: Option<u32>,
    /// 每页条数，服务端默认 20、上限 100。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub size: Option<u32>,
}

impl ListAnnouncementsQuery {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn active(mut self, v: bool) -> Self {
        self.active = Some(v);
        self
    }
    pub fn pinned(mut self, v: bool) -> Self {
        self.pinned = Some(v);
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
        if let Some(v) = self.active {
            out.push_str(&format!("active={}&", v));
        }
        if let Some(v) = self.pinned {
            out.push_str(&format!("pinned={}&", v));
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

/// `GET /v1/notification/announcements` 的分页信封（页码 1 起，
/// `total` 为过滤条件命中的总记录数）。
#[derive(Debug, Clone, Deserialize)]
pub struct PagedAnnouncements {
    pub items: Vec<Announcement>,
    pub total: i64,
    pub page: u32,
    pub size: u32,
}

/// `POST /v1/notification/announcements/read-all` 响应体。
#[derive(Debug, Clone, Deserialize)]
pub struct MarkAllReadResponse {
    pub ok: bool,
    pub changed: u64,
}
