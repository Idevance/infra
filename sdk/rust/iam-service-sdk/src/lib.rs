//! `iam-service-sdk` — typed Rust client for the IdevanceCoder `iam-service`.
//!
//! Endpoints follow the api-gateway public entry (`/v1/iam/...` prefix per
//! the gateway route table) and `services/iam-service/openapi.yaml` shapes.
//! Two construction modes:
//!
//! - `IamClient::login(base_url, user, pwd)` / `IamClient::login_with_tenant(...)` —
//!   password login; the client holds a dynamic bearer token that updates
//!   automatically when `refresh(...)` succeeds.
//! - `IamClient::new(base_url, bearer_supplier)` — caller owns the bearer supplier.
//!
//! ```no_run
//! use idevance_iam_sdk::IamClient;
//!
//! let _f = async {
//!     let (_client, login) = IamClient::login(
//!         "https://gw.kudi.repos",
//!         "alice",
//!         "secret",
//!     ).await?;
//!     println!("logged in as {} ({})", login.user.username, login.user.id);
//!     Ok::<(), idevance_http_client::SdkError>(())
//! };
//! ```

pub mod client;
pub mod model;

pub use crate::client::IamClient;
pub use crate::model::{
    ChangePasswordRequest, CreateRoleRequest, CreateUserRequest, ListPermissionsQuery,
    ListRolesQuery, ListUsersQuery, LoginRequest, LoginResponse, PermissionListResponse,
    PermissionResponse, RefreshRequest, RefreshResponse, RoleListResponse, RoleResponse,
    UpdateRoleRequest, UpdateUserRequest, UserInfo, UserListResponse, UserResponse,
};
pub use idevance_http_client::SdkError;
