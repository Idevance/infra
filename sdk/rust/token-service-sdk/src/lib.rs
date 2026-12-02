//! `token-service-sdk` — typed Rust client for the KudiCoder `token-service`.
//!
//! Endpoints from `services/token-service/openapi.yaml`.
//!
//! **Authentication boundary**:
//! - `/tokens/access`, `/tokens/refresh`: OAuth client credentials in request body.
//! - `/tokens/service-jwt` (`mint_service_jwt`): service bootstrap token in `Authorization: Bearer`.
//! - `/api-keys`, `/admin/service-jwt-grants*`: internal **service-jwt** (`aud = "token-service"`)
//!   with caller `sub` allowlisted on `token-service` (NOT user login JWTs).

pub mod client;
pub mod model;

pub use crate::client::TokenClient;
pub use crate::model::{
    AccessRequest, AccessResponse, ApiKeyCreated, ApiKeySummary, CreateApiKeyRequest,
    CreateServiceJwtGrantRequest, ListApiKeysQuery, ListApiKeysResponse, ListServiceJwtGrantsQuery,
    ListServiceJwtGrantsResponse, RefreshRequest, RefreshResponse, RevokeRequest, RevokeResponse,
    ServiceJwtGrant, ServiceJwtRequest, ServiceJwtResponse, SetServiceJwtGrantStatusRequest,
};
pub use digua_http_client::SdkError;
