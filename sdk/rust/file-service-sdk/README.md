# idevance_file_sdk

Rust client SDK for the IdevanceCoder `file-service`. Endpoint paths and
request/response shapes from `services/file-service/openapi.yaml`.

## Install

```toml
[dependencies]
idevance_file_sdk = { path = "../idevance_file_sdk" }
tokio = { version = "1", features = ["full"] }
```

## Usage

```rust
use std::sync::{Arc, Mutex};
use idevance_file_sdk::{FileClient, CreatePresignUrl, ListFilesQuery};

let token = Arc::new(Mutex::new(Some("user.jwt".to_string())));
let client = FileClient::new("https://gw.kudi.repos", move || {
    token.lock().unwrap().clone()
});

let presign = client.create_presign(&CreatePresignUrl {
    file_id: "f-1".into(),
    operation: "upload".into(),
    expires_in_seconds: Some(3600),
}).await?;
// PUT your file bytes to presign.url directly with any HTTP client.

let page = client.list_files(&ListFilesQuery::new().page(0).size(20)).await?;
```

## Methods

| Method | HTTP | Path |
|---|---|---|
| `create_presign(&CreatePresignUrl)` | POST | `/file/presign` |
| `list_files(&ListFilesQuery)` | GET | `/file/list` |
| `get_file_info(id)` | GET | `/file/{id}/info` |
| `delete_file(id)` | DELETE | `/file/{id}` |
| `upload_file(&UploadFileMeta, filename, bytes)` | POST multipart | `/file/upload` |
| `download_file(id)` | GET binary | `/file/{id}` |

All six methods run over the shared `idevance_http_client` transport
(`IdevanceWebClient`): JSON calls use its JSON methods, `upload_file` uses
`post_multipart` (the `metadata` text part keeps
`Content-Type: text/plain; charset=utf-8`), and `download_file` uses
`get_bytes` (fully buffered). Presigned URLs remain available for
callers that prefer to move bytes directly against storage with their
own HTTP client.

## Errors

All methods return `Result<T, idevance_http_client::SdkError>` (re-exported
as `idevance_file_sdk::SdkError`). Every HTTP request path in this SDK —
JSON calls, multipart upload, binary download — shares one status
classifier:

| HTTP status | `SdkError` variant |
| --- | --- |
| 2xx | success |
| 401 / 403 | `Auth` |
| 404 | `NotFound` |
| 409 | `Conflict` |
| 429 | `RateLimit` |
| 400 / 422 | `Validation` |
| 5xx | `Server` |
| other non-2xx (304, 405, ...) | `HttpStatus` |
| connect / send / body-read failure | `Network` (transport only) |

Server-controlled response bodies are untrusted and deliberately
discarded: `details` is always `None` for errors produced by the shared
classifier, and neither `Debug` nor `Display` output ever contains
response-body content. This prevents tokens, refresh tokens or
`client_secret` echoed by a misbehaving server from leaking through
public error values.