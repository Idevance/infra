use std::sync::{Arc, RwLock};

use idevance_http_client::client::IdevanceWebClient;
use idevance_http_client::{transport::HttpResponse, SdkError};

use crate::model::{
    ChangePasswordRequest, CreateRoleRequest, CreateUserRequest, ListPermissionsQuery,
    ListRolesQuery, ListUsersQuery, LoginRequest, LoginResponse, PermissionListResponse,
    RefreshRequest, RefreshResponse, RoleListResponse, RoleResponse, UpdateRoleRequest,
    UpdateUserRequest, UserListResponse, UserResponse,
};

type BearerSupplier = Arc<dyn Fn() -> Option<String> + Send + Sync>;

pub struct IamClient {
    base_url: String,
    bearer: BearerSupplier,
    /// Optional mutable bearer slot owned by clients constructed via `login`/`login_with_tenant`.
    /// Updated automatically when `refresh()` succeeds so subsequent calls use the rotated JWT.
    managed_bearer: Option<Arc<RwLock<Option<String>>>>,
    http: IdevanceWebClient,
}

impl IamClient {
    pub async fn login(
        base_url: impl Into<String>,
        username: impl Into<String>,
        password: impl Into<String>,
    ) -> Result<(Self, LoginResponse), SdkError> {
        Self::login_with_tenant(base_url, username, password, None).await
    }

    pub async fn login_with_tenant(
        base_url: impl Into<String>,
        username: impl Into<String>,
        password: impl Into<String>,
        tenant_slug: Option<String>,
    ) -> Result<(Self, LoginResponse), SdkError> {
        let base_url = base_url.into().trim_end_matches('/').to_string();
        let http = IdevanceWebClient::builder()
            .build()
            .expect("idevance-http-client: reqwest build");
        let req = LoginRequest {
            username: username.into(),
            password: password.into(),
            tenant_slug,
        };
        let url = format!("{}/v1/iam/auth/login", base_url);
        let resp = http
            .post(&url, &serde_json::to_string(&req).unwrap(), None)
            .await?;
        ensure_success(&resp, "iam login")?;
        let login: LoginResponse = serde_json::from_str(&resp.body)
            .map_err(|e| SdkError::Network(format!("decode LoginResponse: {}", e)))?;
        let slot = Arc::new(RwLock::new(Some(login.access_token.clone())));
        let slot_reader = slot.clone();
        let client = Self {
            base_url,
            bearer: Arc::new(move || slot_reader.read().ok().and_then(|g| g.clone())),
            managed_bearer: Some(slot),
            http,
        };
        Ok((client, login))
    }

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
            managed_bearer: None,
            http,
        }
    }

    pub fn base_url(&self) -> &str {
        &self.base_url
    }

    pub async fn logout(&self) -> Result<(), SdkError> {
        let url = format!("{}/v1/iam/auth/logout", self.base_url);
        let resp = self
            .http
            .post(&url, "{}", (self.bearer)().as_deref())
            .await?;
        // Deliberate deviation from the shared status classifier: for logout,
        // 401/403 mean "the session this logout targets is already gone (or
        // was never valid)", which is the desired end state — so the call is
        // treated as idempotent success instead of surfacing SdkError::Auth.
        // Only this method short-circuits; every other IAM call goes through
        // ensure_success → idevance_http_client::classify_status_error unchanged.
        // Contract test: `logout_treats_401_403_as_idempotent_success`.
        if resp.status == 401 || resp.status == 403 {
            return Ok(());
        }
        ensure_success(&resp, "iam logout")?;
        Ok(())
    }

    pub async fn refresh(&self, refresh_token: &str) -> Result<RefreshResponse, SdkError> {
        let url = format!("{}/v1/iam/auth/refresh", self.base_url);
        let req = RefreshRequest {
            refresh_token: refresh_token.to_string(),
        };
        let body = serde_json::to_string(&req)
            .map_err(|e| SdkError::Network(format!("serialize RefreshRequest: {}", e)))?;
        let resp = self
            .http
            .post(&url, &body, (self.bearer)().as_deref())
            .await?;
        ensure_success(&resp, "iam refresh")?;
        let refreshed: RefreshResponse = serde_json::from_str(&resp.body)
            .map_err(|e| SdkError::Network(format!("decode RefreshResponse: {}", e)))?;
        if let Some(ref slot) = self.managed_bearer {
            if let Ok(mut guard) = slot.write() {
                *guard = Some(refreshed.access_token.clone());
            }
        }
        Ok(refreshed)
    }

    pub async fn change_password(
        &self,
        old_password: &str,
        new_password: &str,
    ) -> Result<(), SdkError> {
        let url = format!("{}/v1/iam/auth/password", self.base_url);
        let req = ChangePasswordRequest {
            old_password: old_password.to_string(),
            new_password: new_password.to_string(),
        };
        let body = serde_json::to_string(&req)
            .map_err(|e| SdkError::Network(format!("serialize ChangePasswordRequest: {}", e)))?;
        let resp = self
            .http
            .post(&url, &body, (self.bearer)().as_deref())
            .await?;
        ensure_success(&resp, "iam change_password")?;
        Ok(())
    }

    pub async fn list_users(&self, q: &ListUsersQuery) -> Result<UserListResponse, SdkError> {
        let url = format!("{}/v1/iam/users?{}", self.base_url, q.to_query_string());
        let resp = self.http.get(&url, (self.bearer)().as_deref()).await?;
        ensure_success(&resp, "iam list_users")?;
        serde_json::from_str(&resp.body)
            .map_err(|e| SdkError::Network(format!("decode UserListResponse: {}", e)))
    }

    pub async fn get_user(&self, user_id: &str) -> Result<UserResponse, SdkError> {
        let url = format!(
            "{}/v1/iam/users/{}",
            self.base_url,
            url_encode_path(user_id)
        );
        let resp = self.http.get(&url, (self.bearer)().as_deref()).await?;
        ensure_success(&resp, "iam get_user")?;
        serde_json::from_str(&resp.body)
            .map_err(|e| SdkError::Network(format!("decode UserResponse: {}", e)))
    }

    pub async fn create_user(&self, req: &CreateUserRequest) -> Result<UserResponse, SdkError> {
        let url = format!("{}/v1/iam/users", self.base_url);
        let body = serde_json::to_string(req)
            .map_err(|e| SdkError::Network(format!("serialize CreateUserRequest: {}", e)))?;
        let resp = self
            .http
            .post(&url, &body, (self.bearer)().as_deref())
            .await?;
        ensure_success(&resp, "iam create_user")?;
        serde_json::from_str(&resp.body)
            .map_err(|e| SdkError::Network(format!("decode UserResponse: {}", e)))
    }

    /// 服务端只挂 `PUT /v1/iam/users/{user_id}`（routes/users.rs，无 POST 分支）。
    pub async fn update_user(
        &self,
        user_id: &str,
        req: &UpdateUserRequest,
    ) -> Result<UserResponse, SdkError> {
        let url = format!(
            "{}/v1/iam/users/{}",
            self.base_url,
            url_encode_path(user_id)
        );
        let body = serde_json::to_string(req)
            .map_err(|e| SdkError::Network(format!("serialize UpdateUserRequest: {}", e)))?;
        let resp = self
            .http
            .put(&url, &body, (self.bearer)().as_deref())
            .await?;
        ensure_success(&resp, "iam update_user")?;
        serde_json::from_str(&resp.body)
            .map_err(|e| SdkError::Network(format!("decode UserResponse: {}", e)))
    }

    pub async fn list_roles(&self, q: &ListRolesQuery) -> Result<RoleListResponse, SdkError> {
        let url = format!("{}/v1/iam/roles?{}", self.base_url, q.to_query_string());
        let resp = self.http.get(&url, (self.bearer)().as_deref()).await?;
        ensure_success(&resp, "iam list_roles")?;
        serde_json::from_str(&resp.body)
            .map_err(|e| SdkError::Network(format!("decode RoleListResponse: {}", e)))
    }

    pub async fn get_role(&self, role_id: &str) -> Result<RoleResponse, SdkError> {
        let url = format!(
            "{}/v1/iam/roles/{}",
            self.base_url,
            url_encode_path(role_id)
        );
        let resp = self.http.get(&url, (self.bearer)().as_deref()).await?;
        ensure_success(&resp, "iam get_role")?;
        serde_json::from_str(&resp.body)
            .map_err(|e| SdkError::Network(format!("decode RoleResponse: {}", e)))
    }

    pub async fn create_role(&self, req: &CreateRoleRequest) -> Result<RoleResponse, SdkError> {
        let url = format!("{}/v1/iam/roles", self.base_url);
        let body = serde_json::to_string(req)
            .map_err(|e| SdkError::Network(format!("serialize CreateRoleRequest: {}", e)))?;
        let resp = self
            .http
            .post(&url, &body, (self.bearer)().as_deref())
            .await?;
        ensure_success(&resp, "iam create_role")?;
        serde_json::from_str(&resp.body)
            .map_err(|e| SdkError::Network(format!("decode RoleResponse: {}", e)))
    }

    /// 服务端只挂 `PUT /v1/iam/roles/{role_id}`（routes/roles.rs，无 POST 分支）。
    pub async fn update_role(
        &self,
        role_id: &str,
        req: &UpdateRoleRequest,
    ) -> Result<RoleResponse, SdkError> {
        let url = format!(
            "{}/v1/iam/roles/{}",
            self.base_url,
            url_encode_path(role_id)
        );
        let body = serde_json::to_string(req)
            .map_err(|e| SdkError::Network(format!("serialize UpdateRoleRequest: {}", e)))?;
        let resp = self
            .http
            .put(&url, &body, (self.bearer)().as_deref())
            .await?;
        ensure_success(&resp, "iam update_role")?;
        serde_json::from_str(&resp.body)
            .map_err(|e| SdkError::Network(format!("decode RoleResponse: {}", e)))
    }

    /// 服务端 `PermissionQuery.page/size` 为必填参数（无 default），缺省会被
    /// axum 拒为 400 —— 必须通过 `q` 显式传分页。
    pub async fn list_permissions(
        &self,
        q: &ListPermissionsQuery,
    ) -> Result<PermissionListResponse, SdkError> {
        let url = format!(
            "{}/v1/iam/permissions?{}",
            self.base_url,
            q.to_query_string()
        );
        let resp = self.http.get(&url, (self.bearer)().as_deref()).await?;
        ensure_success(&resp, "iam list_permissions")?;
        serde_json::from_str(&resp.body)
            .map_err(|e| SdkError::Network(format!("decode PermissionListResponse: {}", e)))
    }

    // ── Org-Unit + BatchGetUsers / ListUsersByOrgAndRole methods
    //     were removed (commit feb15f2): those endpoints are service-internal
    //     (require service-jwt, not user bearer through gateway) and the SDK
    //     contract is public user-facing APIs only. See services/iam-service
    //     for internal callers — the OpenAPI public schema does not expose
    //     these routes.

    /// List users by role id with full user details (bearer_auth, not service-jwt).
    pub async fn list_users_by_role(
        &self,
        role_id: &str,
        page: u32,
        size: u32,
    ) -> Result<UserListResponse, SdkError> {
        let url = format!(
            "{}/v1/iam/roles/{}/users?page={}&size={}",
            self.base_url,
            url_encode_path(role_id),
            page,
            size
        );
        let resp = self.http.get(&url, (self.bearer)().as_deref()).await?;
        ensure_success(&resp, "iam list_users_by_role")?;
        serde_json::from_str(&resp.body)
            .map_err(|e| SdkError::Network(format!("decode UserListResponse: {}", e)))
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

fn url_encode_path(s: &str) -> String {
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
