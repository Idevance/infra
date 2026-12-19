use crate::{
    authz::{require_permission, require_permission_str},
    dto::{
        AssignPermissionsRequest, AssignUserRolesRequest, AssignUserRolesResponse,
        CreateRoleRequest, RoleListResponse, RoleQuery, RoleResponse, RoleUsersQuery,
        UpdateRoleRequest, UserListResponse,
    },
    error::IamError,
    service::{RoleService, UserService},
    state::AppState,
};
use axum::{
    extract::{Json, Path, Query, State},
    routing::{get, put},
    Router,
};
use idevance_authz::perms::perms;
use idevance_jwt_ctx::{Principal, TenantScope};

pub fn routes(state: AppState) -> Router {
    Router::new()
        .route("/iam/roles", get(list_roles).post(create_role))
        .route(
            "/iam/roles/{role_id}",
            get(get_role).put(update_role).delete(delete_role),
        )
        .route("/iam/roles/{role_id}/permissions", put(assign_permissions))
        .route("/iam/roles/{role_id}/users", get(list_users_by_role))
        .route("/iam/users/{user_id}/roles", put(assign_user_roles))
        .with_state(state)
}

#[utoipa::path(
    get,
    path = "/iam/roles",
    params(RoleQuery),
    responses(
        (status = 200, body = RoleListResponse),
        (status = 403, description = "permission denied"),
    ),
    security(("bearer_auth" = [])),
    tag = "roles"
)]
// check-tenant-scope: delegated
async fn list_roles(
    State(state): State<AppState>,
    principal: Principal,
    scope: TenantScope,
    Query(query): Query<RoleQuery>,
) -> Result<Json<RoleListResponse>, (axum::http::StatusCode, &'static str)> {
    require_permission(&principal, perms::IAM_ROLE_READ)?;
    let service = RoleService::new(state);
    let response = service.list(query, &scope).await.map_err(|_| {
        (
            axum::http::StatusCode::INTERNAL_SERVER_ERROR,
            "internal error",
        )
    })?;
    Ok(Json(response))
}

#[utoipa::path(
    post,
    path = "/iam/roles",
    request_body = CreateRoleRequest,
    responses(
        (status = 200, body = RoleResponse),
        (status = 403, description = "permission denied"),
        (status = 409, description = "duplicate role"),
    ),
    security(("bearer_auth" = [])),
    tag = "roles"
)]
// check-tenant-scope: delegated
async fn create_role(
    State(state): State<AppState>,
    principal: Principal,
    scope: TenantScope,
    Json(req): Json<CreateRoleRequest>,
) -> Result<Json<RoleResponse>, (axum::http::StatusCode, &'static str)> {
    require_permission(&principal, perms::IAM_ROLE_CREATE)?;
    let service = RoleService::new(state);
    let response = service.create(req, &scope).await.map_err(|e| match e {
        crate::error::IamError::PermissionDenied => {
            (axum::http::StatusCode::FORBIDDEN, "permission denied")
        }
        crate::error::IamError::DuplicateRole => {
            (axum::http::StatusCode::CONFLICT, "duplicate role")
        }
        _ => (
            axum::http::StatusCode::INTERNAL_SERVER_ERROR,
            "internal error",
        ),
    })?;
    Ok(Json(response))
}

#[utoipa::path(
    get,
    path = "/iam/roles/{role_id}",
    params(("role_id" = String, Path,)),
    responses(
        (status = 200, body = RoleResponse),
        (status = 403, description = "permission denied"),
        (status = 404, description = "role not found"),
    ),
    security(("bearer_auth" = [])),
    tag = "roles"
)]
// check-tenant-scope: delegated
async fn get_role(
    State(state): State<AppState>,
    Path(role_id): Path<String>,
    principal: Principal,
    scope: TenantScope,
) -> Result<Json<RoleResponse>, (axum::http::StatusCode, &'static str)> {
    require_permission(&principal, perms::IAM_ROLE_READ)?;
    let service = RoleService::new(state);
    let response = service.get(&role_id, &scope).await.map_err(|e| match e {
        crate::error::IamError::RoleNotFound => {
            (axum::http::StatusCode::NOT_FOUND, "role not found")
        }
        _ => (
            axum::http::StatusCode::INTERNAL_SERVER_ERROR,
            "internal error",
        ),
    })?;
    Ok(Json(response))
}

#[utoipa::path(
    put,
    path = "/iam/roles/{role_id}",
    params(("role_id" = String, Path,)),
    request_body = UpdateRoleRequest,
    responses(
        (status = 200, body = RoleResponse),
        (status = 403, description = "permission denied"),
        (status = 404, description = "role not found"),
    ),
    security(("bearer_auth" = [])),
    tag = "roles"
)]
// check-tenant-scope: delegated
async fn update_role(
    State(state): State<AppState>,
    Path(role_id): Path<String>,
    principal: Principal,
    scope: TenantScope,
    Json(req): Json<UpdateRoleRequest>,
) -> Result<Json<RoleResponse>, (axum::http::StatusCode, &'static str)> {
    require_permission(&principal, perms::IAM_ROLE_UPDATE)?;
    let service = RoleService::new(state);
    let response = service
        .update(&role_id, req, Some(principal.user_id.as_str()), &scope)
        .await
        .map_err(|e| match e {
            crate::error::IamError::PermissionDenied => {
                (axum::http::StatusCode::FORBIDDEN, "permission denied")
            }
            crate::error::IamError::RoleNotFound => {
                (axum::http::StatusCode::NOT_FOUND, "role not found")
            }
            _ => (
                axum::http::StatusCode::INTERNAL_SERVER_ERROR,
                "internal error",
            ),
        })?;
    Ok(Json(response))
}

#[utoipa::path(
    delete,
    path = "/iam/roles/{role_id}",
    params(("role_id" = String, Path,)),
    responses(
        (status = 204, description = "deleted"),
        (status = 403, description = "permission denied"),
        (status = 404, description = "role not found"),
    ),
    security(("bearer_auth" = [])),
    tag = "roles"
)]
// check-tenant-scope: delegated
async fn delete_role(
    State(state): State<AppState>,
    Path(role_id): Path<String>,
    principal: Principal,
    scope: TenantScope,
) -> Result<axum::http::StatusCode, (axum::http::StatusCode, &'static str)> {
    require_permission(&principal, perms::IAM_ROLE_DELETE)?;
    let service = RoleService::new(state);
    service
        .delete(&role_id, Some(principal.user_id.as_str()), &scope)
        .await
        .map_err(|e| match e {
            crate::error::IamError::PermissionDenied => {
                (axum::http::StatusCode::FORBIDDEN, "permission denied")
            }
            crate::error::IamError::RoleNotFound => {
                (axum::http::StatusCode::NOT_FOUND, "role not found")
            }
            _ => (
                axum::http::StatusCode::INTERNAL_SERVER_ERROR,
                "internal error",
            ),
        })?;
    Ok(axum::http::StatusCode::NO_CONTENT)
}

#[utoipa::path(
    put,
    path = "/iam/roles/{role_id}/permissions",
    params(("role_id" = String, Path,)),
    request_body = AssignPermissionsRequest,
    responses(
        (status = 204, description = "permissions assigned"),
        (status = 403, description = "permission denied"),
        (status = 404, description = "role not found"),
    ),
    security(("bearer_auth" = [])),
    tag = "roles"
)]
// check-tenant-scope: delegated
async fn assign_permissions(
    State(state): State<AppState>,
    Path(role_id): Path<String>,
    principal: Principal,
    scope: TenantScope,
    Json(req): Json<AssignPermissionsRequest>,
) -> Result<axum::http::StatusCode, (axum::http::StatusCode, &'static str)> {
    require_permission(&principal, perms::IAM_PERM_ASSIGN)?;
    let service = RoleService::new(state);
    service
        .assign_permissions(
            &role_id,
            req.permission_ids,
            Some(principal.user_id.as_str()),
            &scope,
        )
        .await
        .map_err(|e| match e {
            IamError::PermissionDenied => (axum::http::StatusCode::FORBIDDEN, "permission denied"),
            IamError::RoleNotFound => (axum::http::StatusCode::NOT_FOUND, "role not found"),
            IamError::PermissionNotFound => {
                (axum::http::StatusCode::NOT_FOUND, "permission not found")
            }
            _ => (
                axum::http::StatusCode::INTERNAL_SERVER_ERROR,
                "internal error",
            ),
        })?;
    Ok(axum::http::StatusCode::NO_CONTENT)
}

#[utoipa::path(
    put,
    path = "/iam/users/{user_id}/roles",
    params(("user_id" = String, Path,)),
    request_body = AssignUserRolesRequest,
    responses(
        (status = 200, body = AssignUserRolesResponse),
        (status = 400, description = "invalid role ids"),
        (status = 403, description = "permission denied"),
        (status = 404, description = "user not found"),
    ),
    security(("bearer_auth" = [])),
    tag = "users"
)]
// check-tenant-scope: delegated
async fn assign_user_roles(
    State(state): State<AppState>,
    Path(user_id): Path<String>,
    principal: Principal,
    scope: TenantScope,
    Json(req): Json<AssignUserRolesRequest>,
) -> Result<Json<AssignUserRolesResponse>, (axum::http::StatusCode, String)> {
    require_permission_str(&principal, perms::IAM_ROLE_UPDATE)?;
    let svc = RoleService::new(state);
    let role_ids = svc
        .assign_user_roles(
            &user_id,
            req.role_ids,
            Some(principal.user_id.as_str()),
            &scope,
        )
        .await
        .map_err(|e| match e {
            IamError::PermissionDenied => (
                axum::http::StatusCode::FORBIDDEN,
                "permission denied".to_string(),
            ),
            IamError::UserNotFound => (
                axum::http::StatusCode::NOT_FOUND,
                "user not found".to_string(),
            ),
            IamError::InvalidRoleIds(v) => (
                axum::http::StatusCode::BAD_REQUEST,
                serde_json::json!({ "error": "invalid role_ids", "detail": v }).to_string(),
            ),
            _ => (
                axum::http::StatusCode::INTERNAL_SERVER_ERROR,
                "internal error".to_string(),
            ),
        })?;
    Ok(Json(AssignUserRolesResponse { user_id, role_ids }))
}

#[utoipa::path(
    get,
    path = "/iam/roles/{role_id}/users",
    params(
        ("role_id" = String, Path,),
        RoleUsersQuery,
    ),
    responses(
        (status = 200, body = UserListResponse),
        (status = 403, description = "permission denied"),
        (status = 404, description = "role not found"),
    ),
    security(("bearer_auth" = [])),
    tag = "roles"
)]
// check-tenant-scope: delegated — 租户过滤在 UserService::list_users_by_role_with_details 的 u.tenant_id
async fn list_users_by_role(
    State(state): State<AppState>,
    Path(role_id): Path<String>,
    principal: Principal,
    scope: TenantScope,
    Query(query): Query<RoleUsersQuery>,
) -> Result<Json<UserListResponse>, (axum::http::StatusCode, &'static str)> {
    require_permission(&principal, perms::IAM_ROLE_READ)?;
    let svc = UserService::new(state);
    let (items, total) = svc
        .list_users_by_role_with_details(&role_id, query.page, query.size, &scope)
        .await
        .map_err(|_| {
            (
                axum::http::StatusCode::INTERNAL_SERVER_ERROR,
                "internal error",
            )
        })?;
    Ok(Json(UserListResponse {
        items,
        total: total as u64,
        page: query.page,
        size: query.size,
    }))
}
