use std::sync::Arc;

use idevance_http_client::client::IdevanceWebClient;
use idevance_http_client::SdkError;

use crate::model::{
    LoginLogQuery, OperationLogQuery, PagedLoginLogs, PagedOperationLogs, RetentionPolicy,
};

type BearerSupplier = Arc<dyn Fn() -> Option<String> + Send + Sync>;

pub struct AuditClient {
    base_url: String,
    bearer: BearerSupplier,
    http: IdevanceWebClient,
}

impl AuditClient {
    pub fn new<F>(base_url: impl Into<String>, bearer_supplier: F) -> Self
    where
        F: Fn() -> Option<String> + Send + Sync + 'static,
    {
        let url = base_url.into();
        let base_url = url.trim_end_matches('/').to_string();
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

    pub async fn query_login_logs(&self, q: &LoginLogQuery) -> Result<PagedLoginLogs, SdkError> {
        let url = format!("{}/v1/audit/login?{}", self.base_url, q.to_query_string());
        let resp = self.http.get(&url, (self.bearer)().as_deref()).await?;
        ensure_success(&resp, "audit query_login_logs")?;
        serde_json::from_str(&resp.body)
            .map_err(|e| SdkError::Network(format!("decode PagedLoginLogs: {}", e)))
    }

    pub async fn query_operation_logs(
        &self,
        q: &OperationLogQuery,
    ) -> Result<PagedOperationLogs, SdkError> {
        let url = format!(
            "{}/v1/audit/operation?{}",
            self.base_url,
            q.to_query_string()
        );
        let resp = self.http.get(&url, (self.bearer)().as_deref()).await?;
        ensure_success(&resp, "audit query_operation_logs")?;
        serde_json::from_str(&resp.body)
            .map_err(|e| SdkError::Network(format!("decode PagedOperationLogs: {}", e)))
    }

    pub async fn trigger_cleanup(&self) -> Result<serde_json::Value, SdkError> {
        let url = format!("{}/v1/audit/retention/cleanup", self.base_url);
        let resp = self
            .http
            .post(&url, "{}", (self.bearer)().as_deref())
            .await?;
        ensure_success(&resp, "audit trigger_cleanup")?;
        if resp.body.is_empty() {
            return Ok(serde_json::json!({}));
        }
        serde_json::from_str(&resp.body)
            .map_err(|e| SdkError::Network(format!("decode cleanup response: {}", e)))
    }

    pub async fn get_retention_policy(&self) -> Result<RetentionPolicy, SdkError> {
        let url = format!("{}/v1/audit/retention/policy", self.base_url);
        let resp = self.http.get(&url, (self.bearer)().as_deref()).await?;
        ensure_success(&resp, "audit get_retention_policy")?;
        serde_json::from_str(&resp.body)
            .map_err(|e| SdkError::Network(format!("decode RetentionPolicy: {}", e)))
    }

    /// 服务端只挂 `PUT /v1/audit/retention/policy`（routes/retention.rs，无 POST 分支）。
    /// body 为全字段 `RetentionPolicy`（非 patch 语义）。
    pub async fn update_retention_policy(
        &self,
        policy: &RetentionPolicy,
    ) -> Result<RetentionPolicy, SdkError> {
        let url = format!("{}/v1/audit/retention/policy", self.base_url);
        let body = serde_json::to_string(policy)
            .map_err(|e| SdkError::Network(format!("serialize RetentionPolicy: {}", e)))?;
        let resp = self
            .http
            .put(&url, &body, (self.bearer)().as_deref())
            .await?;
        ensure_success(&resp, "audit update_retention_policy")?;
        serde_json::from_str(&resp.body)
            .map_err(|e| SdkError::Network(format!("decode RetentionPolicy: {}", e)))
    }
}

fn ensure_success(
    resp: &idevance_http_client::transport::HttpResponse,
    op: &str,
) -> Result<(), SdkError> {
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
