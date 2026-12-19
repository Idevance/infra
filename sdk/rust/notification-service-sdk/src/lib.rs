//! `notification-service-sdk` — typed Rust client for the IdevanceCoder
//! `notification-service`. Endpoints from
//! `services/notification-service/openapi.yaml`.
//!
//! Base URL is the api-gateway public entry (`http://gw:3000`); every
//! endpoint below is prefixed `/v1/notification/...` per the gateway route
//! table (`examples/docker-deploy*/config/api-gateway/routes/`).
//!
//! WebSocket subscription (`/v1/notification/ws`) is intentionally not
//! wrapped here — WS streaming sits outside the typed request/response
//! model and the existing `idevance-http-client` is HTTP-only. Use any
//! tungstenite-based client and the URL below.

pub mod client;
pub mod model;

pub use crate::client::NotificationClient;
pub use crate::model::{
    Announcement, CreateAnnouncement, CreateAnnouncementResponse, ListAnnouncementsQuery,
    MarkAllReadResponse, PagedAnnouncements, PublishResult, RevokeResult, ScopeInput, ScopeType,
    UnreadCountResponse,
};
pub use idevance_http_client::SdkError;
