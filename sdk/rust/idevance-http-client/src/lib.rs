//! Idevance HTTP client SDK: service-to-service (client_credentials) + user Bearer passthrough.

// Install the rustls crypto provider once. Safe to call multiple times.
// 只在 tls-rustls 轴下存在：native-tls 消费方（下游业务仓）根本不带 rustls，
// 留着这段会把 aws_lc_rs 拖进依赖图，且 provider 本就无从安装。
#[cfg(feature = "tls-rustls")]
fn ensure_crypto_provider() {
    use std::sync::Once;
    static CRYPTO_INIT: Once = Once::new();
    CRYPTO_INIT.call_once(|| {
        let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
    });
}

#[cfg(not(feature = "tls-rustls"))]
fn ensure_crypto_provider() {}

pub mod cache;
pub mod client;
pub mod error;
pub mod fetcher;
pub mod headers;
pub mod models;
pub mod multipart;
pub mod options;
pub mod stream;
pub mod transport;

pub use crate::error::classify_status_error;

// HTTP-01 v0.3 §13：公共 vocabulary 的 crate 级 re-export。下游只需依赖本
// crate 即可命名这些类型；re-export 与直依赖版本锁定由
// `tests/reexports_test.rs` 编译期守护。
pub use bytes::Bytes;
pub use futures_core::Stream;
pub use http::{HeaderMap, HeaderName, HeaderValue};

/// Re-export of [`error::IdevanceHttpError`] under the canonical SDK name.
///
/// Service SDKs (iam/token/audit/...) should `use idevance_http_client::SdkError`
/// for the error type so callers don't have to know the internal name.
/// Aligns with the multi-language SDK design spec
/// `docs/superpowers/specs/2026-06-08-multi-lang-sdk-design.md` §9.
pub use crate::error::IdevanceHttpError as SdkError;
pub use crate::headers::HttpRequestOptions;
pub use crate::multipart::{MultipartForm, MultipartPart};
pub use crate::stream::{
    collect_error_body, CollectedErrorBody, HttpByteStream, HttpStreamResponse,
};
pub use crate::transport::{HttpBytesResponse, HttpResponse};

// 2026-12-19 品牌迁移（idevance/kudi → idevance）：旧 `Idevance*` 名保留为 deprecated
// 类型别名，保下游源兼容（BRAND-01 评估 §7 的兼容机制）。crate 内部与仓库内
// SDK 已全部改用规范名；别名仅供外部消费者迁移窗口使用，下个 major 移除。
#[deprecated(since = "1.10.0", note = "renamed to `IdevanceWebClient`")]
pub type IdevanceWebClient = crate::client::IdevanceWebClient;
#[deprecated(since = "1.10.0", note = "renamed to `IdevanceHttpError`")]
pub type IdevanceHttpError = crate::error::IdevanceHttpError;
#[deprecated(since = "1.10.0", note = "renamed to `IdevanceHttpOptions`")]
pub type IdevanceHttpOptions = crate::options::IdevanceHttpOptions;
