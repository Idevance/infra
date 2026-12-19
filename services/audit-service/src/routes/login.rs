use crate::error::{AppError, AppResult};
use crate::models::login::{PagedLoginLogs, QueryLoginLogs};
use crate::routes::AppState;
use axum::{extract::Query, extract::State, Json, Router};
use idevance_authz::perms::perms;
use idevance_jwt_ctx::{Principal, TenantScope};

pub fn routes(state: AppState) -> Router {
    Router::new()
        .route("/login", axum::routing::get(query_login_logs))
        .with_state(state)
}

#[utoipa::path(
    get,
    path = "/audit/login",
    summary = "Query login logs",
    params(QueryLoginLogs),
    responses(
        (status = 200, description = "Paged login logs", body = PagedLoginLogs),
        (status = 403, description = "AUD_LOG_READ permission required"),
    ),
    security(("bearer_auth" = [])),
    tag = "login"
)]
// check-tenant-scope: delegated
pub async fn query_login_logs(
    State(state): State<AppState>,
    principal: Principal,
    scope: TenantScope,
    Query(query): Query<QueryLoginLogs>,
) -> AppResult<Json<PagedLoginLogs>> {
    if !principal.has_permission(perms::AUD_LOG_READ) {
        return Err(AppError::forbidden(
            "AUD_AUTHZ_4001",
            "AUD_LOG_READ permission required",
        ));
    }
    let result = state.audit.query_login_logs_scoped(query, &scope).await?;
    Ok(Json(result))
}
