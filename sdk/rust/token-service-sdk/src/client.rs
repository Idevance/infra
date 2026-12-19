use std::sync::Arc;

use idevance_http_client::client::IdevanceWebClient;
use idevance_http_client::{transport::HttpResponse, SdkError};

use crate::model::url_encode;
use crate::model::{
    AccessRequest, AccessResponse, ApiKeyCreated, CreateApiKeyRequest,
    CreateServiceJwtGrantRequest, ListApiKeysQuery, ListApiKeysResponse, ListServiceJwtGrantsQuery,
    ListServiceJwtGrantsResponse, RefreshRequest, RefreshResponse, RevokeRequest, RevokeResponse,
    ServiceJwtGrant, ServiceJwtRequest, ServiceJwtResponse, SetServiceJwtGrantStatusRequest,
};

/// path segment 编码：与 query value 同一机制（[`url_encode`]，percent-encode
/// 除 unreserved 外全部字节）。`/ ? # & %` 等结构字符被转义为 `%2F %3F %23
/// %26 %25`，无法把恶意 owner/audience 拆成多段路径或注入 query（R1-03）。
fn path_segment(s: &str) -> String {
    url_encode(s)
}

type BearerSupplier = Arc<dyn Fn() -> Option<String> + Send + Sync>;

pub struct TokenClient {
    base_url: String,
    bearer: BearerSupplier,
    http: IdevanceWebClient,
}

impl TokenClient {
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

    pub async fn access(&self, req: &AccessRequest) -> Result<AccessResponse, SdkError> {
        let url = format!("{}/tokens/access", self.base_url);
        let body = serde_json::to_string(req)
            .map_err(|e| SdkError::Network(format!("serialize AccessRequest: {}", e)))?;
        let resp = self
            .http
            .post(&url, &body, (self.bearer)().as_deref())
            .await?;
        ensure_success(&resp, "token access")?;
        serde_json::from_str(&resp.body)
            .map_err(|e| SdkError::Network(format!("decode AccessResponse: {}", e)))
    }

    pub async fn refresh(&self, req: &RefreshRequest) -> Result<RefreshResponse, SdkError> {
        let url = format!("{}/tokens/refresh", self.base_url);
        let body = serde_json::to_string(req)
            .map_err(|e| SdkError::Network(format!("serialize RefreshRequest: {}", e)))?;
        let resp = self
            .http
            .post(&url, &body, (self.bearer)().as_deref())
            .await?;
        ensure_success(&resp, "token refresh")?;
        serde_json::from_str(&resp.body)
            .map_err(|e| SdkError::Network(format!("decode RefreshResponse: {}", e)))
    }

    pub async fn revoke(&self, req: &RevokeRequest) -> Result<RevokeResponse, SdkError> {
        let url = format!("{}/tokens/revoke", self.base_url);
        let body = serde_json::to_string(req)
            .map_err(|e| SdkError::Network(format!("serialize RevokeRequest: {}", e)))?;
        let resp = self
            .http
            .post(&url, &body, (self.bearer)().as_deref())
            .await?;
        ensure_success(&resp, "token revoke")?;
        serde_json::from_str(&resp.body)
            .map_err(|e| SdkError::Network(format!("decode RevokeResponse: {}", e)))
    }

    /// Mint a short-lived service-to-service JWT (`POST /tokens/service-jwt`)
    /// authenticated by the caller's service bootstrap token.
    pub async fn mint_service_jwt(
        &self,
        bootstrap_token: &str,
        req: &ServiceJwtRequest,
    ) -> Result<ServiceJwtResponse, SdkError> {
        let url = format!("{}/tokens/service-jwt", self.base_url);
        let body = serde_json::to_string(req)
            .map_err(|e| SdkError::Network(format!("serialize ServiceJwtRequest: {}", e)))?;
        let resp = self.http.post(&url, &body, Some(bootstrap_token)).await?;
        ensure_success(&resp, "token mint_service_jwt")?;
        serde_json::from_str(&resp.body)
            .map_err(|e| SdkError::Network(format!("decode ServiceJwtResponse: {}", e)))
    }

    pub async fn list_api_keys(
        &self,
        q: &ListApiKeysQuery,
    ) -> Result<ListApiKeysResponse, SdkError> {
        let url = format!("{}/api-keys?{}", self.base_url, q.to_query_string());
        let resp = self.http.get(&url, (self.bearer)().as_deref()).await?;
        ensure_success(&resp, "token list_api_keys")?;
        serde_json::from_str(&resp.body)
            .map_err(|e| SdkError::Network(format!("decode ListApiKeysResponse: {}", e)))
    }

    pub async fn create_api_key(
        &self,
        req: &CreateApiKeyRequest,
    ) -> Result<ApiKeyCreated, SdkError> {
        let url = format!("{}/api-keys", self.base_url);
        let body = serde_json::to_string(req)
            .map_err(|e| SdkError::Network(format!("serialize CreateApiKeyRequest: {}", e)))?;
        let resp = self
            .http
            .post(&url, &body, (self.bearer)().as_deref())
            .await?;
        ensure_success(&resp, "token create_api_key")?;
        serde_json::from_str(&resp.body)
            .map_err(|e| SdkError::Network(format!("decode ApiKeyCreated: {}", e)))
    }

    // ── Service JWT audience grants（管理面，service-jwt aud=token-service）──

    /// 分页查询 owner → audience 授权关系。
    pub async fn list_service_jwt_grants(
        &self,
        q: &ListServiceJwtGrantsQuery,
    ) -> Result<ListServiceJwtGrantsResponse, SdkError> {
        let url = format!(
            "{}/admin/service-jwt-grants?{}",
            self.base_url,
            q.to_query_string()
        );
        let resp = self.http.get(&url, (self.bearer)().as_deref()).await?;
        ensure_success(&resp, "token list_service_jwt_grants")?;
        serde_json::from_str(&resp.body)
            .map_err(|e| SdkError::Network(format!("decode ListServiceJwtGrantsResponse: {}", e)))
    }

    /// 查单条授权（不存在 → `SdkError::Validation`，见 [`ensure_success`] 映射）。
    pub async fn get_service_jwt_grant(
        &self,
        owner: &str,
        audience: &str,
    ) -> Result<ServiceJwtGrant, SdkError> {
        let url = format!(
            "{}/admin/service-jwt-grants/{}/{}",
            self.base_url,
            path_segment(owner),
            path_segment(audience)
        );
        let resp = self.http.get(&url, (self.bearer)().as_deref()).await?;
        ensure_success(&resp, "token get_service_jwt_grant")?;
        serde_json::from_str(&resp.body)
            .map_err(|e| SdkError::Network(format!("decode ServiceJwtGrant: {}", e)))
    }

    /// 创建授权。重复 → HTTP 409（见 [`ensure_success`] 的状态码映射）。
    pub async fn create_service_jwt_grant(
        &self,
        req: &CreateServiceJwtGrantRequest,
    ) -> Result<ServiceJwtGrant, SdkError> {
        let url = format!("{}/admin/service-jwt-grants", self.base_url);
        let body = serde_json::to_string(req).map_err(|e| {
            SdkError::Network(format!("serialize CreateServiceJwtGrantRequest: {}", e))
        })?;
        let resp = self
            .http
            .post(&url, &body, (self.bearer)().as_deref())
            .await?;
        ensure_success(&resp, "token create_service_jwt_grant")?;
        serde_json::from_str(&resp.body)
            .map_err(|e| SdkError::Network(format!("decode ServiceJwtGrant: {}", e)))
    }

    /// 启用 / 禁用授权（`status`: `active` | `disabled`；system_managed 行 → 409）。
    pub async fn set_service_jwt_grant_status(
        &self,
        owner: &str,
        audience: &str,
        req: &SetServiceJwtGrantStatusRequest,
    ) -> Result<ServiceJwtGrant, SdkError> {
        let url = format!(
            "{}/admin/service-jwt-grants/{}/{}/status",
            self.base_url,
            path_segment(owner),
            path_segment(audience)
        );
        let body = serde_json::to_string(req).map_err(|e| {
            SdkError::Network(format!("serialize SetServiceJwtGrantStatusRequest: {}", e))
        })?;
        let resp = self
            .http
            .put(&url, &body, (self.bearer)().as_deref())
            .await?;
        ensure_success(&resp, "token set_service_jwt_grant_status")?;
        serde_json::from_str(&resp.body)
            .map_err(|e| SdkError::Network(format!("decode ServiceJwtGrant: {}", e)))
    }

    /// 删除授权（不存在/已删 → 404；system_managed 行 → 409）。
    pub async fn delete_service_jwt_grant(
        &self,
        owner: &str,
        audience: &str,
    ) -> Result<(), SdkError> {
        let url = format!(
            "{}/admin/service-jwt-grants/{}/{}",
            self.base_url,
            path_segment(owner),
            path_segment(audience)
        );
        let resp = self.http.delete(&url, (self.bearer)().as_deref()).await?;
        ensure_success(&resp, "token delete_service_jwt_grant")
    }
}

fn ensure_success(resp: &HttpResponse, op: &str) -> Result<(), SdkError> {
    if (200..300).contains(&resp.status) {
        return Ok(());
    }
    // Single shared classifier from idevance_http_client — the status-to-variant
    // mapping must not be duplicated (or drifted) per service SDK. 404/409
    // now surface as NotFound/Conflict (platform-wide mapping), not
    // Validation; the original status stays available via message/details
    // for callers that need to distinguish the exact cause.
    Err(idevance_http_client::classify_status_error(
        resp.status,
        &resp.body,
        op,
    ))
}
