use axum::{
    extract::{Json, Query, State},
    http::StatusCode,
    routing::post,
    Json as AxumJson, Router,
};
use idevance_authz::perms::perms;
use idevance_jwt_ctx::Principal;
use validator::Validate;

use crate::{
    authz::require_platform_permission,
    dto::{
        CreateTenantRequest, CreateTenantResponse, TenantListResponse, TenantQuery,
    },
    error::IamError,
    service::TenantService,
    state::AppState,
};

pub fn routes(state: AppState) -> Router {
    Router::new()
        .route("/iam/tenants", post(register_tenant).get(list_tenants))
        .with_state(state)
}

#[utoipa::path(
    get,
    path = "/iam/tenants",
    params(TenantQuery),
    responses(
        (status = 200, body = TenantListResponse),
        (status = 401, description = "unauthorized"),
        (status = 403, description = "permission denied"),
    ),
    security(("bearer_auth" = [])),
    tag = "tenants"
)]
pub async fn list_tenants(
    State(state): State<AppState>,
    principal: Principal,
    Query(query): Query<TenantQuery>,
) -> Result<AxumJson<TenantListResponse>, (StatusCode, &'static str)> {
    require_platform_permission(&principal, perms::IAM_TENANT_READ)?;
    let svc = TenantService::new(state);
    let resp = svc.list(query).await.map_err(|e| {
        tracing::error!("list tenants failed: {:?}", e);
        (StatusCode::INTERNAL_SERVER_ERROR, "internal error")
    })?;
    Ok(AxumJson(resp))
}

#[utoipa::path(
    post,
    path = "/iam/tenants",
    request_body = CreateTenantRequest,
    responses(
        (status = 201, body = CreateTenantResponse),
        (status = 400, description = "invalid request"),
        (status = 401, description = "unauthorized"),
        (status = 403, description = "permission denied"),
        (status = 409, description = "tenant slug already exists"),
    ),
    security(("bearer_auth" = [])),
    tag = "tenants"
)]
pub async fn register_tenant(
    State(state): State<AppState>,
    principal: Principal,
    Json(req): Json<CreateTenantRequest>,
) -> Result<(StatusCode, AxumJson<CreateTenantResponse>), (StatusCode, &'static str)> {
    require_platform_permission(&principal, perms::IAM_TENANT_CREATE)?;
    req.validate()
        .map_err(|_| (StatusCode::BAD_REQUEST, "invalid request"))?;
    let svc = TenantService::new(state);
    let resp = svc.register(req).await.map_err(|e| {
        tracing::error!("register tenant failed: {:?}", e);
        match e {
            IamError::DuplicateTenant => (StatusCode::CONFLICT, "tenant slug already exists"),
            _ => (StatusCode::INTERNAL_SERVER_ERROR, "internal error"),
        }
    })?;
    Ok((StatusCode::CREATED, AxumJson(resp)))
}
