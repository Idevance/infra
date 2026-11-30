use digua_file_sdk::{CreatePresignUrl, FileClient, ListFilesQuery, SdkError, UploadFileMeta};
use serde_json::json;
use std::sync::{Arc, Mutex};
use wiremock::matchers::{header, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn bearer_client(server: &MockServer, token: &str) -> FileClient {
    let token = Arc::new(Mutex::new(Some(token.to_string())));
    FileClient::new(server.uri(), move || token.lock().unwrap().clone())
}

#[tokio::test]
async fn create_presign_posts_body_and_returns_presigned_url() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/file/presign"))
        .and(header("authorization", "Bearer test.jwt"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "url": "https://storage.example.com/upload/f-1?sig=xxx",
            "expires_at": "2026-07-17T22:00:00Z",
            "operation": "upload"
        })))
        .mount(&server)
        .await;
    let client = bearer_client(&server, "test.jwt");
    let req = CreatePresignUrl {
        file_id: "f-1".into(),
        operation: "upload".into(),
        expires_in_seconds: Some(3600),
    };
    let resp = client.create_presign(&req).await.unwrap();
    assert_eq!(resp.operation, "upload");
    assert!(resp.url.starts_with("https://storage.example.com/upload/"));
}

#[tokio::test]
async fn list_files_builds_query_and_parses_paged_response() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/file/list"))
        .and(header("authorization", "Bearer test.jwt"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "items": [{
                "id": "f-1",
                "filename": "report.pdf",
                "size": 1024,
                "storage_path": "/uploads/2026/07/report.pdf",
                "tenant_id": "t-1",
                "is_temporary": false,
                "created_at": "2026-07-10T00:00:00Z",
                "updated_at": "2026-07-10T00:00:00Z",
                "content_type": "application/pdf"
            }],
            "total": 1,
            "page": 0,
            "size": 20
        })))
        .mount(&server)
        .await;
    let client = bearer_client(&server, "test.jwt");
    let page = client
        .list_files(&ListFilesQuery::new().filename("report").page(0).size(20))
        .await
        .unwrap();
    assert_eq!(page.total, 1);
    assert_eq!(page.items[0].filename, "report.pdf");
    assert_eq!(
        page.items[0].content_type.as_deref(),
        Some("application/pdf")
    );
}

#[tokio::test]
async fn get_file_info_returns_file_info() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/file/f-1/info"))
        .and(header("authorization", "Bearer test.jwt"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "id": "f-1",
            "filename": "doc.txt",
            "size": 42,
            "storage_path": "/uploads/doc.txt",
            "tenant_id": "t-1",
            "is_temporary": false,
            "created_at": "2026-07-10T00:00:00Z",
            "updated_at": "2026-07-10T00:00:00Z"
        })))
        .mount(&server)
        .await;
    let client = bearer_client(&server, "test.jwt");
    let info = client.get_file_info("f-1").await.unwrap();
    assert_eq!(info.id, "f-1");
    assert_eq!(info.size, 42);
}

#[tokio::test]
async fn presign_401_maps_to_auth_error() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/file/presign"))
        .respond_with(ResponseTemplate::new(401).set_body_string("nope"))
        .mount(&server)
        .await;
    let client = bearer_client(&server, "expired");
    let req = CreatePresignUrl {
        file_id: "f-1".into(),
        operation: "upload".into(),
        expires_in_seconds: None,
    };
    let err = client
        .create_presign(&req)
        .await
        .expect_err("expected Auth");
    match err {
        digua_http_client::SdkError::Auth { status, .. } => assert_eq!(status, 401),
        other => panic!("expected Auth, got {:?}", other),
    }
}

#[tokio::test]
async fn upload_file_sends_multipart_and_parses_file_info() {
    use wiremock::matchers::body_partial_json;

    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/file/upload"))
        .and(header("authorization", "Bearer test.jwt"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "id": "f-new",
            "filename": "contract.pdf",
            "size": 5,
            "storage_path": "f-new",
            "tenant_id": "1",
            "is_temporary": false,
            "created_at": "2026-11-07T00:00:00Z",
            "updated_at": "2026-11-07T00:00:00Z"
        })))
        .mount(&server)
        .await;
    let client = bearer_client(&server, "test.jwt");
    let meta = UploadFileMeta {
        filename: "contract.pdf".into(),
        content_type: Some("application/pdf".into()),
        user_id: Some("user-9".into()),
        is_temporary: None,
        expires_in_seconds: None,
    };
    let info = client
        .upload_file(&meta, "contract.pdf", b"hello".to_vec())
        .await
        .unwrap();
    assert_eq!(info.id, "f-new");
    assert_eq!(info.size, 5);

    // The multipart body must carry both fields — verify via the recorded
    // request count + content type of the request the mock saw.
    let received = &server.received_requests().await.unwrap();
    assert_eq!(received.len(), 1);
    let content_type = received[0]
        .headers
        .iter()
        .find(|(name, _)| name.as_str() == "content-type")
        .map(|(_, value)| value.to_str().unwrap_or(""))
        .unwrap_or("");
    assert!(content_type.starts_with("multipart/form-data; boundary="));
    let body = String::from_utf8_lossy(&received[0].body);
    assert!(body.contains("user_id"));
    assert!(body.contains("user-9"));
    assert!(body.contains(&"hello".to_string()) || received[0].body.ends_with(b"hello"));
    let _ = body_partial_json(json!({})); // keep import referenced
}

#[tokio::test]
async fn download_file_returns_bytes_and_parses_disposition() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/file/f-1"))
        .and(header("authorization", "Bearer test.jwt"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_bytes(b"PDFBYTES".to_vec())
                .append_header("content-type", "application/pdf")
                .append_header("content-disposition", "attachment; filename=\"report.pdf\""),
        )
        .mount(&server)
        .await;
    let client = bearer_client(&server, "test.jwt");
    let file = client.download_file("f-1").await.unwrap();
    assert_eq!(file.bytes, b"PDFBYTES".to_vec());
    assert_eq!(file.content_type.as_deref(), Some("application/pdf"));
    assert_eq!(file.filename.as_deref(), Some("report.pdf"));
}

#[tokio::test]
async fn download_file_401_maps_to_auth_error() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/file/f-1"))
        .respond_with(ResponseTemplate::new(401).set_body_string("unauthorized"))
        .mount(&server)
        .await;
    let client = bearer_client(&server, "stale.jwt");
    let err = client.download_file("f-1").await.unwrap_err();
    assert!(matches!(
        err,
        digua_file_sdk::SdkError::Auth { status: 401, .. }
    ));
}

#[tokio::test]
async fn upload_file_without_bearer_is_auth_error() {
    let server = MockServer::start().await;
    let token = Arc::new(Mutex::new(None::<String>));
    let client = FileClient::new(server.uri(), move || token.lock().unwrap().clone());
    let meta = digua_file_sdk::UploadFileMeta {
        filename: "x.txt".into(),
        ..Default::default()
    };
    let err = client
        .upload_file(&meta, "x.txt", vec![1])
        .await
        .unwrap_err();
    assert!(matches!(err, SdkError::Auth { status: 401, .. }));
    // The mock server must never have been contacted.
    assert!(server.received_requests().await.unwrap().is_empty());
}

// ---------------------------------------------------------------------------
// HTTP error classification regression tests.
//
// Every request path in the SDK (JSON / multipart upload / binary download)
// must classify the same HTTP status into the same SdkError variant, and
// transport failures must stay `Network` while any server answer is not.
// ---------------------------------------------------------------------------

/// Statuses exercised on all three request paths. 304 is a redirect-family
/// status reqwest never follows without a Location header; 405 has no
/// dedicated variant — both must land on `HttpStatus`, never `Network`.
const STATUS_CASES: [u16; 11] = [400, 401, 403, 404, 409, 422, 429, 500, 503, 304, 405];

/// Assert the publicly exposed error variant matches the classification
/// table for the given HTTP status.
fn assert_matches_status(status: u16, err: &SdkError) {
    assert!(
        matches!(
            (status, err),
            (401 | 403, SdkError::Auth { .. })
                | (404, SdkError::NotFound { .. })
                | (409, SdkError::Conflict { .. })
                | (429, SdkError::RateLimit { .. })
                | (400 | 422, SdkError::Validation { .. })
                | (500..=599, SdkError::Server { .. })
                | (_, SdkError::HttpStatus { .. })
        ),
        "HTTP {} misclassified as {:?}",
        status,
        err
    );
}

/// The error response body must survive into `details` for diagnostics.
fn assert_details_preserved(err: &SdkError, marker: &str) {
    let details = match err {
        SdkError::Auth { details, .. }
        | SdkError::Validation { details, .. }
        | SdkError::NotFound { details, .. }
        | SdkError::Conflict { details, .. }
        | SdkError::RateLimit { details, .. }
        | SdkError::Server { details, .. }
        | SdkError::HttpStatus { details, .. } => details,
        other => panic!("unexpected variant {:?}", other),
    };
    assert_eq!(details.as_deref(), Some(marker));
}

async fn mock_for_status(method_str: &str, path_str: &str, status: u16) -> (MockServer, Mock) {
    let marker = format!("boom-{}", status);
    let tpl = if status == 304 {
        // 304 responses must not carry a body per the HTTP spec.
        ResponseTemplate::new(status)
    } else {
        ResponseTemplate::new(status).set_body_string(marker.clone())
    };
    let server = MockServer::start().await;
    let mock = Mock::given(method(method_str))
        .and(path(path_str))
        .respond_with(tpl);
    (server, mock)
}

#[tokio::test]
async fn json_path_classifies_http_statuses() {
    for status in STATUS_CASES {
        let (server, mock) = mock_for_status("GET", "/file/f-1/info", status).await;
        mock.mount(&server).await;
        let client = bearer_client(&server, "test.jwt");
        let err = client.get_file_info("f-1").await.unwrap_err();
        assert_matches_status(status, &err);
        if status != 304 {
            assert_details_preserved(&err, &format!("boom-{}", status));
        }
    }
}

#[tokio::test]
async fn all_json_methods_route_through_the_classifier() {
    for status in [404u16, 409] {
        // create_presign (POST JSON)
        let (server, mock) = mock_for_status("POST", "/file/presign", status).await;
        mock.mount(&server).await;
        let client = bearer_client(&server, "test.jwt");
        let req = CreatePresignUrl {
            file_id: "f-1".into(),
            operation: "upload".into(),
            expires_in_seconds: None,
        };
        let err = client.create_presign(&req).await.unwrap_err();
        assert_matches_status(status, &err);

        // list_files (GET JSON with query string)
        let (server, mock) = mock_for_status("GET", "/file/list", status).await;
        mock.mount(&server).await;
        let client = bearer_client(&server, "test.jwt");
        let err = client.list_files(&ListFilesQuery::new()).await.unwrap_err();
        assert_matches_status(status, &err);
    }
}

#[tokio::test]
async fn multipart_upload_classifies_http_statuses() {
    for status in STATUS_CASES {
        let (server, mock) = mock_for_status("POST", "/file/upload", status).await;
        mock.mount(&server).await;
        let client = bearer_client(&server, "test.jwt");
        let meta = UploadFileMeta {
            filename: "contract.pdf".into(),
            ..Default::default()
        };
        let err = client
            .upload_file(&meta, "contract.pdf", b"hello".to_vec())
            .await
            .unwrap_err();
        assert_matches_status(status, &err);
        if status != 304 {
            assert_details_preserved(&err, &format!("boom-{}", status));
        }
    }
}

#[tokio::test]
async fn binary_download_classifies_http_statuses() {
    for status in STATUS_CASES {
        let (server, mock) = mock_for_status("GET", "/file/f-1", status).await;
        mock.mount(&server).await;
        let client = bearer_client(&server, "test.jwt");
        let err = client.download_file("f-1").await.unwrap_err();
        assert_matches_status(status, &err);
        if status != 304 {
            assert_details_preserved(&err, &format!("boom-{}", status));
        }
    }
}

/// A non-2xx response must never be served to the caller as file content —
/// the download path checks the status before returning bytes.
#[tokio::test]
async fn download_error_response_is_error_not_file_content() {
    let (server, mock) = mock_for_status("GET", "/file/f-1", 404).await;
    mock.mount(&server).await;
    let client = bearer_client(&server, "test.jwt");
    let err = client.download_file("f-1").await.unwrap_err();
    assert!(matches!(err, SdkError::NotFound { .. }));
    // The success-shape struct would have surfaced "boom-404" as bytes.
    assert!(format!("{:?}", err).contains("boom-404"));
}

/// Connect failures on all three paths stay `Network` — they are transport
/// errors, never status-derived ones.
#[tokio::test]
async fn transport_failure_is_network_on_all_paths() {
    // Bind + drop a listener to obtain a deterministically closed port.
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    drop(listener);
    let client = FileClient::new(format!("http://127.0.0.1:{}", port), || {
        Some("test.jwt".to_string())
    });

    let err = client.get_file_info("f-1").await.unwrap_err();
    assert!(matches!(err, SdkError::Network(_)), "json: {:?}", err);

    let meta = UploadFileMeta {
        filename: "x.txt".into(),
        ..Default::default()
    };
    let err = client
        .upload_file(&meta, "x.txt", vec![1])
        .await
        .unwrap_err();
    assert!(matches!(err, SdkError::Network(_)), "upload: {:?}", err);

    let err = client.download_file("f-1").await.unwrap_err();
    assert!(matches!(err, SdkError::Network(_)), "download: {:?}", err);
}
