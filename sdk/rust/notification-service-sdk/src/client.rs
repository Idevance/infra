use std::sync::Arc;

use idevance_http_client::client::IdevanceWebClient;
use idevance_http_client::{transport::HttpResponse, SdkError};

use crate::model::{
    Announcement, CreateAnnouncement, CreateAnnouncementResponse, ListAnnouncementsQuery,
    MarkAllReadResponse, PagedAnnouncements, PublishResult, RevokeResult, UnreadCountResponse,
};

type BearerSupplier = Arc<dyn Fn() -> Option<String> + Send + Sync>;

pub struct NotificationClient {
    base_url: String,
    bearer: BearerSupplier,
    http: IdevanceWebClient,
}

impl NotificationClient {
    pub fn new<F>(base_url: impl Into<String>, bearer_supplier: F) -> Self
    where
        F: Fn() -> Option<String> + Send + Sync + 'static,
    {
        let base_url = base_url.into().trim_end_matches('/').to_string();
        let http = IdevanceWebClient::builder()
            .build()
            .expect("idevance-http-client: reqwest build");
        Self {
            base_url,
            bearer: Arc::new(bearer_supplier),
            http,
        }
    }

    pub fn base_url(&self) -> &str {
        &self.base_url
    }

    pub async fn list_announcements(
        &self,
        q: &ListAnnouncementsQuery,
    ) -> Result<PagedAnnouncements, SdkError> {
        let url = format!(
            "{}/v1/notification/announcements?{}",
            self.base_url,
            q.to_query_string()
        );
        let resp = self.http.get(&url, (self.bearer)().as_deref()).await?;
        ensure_success(&resp, "notification list_announcements")?;
        serde_json::from_str(&resp.body)
            .map_err(|e| SdkError::Network(format!("decode PagedAnnouncements: {}", e)))
    }

    pub async fn get_announcement(&self, id: i64) -> Result<Announcement, SdkError> {
        let url = format!("{}/v1/notification/announcements/{}", self.base_url, id);
        let resp = self.http.get(&url, (self.bearer)().as_deref()).await?;
        ensure_success(&resp, "notification get_announcement")?;
        serde_json::from_str(&resp.body)
            .map_err(|e| SdkError::Network(format!("decode Announcement: {}", e)))
    }

    /// 创建公告。服务端真实响应是 201 + `{"id": <i64>}`（不是完整 Announcement）。
    pub async fn create_announcement(
        &self,
        req: &CreateAnnouncement,
    ) -> Result<CreateAnnouncementResponse, SdkError> {
        let url = format!("{}/v1/notification/announcements", self.base_url);
        let body = serde_json::to_string(req)
            .map_err(|e| SdkError::Network(format!("serialize CreateAnnouncement: {}", e)))?;
        let resp = self
            .http
            .post(&url, &body, (self.bearer)().as_deref())
            .await?;
        ensure_success(&resp, "notification create_announcement")?;
        serde_json::from_str(&resp.body)
            .map_err(|e| SdkError::Network(format!("decode CreateAnnouncementResponse: {}", e)))
    }

    /// 发布公告。服务端 200 返回 `{"id","status","user_count"}`（rest.rs，
    /// 不是完整 Announcement）。
    pub async fn publish(&self, id: i64) -> Result<PublishResult, SdkError> {
        let url = format!(
            "{}/v1/notification/announcements/{}/publish",
            self.base_url, id
        );
        let resp = self
            .http
            .post(&url, "{}", (self.bearer)().as_deref())
            .await?;
        ensure_success(&resp, "notification publish")?;
        serde_json::from_str(&resp.body)
            .map_err(|e| SdkError::Network(format!("decode PublishResult: {}", e)))
    }

    /// 撤销公告。服务端 200 返回 `{"id","status"}`；受影响 0 行时 404。
    pub async fn revoke(&self, id: i64) -> Result<RevokeResult, SdkError> {
        let url = format!(
            "{}/v1/notification/announcements/{}/revoke",
            self.base_url, id
        );
        let resp = self
            .http
            .post(&url, "{}", (self.bearer)().as_deref())
            .await?;
        ensure_success(&resp, "notification revoke")?;
        serde_json::from_str(&resp.body)
            .map_err(|e| SdkError::Network(format!("decode RevokeResult: {}", e)))
    }

    /// 未读数。服务端 200 返回 `{"count": <i64>}`。
    pub async fn unread_count(&self) -> Result<UnreadCountResponse, SdkError> {
        let url = format!("{}/v1/notification/unread-count", self.base_url);
        let resp = self.http.get(&url, (self.bearer)().as_deref()).await?;
        ensure_success(&resp, "notification unread_count")?;
        serde_json::from_str(&resp.body)
            .map_err(|e| SdkError::Network(format!("decode UnreadCountResponse: {}", e)))
    }

    /// 标记单条公告已读（`POST /v1/notification/announcements/{id}/read`）。
    pub async fn mark_read(&self, id: i64) -> Result<(), SdkError> {
        let url = format!(
            "{}/v1/notification/announcements/{}/read",
            self.base_url, id
        );
        let resp = self
            .http
            .post(&url, "{}", (self.bearer)().as_deref())
            .await?;
        ensure_success(&resp, "notification mark_read")
    }

    /// 标记当前租户内本人全部已投递公告为已读（`POST /v1/notification/announcements/read-all`）。
    pub async fn mark_all_read(&self) -> Result<MarkAllReadResponse, SdkError> {
        let url = format!("{}/v1/notification/announcements/read-all", self.base_url);
        let resp = self
            .http
            .post(&url, "{}", (self.bearer)().as_deref())
            .await?;
        ensure_success(&resp, "notification mark_all_read")?;
        serde_json::from_str(&resp.body)
            .map_err(|e| SdkError::Network(format!("decode MarkAllReadResponse: {}", e)))
    }
}

fn ensure_success(resp: &HttpResponse, op: &str) -> Result<(), SdkError> {
    if (200..300).contains(&resp.status) {
        return Ok(());
    }
    // Single shared classifier from idevance_http_client — the status-to-variant
    // mapping must not be duplicated (or drifted) per service SDK.
    Err(idevance_http_client::classify_status_error(
        resp.status,
        &resp.body,
        op,
    ))
}
