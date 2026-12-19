use crate::{
    authz::{require_permission, require_platform_permission},
    dto::{
        CreatePermissionRequest, PermissionListResponse, PermissionQuery, PermissionResponse,
        UpdatePermissionRequest,
    },
    service::PermissionService,
    state::AppState,
};
use axum::{
    extract::{Json, Path, Query, State},
    routing::get,
    Router,
};
use idevance_authz::perms::perms;
use idevance_jwt_ctx::Principal;

pub fn routes(state: AppState) -> Router {
    Router::new()
        .route(
            "/iam/permissions",
            get(list_permissions).post(create_permission),
        )
        .route(
            "/iam/permissions/{permission_id}",
            get(get_permission)
                .put(update_permission)
                .delete(delete_permission),
        )
        .with_state(state)
}

#[utoipa::path(
    get,
    path = "/iam/permissions",
    params(PermissionQuery),
    responses(
        (status = 200, body = PermissionListResponse),
        (status = 403, description = "permission denied"),
    ),
    security(("bearer_auth" = [])),
    tag = "permissions"
)]
async fn list_permissions(
    State(state): State<AppState>,
    principal: Principal,
    Query(query): Query<PermissionQuery>,
) -> Result<Json<PermissionListResponse>, (axum::http::StatusCode, &'static str)> {
    require_permission(&principal, perms::IAM_PERM_READ)?;
    let service = PermissionService::new(state);
    let response = service.list(query).await.map_err(|_| {
        (
            axum::http::StatusCode::INTERNAL_SERVER_ERROR,
            "internal error",
        )
    })?;
    Ok(Json(response))
}

#[utoipa::path(
    post,
    path = "/iam/permissions",
    request_body = CreatePermissionRequest,
    responses(
        (status = 200, body = PermissionResponse),
        (status = 403, description = "permission denied"),
        (status = 409, description = "duplicate permission"),
    ),
    security(("bearer_auth" = [])),
    tag = "permissions"
)]
async fn create_permission(
    State(state): State<AppState>,
    principal: Principal,
    Json(req): Json<CreatePermissionRequest>,
) -> Result<Json<PermissionResponse>, (axum::http::StatusCode, &'static str)> {
    require_platform_permission(&principal, perms::IAM_PERM_ASSIGN)?;
    let service = PermissionService::new(state);
    let response = service
        .create(req, Some(principal.user_id.as_str()))
        .await
        .map_err(|e| match e {
            crate::error::IamError::DuplicatePermission => {
                (axum::http::StatusCode::CONFLICT, "duplicate permission")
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
    path = "/iam/permissions/{permission_id}",
    params(("permission_id" = String, Path, description = "Permission ID")),
    responses(
        (status = 200, body = PermissionResponse),
        (status = 403, description = "permission denied"),
        (status = 404, description = "permission not found"),
    ),
    security(("bearer_auth" = [])),
    tag = "permissions"
)]
async fn get_permission(
    State(state): State<AppState>,
    principal: Principal,
    Path(permission_id): Path<String>,
) -> Result<Json<PermissionResponse>, (axum::http::StatusCode, &'static str)> {
    require_permission(&principal, perms::IAM_PERM_READ)?;
    let service = PermissionService::new(state);
    let response = service.get(&permission_id).await.map_err(|e| match e {
        crate::error::IamError::PermissionNotFound => {
            (axum::http::StatusCode::NOT_FOUND, "permission not found")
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
    path = "/iam/permissions/{permission_id}",
    params(("permission_id" = String, Path, description = "Permission ID")),
    request_body = UpdatePermissionRequest,
    responses(
        (status = 200, body = PermissionResponse),
        (status = 403, description = "permission denied"),
        (status = 404, description = "permission not found"),
    ),
    security(("bearer_auth" = [])),
    tag = "permissions"
)]
async fn update_permission(
    State(state): State<AppState>,
    Path(permission_id): Path<String>,
    principal: Principal,
    Json(req): Json<UpdatePermissionRequest>,
) -> Result<Json<PermissionResponse>, (axum::http::StatusCode, &'static str)> {
    require_platform_permission(&principal, perms::IAM_PERM_ASSIGN)?;
    let service = PermissionService::new(state);
    let response = service
        .update(&permission_id, req, Some(principal.user_id.as_str()))
        .await
        .map_err(|e| match e {
            crate::error::IamError::PermissionNotFound => {
                (axum::http::StatusCode::NOT_FOUND, "permission not found")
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
    path = "/iam/permissions/{permission_id}",
    params(("permission_id" = String, Path, description = "Permission ID")),
    responses(
        (status = 204, description = "permission deleted"),
        (status = 403, description = "permission denied"),
        (status = 404, description = "permission not found"),
    ),
    security(("bearer_auth" = [])),
    tag = "permissions"
)]
async fn delete_permission(
    State(state): State<AppState>,
    Path(permission_id): Path<String>,
    principal: Principal,
) -> Result<axum::http::StatusCode, (axum::http::StatusCode, &'static str)> {
    require_platform_permission(&principal, perms::IAM_PERM_ASSIGN)?;
    let service = PermissionService::new(state);
    service
        .delete(&permission_id, Some(principal.user_id.as_str()))
        .await
        .map_err(|e| match e {
            crate::error::IamError::PermissionNotFound => {
                (axum::http::StatusCode::NOT_FOUND, "permission not found")
            }
            _ => (
                axum::http::StatusCode::INTERNAL_SERVER_ERROR,
                "internal error",
            ),
        })?;
    Ok(axum::http::StatusCode::NO_CONTENT)
}
