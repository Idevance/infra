use utoipa::{
    openapi::security::{HttpAuthScheme, HttpBuilder, SecurityScheme},
    Modify, OpenApi,
};

use crate::routes::{
    access, admin, api_key, bootstrap_token_admin, bootstrap_token_web, internal_bootstrap,
    keys_admin, migration_state, refresh, revoke, service_jwt_grant_admin, service_jwt_grant_web,
    user_jwt,
};

pub struct SecurityAddon;

impl Modify for SecurityAddon {
    fn modify(&self, openapi: &mut utoipa::openapi::OpenApi) {
        let components = openapi
            .components
            .get_or_insert_with(utoipa::openapi::Components::new);
        components.add_security_scheme(
            "bearer_auth",
            SecurityScheme::Http(
                HttpBuilder::new()
                    .scheme(HttpAuthScheme::Bearer)
                    .bearer_format("JWT")
                    .build(),
            ),
        );
    }
}

#[derive(OpenApi)]
#[openapi(
    info(title = "token-service", description = "Token issuance and OAuth client admin"),
    paths(
        access::handle_access,
        refresh::handle_refresh,
        revoke::handle_revoke,
        user_jwt::handle_user_jwt,
        migration_state::handler,
        admin::handle_list,
        admin::handle_create,
        admin::handle_update,
        admin::handle_delete,
        admin::handle_reset_secret,
        api_key::handle_create_api_key,
        api_key::handle_list_api_keys,
        bootstrap_token_admin::handle_list,
        bootstrap_token_admin::handle_get,
        bootstrap_token_admin::handle_create,
        bootstrap_token_admin::handle_rotate,
        bootstrap_token_admin::handle_set_status,
        bootstrap_token_admin::handle_delete,
        bootstrap_token_web::handle_list,
        bootstrap_token_web::handle_get,
        bootstrap_token_web::handle_create,
        bootstrap_token_web::handle_rotate,
        bootstrap_token_web::handle_set_status,
        bootstrap_token_web::handle_delete,
        keys_admin::handle_list,
        keys_admin::handle_rotate,
        keys_admin::handle_retire,
        keys_admin::handle_delete,
        service_jwt_grant_admin::handle_list,
        service_jwt_grant_admin::handle_get,
        service_jwt_grant_admin::handle_create,
        service_jwt_grant_admin::handle_set_status,
        service_jwt_grant_admin::handle_delete,
        service_jwt_grant_web::handle_list,
        service_jwt_grant_web::handle_get,
        service_jwt_grant_web::handle_create,
        service_jwt_grant_web::handle_set_status,
        service_jwt_grant_web::handle_delete,
        internal_bootstrap::handle_readiness,
        internal_bootstrap::handle_ensure_grants,
    ),
    components(schemas(
        internal_bootstrap::ReadinessResponse,
        internal_bootstrap::InternalIdentityState,
        internal_bootstrap::InternalGrantState,
        internal_bootstrap::EnsureGrantsResponse,
        internal_bootstrap::EnsureGrantsRequest,
        keys_admin::ListKeysResponse,
        keys_admin::KeyEntryView,
        keys_admin::RotateKeyResponse,
        keys_admin::RotateKeyRequest,
        keys_admin::OkResponse,
        access::AccessRequest,
        access::AccessResponse,
        refresh::RefreshRequest,
        refresh::RefreshResponse,
        revoke::RevokeRequest,
        revoke::RevokeResponse,
        user_jwt::UserJwtRequest,
        user_jwt::UserJwtResponse,
        idevance_common_db::migration_state::MigrationStateResponse,
        idevance_common_db::migration_state::MigrationInfo,
        admin::ListResponse,
        admin::ClientDto,
        admin::CreateRequest,
        admin::CreateResponse,
        admin::UpdateRequest,
        admin::ResetSecretResponse,
        api_key::ApiKeyCreated,
        api_key::CreateApiKeyRequest,
        api_key::ListApiKeysResponse,
        api_key::ApiKeySummary,
        bootstrap_token_admin::BootstrapTokenDto,
        bootstrap_token_admin::ListBootstrapTokensResponse,
        bootstrap_token_admin::CreateBootstrapTokenRequest,
        bootstrap_token_admin::BootstrapTokenCreated,
        bootstrap_token_admin::RotateBootstrapTokenResponse,
        bootstrap_token_admin::SetStatusRequest,
        bootstrap_token_web::RotateRequest,
        service_jwt_grant_admin::ServiceJwtGrantDto,
        service_jwt_grant_admin::ListServiceJwtGrantsResponse,
        service_jwt_grant_admin::CreateServiceJwtGrantRequest,
        service_jwt_grant_admin::SetGrantStatusRequest,
    )),
    modifiers(&SecurityAddon),
    tags(
        (name = "tokens", description = "Token issuance"),
        (name = "admin", description = "OAuth client admin"),
        (name = "api-key", description = "Long-lived API key (client_credentials only)"),
        (
            name = "bootstrap-token",
            description = "Service-to-service credential management (Web UI)"
        ),
        (
            name = "service-jwt-grant",
            description = "Service JWT audience grant management (owner -> audience authorization)"
        ),
    )
)]
pub struct ApiDoc;
