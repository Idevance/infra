pub mod auth;
pub mod bootstrap;
pub mod internal_membership;
pub mod internal_migration_state;
pub mod internal_users;
pub mod org_units;
pub mod permissions;
pub mod roles;
pub mod tenants;
pub mod users;

pub use internal_users::TenantIdQuery;

use crate::state::AppState;
use axum::{middleware as axum_mw, routing::get, Router};
use idevance_authz::verify_aud_principal_middleware;
use prometheus::{Encoder, TextEncoder};

pub fn build_router(state: AppState) -> Router {
    async fn metrics() -> axum::response::Html<String> {
        let encoder = TextEncoder::new();
        let metric_families = prometheus::gather();
        let mut buffer = Vec::new();
        encoder.encode(&metric_families, &mut buffer).unwrap();
        axum::response::Html(String::from_utf8(buffer).unwrap())
    }

    let internal_users = internal_users::routes(state.clone()).layer(axum_mw::from_fn_with_state(
        state.clone(),
        verify_aud_principal_middleware::<AppState>("iam-service"),
    ));

    let internal_membership =
        internal_membership::routes(state.clone()).layer(axum_mw::from_fn_with_state(
            state.clone(),
            verify_aud_principal_middleware::<AppState>("iam-service"),
        ));

    let internal_migration_state =
        internal_migration_state::routes(state.clone()).layer(axum_mw::from_fn_with_state(
            state.clone(),
            verify_aud_principal_middleware::<AppState>("iam-service"),
        ));

    Router::new()
        .merge(auth::routes(state.clone()))
        .merge(users::routes(state.clone()))
        .merge(roles::routes(state.clone()))
        .merge(permissions::routes(state.clone()))
        .merge(org_units::routes(state.clone()))
        .merge(tenants::routes(state.clone()))
        .merge(bootstrap::routes(state.clone()))
        .merge(internal_users)
        .merge(internal_membership)
        .merge(internal_migration_state)
        .route("/health", get(health))
        .route("/metrics", get(metrics))
        .route_layer(axum_mw::from_fn(
            idevance_common_telemetry_axum::trace_request_middleware,
        ))
}

async fn health() -> &'static str {
    "OK"
}
