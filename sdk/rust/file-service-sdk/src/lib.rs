//! `file-service-sdk` — typed Rust client for the IdevanceCoder `file-service`.
//!
//! Endpoints from `services/file-service/openapi.yaml`. All six public
//! methods — including multipart `upload_file` and fully buffered binary
//! `download_file` — run over the shared `idevance_http_client` transport
//! (`IdevanceWebClient`); the SDK carries no direct HTTP client. Presigned
//! URLs remain available for callers that prefer to move bytes directly
//! against storage with their own HTTP client.

pub mod client;
pub mod model;

pub use crate::client::FileClient;
pub use crate::model::{
    CreatePresignUrl, DownloadedFile, FileInfo, ListFilesQuery, PagedFiles, PresignUrlResponse,
    UploadFileMeta,
};
pub use idevance_http_client::SdkError;
