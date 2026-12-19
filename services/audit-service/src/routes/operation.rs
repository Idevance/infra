use crate::error::{AppError, AppResult};
use crate::models::operation::{PagedOperationLogs, QueryOperationLogs};
use crate::routes::AppState;
use axum::{extract::Query, extract::State, Json, Router};
use idevance_authz::perms::perms;
use idevance_jwt_ctx::{Principal, TenantScope};

pub fn routes(state: AppState) -> Router {
    Router::new()
        .route("/operation", axum::routing::get(query_operation_logs))
        .with_state(state)
}

#[utoipa::path(
    get,
    path = "/audit/operation",
    summary = "Query operation logs",
    params(QueryOperationLogs),
    responses(
        (status = 200, description = "Paged operation logs", body = PagedOperationLogs),
        (status = 403, description = "AUD_LOG_READ permission required"),
    ),
    security(("bearer_auth" = [])),
    tag = "operation"
)]
// check-tenant-scope: delegated
pub async fn query_operation_logs(
    State(state): State<AppState>,
    principal: Principal,
    scope: TenantScope,
    Query(query): Query<QueryOperationLogs>,
) -> AppResult<Json<PagedOperationLogs>> {
    if !principal.has_permission(perms::AUD_LOG_READ) {
        return Err(AppError::forbidden(
            "AUD_AUTHZ_4001",
            "AUD_LOG_READ permission required",
        ));
    }
    let result = state
        .audit
        .query_operation_logs_scoped(query, &scope)
        .await?;
    Ok(Json(result))
}
