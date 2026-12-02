use axum::{
    extract::{Path, State},
    http::StatusCode,
    routing::{get, post},
    Json, Router,
};
use digua_jwt_ctx::Principal;
use serde_json::Value;

use crate::{
    dto::{
        ApiResponse, CreateMenuConfigRequest, MenuConfigDetail, MenuConfigListResponse,
        UpdateMenuConfigRequest,
    },
    error::{AppError, AppResult},
    service::MenuConfigService,
    state::AppState,
};

/// 2026-11-05 review (P0-8) + WP-RELEASE-FIX-2 (TEN-P0-2): menu-config writes
/// define the entire frontend dynamic-route surface for EVERY tenant — they
/// now require a **trusted platform administrator** (`platform_admin` in the
/// platform tenant with `cross_tenant`). Single-tenant `tenant_admin` can no
/// longer rewrite or publish the global menu. Service tokens are always
/// rejected (`FIX-E`).
fn require_menu_admin(principal: &Principal) -> AppResult<()> {
    if principal.has_role("service") {
        return Err(AppError::Forbidden(
            "service tokens cannot administer menu configs".to_string(),
        ));
    }
    let platform_admin =
        principal.cross_tenant && principal.tenant_id == 1 && principal.has_role("platform_admin");
    if platform_admin {
        Ok(())
    } else {
        Err(AppError::Forbidden(
            "menu config admin role required".to_string(),
        ))
    }
}

/// WP-RELEASE-FIX-2 (TEN-P0-2): menu-config READ endpoints require an
/// authenticated human principal (`IAM_MENU_READ` permission or platform admin).
fn require_menu_read(principal: &Principal) -> AppResult<()> {
    if principal.has_role("service") {
        return Err(AppError::Forbidden(
            "service tokens cannot read menu configs".to_string(),
        ));
    }
    let platform_admin =
        principal.cross_tenant && principal.tenant_id == 1 && principal.has_role("platform_admin");
    if platform_admin || principal.has_permission(digua_authz::perms::perms::IAM_MENU_READ) {
        Ok(())
    } else {
        Err(AppError::Forbidden(
            "IAM_MENU_READ permission required".to_string(),
        ))
    }
}

pub fn routes(state: AppState) -> Router {
    Router::new()
        .route("/get-async-routes", get(get_async_routes))
        .route(
            "/pure/menu-configs",
            get(list_menu_configs).post(create_menu_config),
        )
        .route(
            "/pure/menu-configs/{id}",
            get(get_menu_config)
                .put(update_menu_config)
                .delete(delete_menu_config),
        )
        .route("/pure/menu-configs/{id}/publish", post(publish_menu_config))
        .route("/pure/menu-configs/{id}/clone", post(clone_menu_config))
        .with_state(state)
}

#[utoipa::path(
    get,
    path = "/get-async-routes",
    summary = "Get active dynamic routes (sanitized for pure-admin)",
    responses(
        (status = 200, description = "Active dynamic routes (sanitized)", body = serde_json::Value),
        (status = 401, description = "Unauthorized"),
    ),
    security(("bearer_auth" = [])),
    tag = "menu-configs"
)]
pub async fn get_async_routes(
    State(state): State<AppState>,
    _principal: Principal,
) -> AppResult<Json<ApiResponse<Value>>> {
    let service = MenuConfigService::new(state);
    let routes = service.active_routes().await?;
    Ok(Json(ApiResponse::ok(routes)))
}

#[utoipa::path(
    get,
    path = "/pure/menu-configs",
    summary = "List menu config versions",
    responses(
        (status = 200, description = "Menu config versions", body = MenuConfigListResponse),
        (status = 401, description = "Unauthorized"),
        (status = 403, description = "Forbidden"),
    ),
    security(("bearer_auth" = [])),
    tag = "menu-configs"
)]
pub async fn list_menu_configs(
    State(state): State<AppState>,
    principal: Principal,
) -> AppResult<Json<ApiResponse<MenuConfigListResponse>>> {
    require_menu_read(&principal)?;
    let service = MenuConfigService::new(state);
    let result = service.list().await?;
    Ok(Json(ApiResponse::ok(result)))
}

#[utoipa::path(
    post,
    path = "/pure/menu-configs",
    summary = "Create menu config draft",
    request_body = CreateMenuConfigRequest,
    responses(
        (status = 200, description = "Draft created", body = MenuConfigDetail),
    ),
    tag = "menu-configs"
)]
pub async fn create_menu_config(
    State(state): State<AppState>,
    principal: Principal,
    Json(req): Json<CreateMenuConfigRequest>,
) -> AppResult<Json<ApiResponse<MenuConfigDetail>>> {
    require_menu_admin(&principal)?;
    let service = MenuConfigService::new(state);
    let result = service.create(req).await?;
    Ok(Json(ApiResponse::ok(result)))
}

#[utoipa::path(
    get,
    path = "/pure/menu-configs/{id}",
    summary = "Get menu config by id",
    params(("id" = String, Path, description = "Menu config id")),
    responses(
        (status = 200, description = "Menu config detail", body = MenuConfigDetail),
        (status = 401, description = "Unauthorized"),
        (status = 403, description = "Forbidden"),
        (status = 404, description = "Not found"),
    ),
    security(("bearer_auth" = [])),
    tag = "menu-configs"
)]
pub async fn get_menu_config(
    State(state): State<AppState>,
    principal: Principal,
    Path(id): Path<String>,
) -> AppResult<Json<ApiResponse<MenuConfigDetail>>> {
    require_menu_read(&principal)?;
    let service = MenuConfigService::new(state);
    let result = service.get(&id).await?;
    Ok(Json(ApiResponse::ok(result)))
}

#[utoipa::path(
    put,
    path = "/pure/menu-configs/{id}",
    summary = "Update menu config draft (requires etag)",
    params(("id" = String, Path, description = "Menu config id")),
    request_body = UpdateMenuConfigRequest,
    responses(
        (status = 200, description = "Updated draft", body = MenuConfigDetail),
        (status = 400, description = "Validation failed (e.g. missing if_match_etag)"),
        (status = 409, description = "Etag conflict or status not draft"),
    ),
    tag = "menu-configs"
)]
pub async fn update_menu_config(
    State(state): State<AppState>,
    principal: Principal,
    Path(id): Path<String>,
    Json(req): Json<UpdateMenuConfigRequest>,
) -> AppResult<Json<ApiResponse<MenuConfigDetail>>> {
    require_menu_admin(&principal)?;
    let service = MenuConfigService::new(state);
    let result = service.update(&id, req).await?;
    Ok(Json(ApiResponse::ok(result)))
}

#[utoipa::path(
    post,
    path = "/pure/menu-configs/{id}/publish",
    summary = "Publish menu config (draft → published)",
    params(("id" = String, Path, description = "Menu config id")),
    responses(
        (status = 200, description = "Published", body = MenuConfigDetail),
    ),
    tag = "menu-configs"
)]
pub async fn publish_menu_config(
    State(state): State<AppState>,
    principal: Principal,
    Path(id): Path<String>,
) -> AppResult<Json<ApiResponse<MenuConfigDetail>>> {
    require_menu_admin(&principal)?;
    let service = MenuConfigService::new(state);
    let result = service.publish(&id).await?;
    Ok(Json(ApiResponse::ok(result)))
}

#[utoipa::path(
    post,
    path = "/pure/menu-configs/{id}/clone",
    summary = "Clone menu config",
    params(("id" = String, Path, description = "Menu config id")),
    responses(
        (status = 200, description = "Cloned draft", body = MenuConfigDetail),
    ),
    tag = "menu-configs"
)]
pub async fn clone_menu_config(
    State(state): State<AppState>,
    principal: Principal,
    Path(id): Path<String>,
) -> AppResult<Json<ApiResponse<MenuConfigDetail>>> {
    require_menu_admin(&principal)?;
    let service = MenuConfigService::new(state);
    let result = service.clone_config(&id).await?;
    Ok(Json(ApiResponse::ok(result)))
}

#[utoipa::path(
    delete,
    path = "/pure/menu-configs/{id}",
    summary = "Delete menu config",
    params(("id" = String, Path, description = "Menu config id")),
    responses(
        (status = 204, description = "Deleted"),
        (status = 409, description = "Cannot delete published config"),
    ),
    tag = "menu-configs"
)]
pub async fn delete_menu_config(
    State(state): State<AppState>,
    principal: Principal,
    Path(id): Path<String>,
) -> AppResult<StatusCode> {
    require_menu_admin(&principal)?;
    let service = MenuConfigService::new(state);
    service.delete(&id).await?;
    Ok(StatusCode::NO_CONTENT)
}
