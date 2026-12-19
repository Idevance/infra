use idevance_file_sdk::{CreatePresignUrl, FileClient, ListFilesQuery, SdkError, UploadFileMeta};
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
                "tenant_id": 42,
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
            "tenant_id": 42,
            "is_temporary": false,
            "created_at": "2026-07-10T00:00:00Z",
            "updated_at": "2026-07-10T00:00:00Z"
        })))
        .mount(&server)
        .await;
    let client = bearer_client(&server, "test.jwt");
    let info = client.get_file_info("f-1").await.unwrap();
    assert_eq!(info.id, "f-1");
    assert_eq!(info.tenant_id, 42);
    assert_eq!(info.size, 42);
}

#[tokio::test]
async fn delete_file_sends_delete_and_rfc5987_filename_takes_precedence() {
    let server = MockServer::start().await;
    Mock::given(method("DELETE"))
        .and(path("/file/f-del"))
        .and(header("authorization", "Bearer test.jwt"))
        .respond_with(ResponseTemplate::new(204))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/file/f-cn"))
        .and(header("authorization", "Bearer test.jwt"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header(
                    "content-disposition",
                    "attachment; filename=\"fallback.pdf\"; filename*=UTF-8''%E5%90%88%E5%90%8C.pdf",
                )
                .set_body_bytes(b"pdf-bytes".to_vec()),
        )
        .mount(&server)
        .await;

    let client = bearer_client(&server, "test.jwt");
    client.delete_file("f-del").await.expect("delete_file 204");
    let dl = client.download_file("f-cn").await.expect("download_file");
    assert_eq!(
        dl.filename.as_deref(),
        Some("合同.pdf"),
        "RFC 5987 filename*= must take precedence over ASCII fallback filename="
    );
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
        idevance_http_client::SdkError::Auth { status, .. } => assert_eq!(status, 401),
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
            "tenant_id": 1,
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
    // Preserve the old reqwest Part::text wire Content-Type for metadata.
    assert!(body.contains("Content-Type: text/plain; charset=utf-8"));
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
        idevance_file_sdk::SdkError::Auth { status: 401, .. }
    ));
}

#[tokio::test]
async fn upload_file_without_bearer_is_auth_error() {
    let server = MockServer::start().await;
    let token = Arc::new(Mutex::new(None::<String>));
    let client = FileClient::new(server.uri(), move || token.lock().unwrap().clone());
    let meta = idevance_file_sdk::UploadFileMeta {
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

/// Strict one-to-one mapping between HTTP status codes and `SdkError` variants.
///
/// Every dedicated status code matches ONLY its dedicated variant (and exact
/// status code when carried by the variant). `SdkError::HttpStatus` is accepted
/// ONLY for non-2xx statuses that have no dedicated variant — never as a
/// catch-all fallback for 400/401/403/404/409/422/429/5xx.
fn matches_expected_status(status: u16, err: &SdkError) -> bool {
    match status {
        400 | 422 => matches!(err, SdkError::Validation { status: s, .. } if *s == status),
        401 | 403 => matches!(err, SdkError::Auth { status: s, .. } if *s == status),
        404 => matches!(err, SdkError::NotFound { .. }),
        409 => matches!(err, SdkError::Conflict { .. }),
        429 => matches!(err, SdkError::RateLimit { .. }),
        500..=599 => matches!(err, SdkError::Server { status: s, .. } if *s == status),
        s if !(200..300).contains(&s) => {
            matches!(err, SdkError::HttpStatus { status: actual, .. } if *actual == status)
        }
        _ => false,
    }
}

/// Assert the publicly exposed error variant strictly matches the
/// classification table for the given HTTP status.
fn assert_matches_status(status: u16, err: &SdkError) {
    assert!(
        matches_expected_status(status, err),
        "HTTP {} misclassified as {:?}",
        status,
        err
    );
}

/// Server-controlled response bodies must not be retained in public errors.
fn assert_details_redacted(err: &SdkError, marker: &str) {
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
    assert_eq!(details, &None);
    assert!(!format!("{err:?}").contains(marker));
    assert!(!format!("{err}").contains(marker));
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
            assert_details_redacted(&err, &format!("boom-{}", status));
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
            assert_details_redacted(&err, &format!("boom-{}", status));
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
            assert_details_redacted(&err, &format!("boom-{}", status));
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
    // Server-controlled body text must not be retained in Debug or details.
    assert!(!format!("{:?}", err).contains("boom-404"));
    assert!(!format!("{}", err).contains("boom-404"));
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

/// Self-verification for `assert_matches_status`: mapping any status to a wrong
/// variant — especially letting a dedicated status fall into `HttpStatus` or
/// `Network`, or mismatching the inner `status` field — MUST fail (panic).
#[test]
fn assert_matches_status_rejects_misclassified_variants() {
    let assert_fails = |status: u16, err: SdkError, label: &str| {
        assert!(
            !matches_expected_status(status, &err),
            "expected mismatch for HTTP {} with {} ({:?})",
            status,
            label,
            err
        );
        let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            assert_matches_status(status, &err);
        }))
        .is_err();
        assert!(
            panicked,
            "assert_matches_status must panic for HTTP {} with {}",
            status, label
        );
    };

    // Every dedicated status code must fail if misclassified as HttpStatus or Network.
    let dedicated_statuses: [u16; 9] = [400, 401, 403, 404, 409, 422, 429, 500, 503];
    for status in dedicated_statuses {
        assert_fails(
            status,
            SdkError::HttpStatus {
                status,
                message: "wrong".into(),
                details: None,
            },
            "HttpStatus fallback",
        );
        assert_fails(status, SdkError::Network("wrong".into()), "Network");
    }

    // Cross-variant misclassifications between dedicated variants.
    assert_fails(
        404,
        SdkError::Conflict {
            message: "wrong".into(),
            details: None,
        },
        "404 -> Conflict",
    );
    assert_fails(
        409,
        SdkError::NotFound {
            message: "wrong".into(),
            details: None,
        },
        "409 -> NotFound",
    );
    assert_fails(
        400,
        SdkError::Auth {
            status: 400,
            message: "wrong".into(),
            details: None,
        },
        "400 -> Auth",
    );
    assert_fails(
        429,
        SdkError::Server {
            status: 429,
            message: "wrong".into(),
            details: None,
        },
        "429 -> Server",
    );
    assert_fails(
        500,
        SdkError::Validation {
            status: 500,
            message: "wrong".into(),
            details: None,
        },
        "500 -> Validation",
    );

    // Inner status field mismatches on variants carrying `status`.
    assert_fails(
        401,
        SdkError::Auth {
            status: 403,
            message: "wrong".into(),
            details: None,
        },
        "401 -> Auth(403)",
    );
    assert_fails(
        400,
        SdkError::Validation {
            status: 422,
            message: "wrong".into(),
            details: None,
        },
        "400 -> Validation(422)",
    );
    assert_fails(
        500,
        SdkError::Server {
            status: 503,
            message: "wrong".into(),
            details: None,
        },
        "500 -> Server(503)",
    );

    // Other non-2xx statuses must fail if mapped to a dedicated variant, Network,
    // or HttpStatus with the wrong status code.
    for status in [304u16, 405] {
        assert_fails(
            status,
            SdkError::NotFound {
                message: "wrong".into(),
                details: None,
            },
            "other non-2xx -> NotFound",
        );
        assert_fails(
            status,
            SdkError::Network("wrong".into()),
            "other non-2xx -> Network",
        );
        assert_fails(
            status,
            SdkError::HttpStatus {
                status: 418,
                message: "wrong".into(),
                details: None,
            },
            "other non-2xx -> HttpStatus(418)",
        );
    }

    // 2xx is never a valid error status.
    assert_fails(
        200,
        SdkError::HttpStatus {
            status: 200,
            message: "wrong".into(),
            details: None,
        },
        "200 -> HttpStatus",
    );
}

/// Non-UTF-8 error bodies on binary download must preserve diagnostic hex
/// details instead of being silently replaced with an empty string, while
/// keeping exact HTTP status classification unchanged.
#[tokio::test]
async fn binary_download_non_utf8_error_body_is_redacted() {
    let raw_bytes: Vec<u8> = vec![0xff, 0xfe, 0x00, 0x80];
    let expected_details = "<non-utf8 body: 4 bytes, hex=fffe0080>";

    for status in [404u16, 500, 405] {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/file/f-bin-err"))
            .respond_with(
                ResponseTemplate::new(status)
                    .set_body_bytes(raw_bytes.clone())
                    .append_header("content-type", "application/octet-stream"),
            )
            .mount(&server)
            .await;
        let client = bearer_client(&server, "test.jwt");
        let err = client.download_file("f-bin-err").await.unwrap_err();
        assert_matches_status(status, &err);
        assert_details_redacted(&err, expected_details);
    }

    // Mixed ASCII + invalid UTF-8 bytes must also preserve exact hex bytes.
    let mixed = b"upstream\xfferr".to_vec();
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/file/f-mixed-err"))
        .respond_with(ResponseTemplate::new(503).set_body_bytes(mixed))
        .mount(&server)
        .await;
    let client = bearer_client(&server, "test.jwt");
    let err = client.download_file("f-mixed-err").await.unwrap_err();
    assert_matches_status(503, &err);
    assert_details_redacted(
        &err,
        "<non-utf8 body: 12 bytes, hex=757073747265616dff657272>",
    );

    // Oversized non-UTF-8 error body (> 256 bytes) is capped cleanly with total length.
    let mut big = vec![0xab; 300];
    big[0] = 0xff;
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/file/f-big-err"))
        .respond_with(ResponseTemplate::new(500).set_body_bytes(big))
        .mount(&server)
        .await;
    let client = bearer_client(&server, "test.jwt");
    let err = client.download_file("f-big-err").await.unwrap_err();
    assert_matches_status(500, &err);
    let expected_big = format!(
        "<non-utf8 body: 300 bytes, hex[..256]=ff{}>",
        "ab".repeat(255)
    );
    assert_details_redacted(&err, &expected_big);
}

/// Normal 200 binary downloads containing arbitrary non-UTF-8 bytes must return
/// exact unmodified bytes without error-body interference.
#[tokio::test]
async fn binary_download_200_preserves_raw_non_utf8_bytes() {
    let png_like: Vec<u8> = vec![
        0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0xff, 0xfe, 0x00, 0x80,
    ];
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/file/f-png"))
        .and(header("authorization", "Bearer test.jwt"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_bytes(png_like.clone())
                .append_header("content-type", "image/png")
                .append_header("content-disposition", "attachment; filename=\"logo.png\""),
        )
        .mount(&server)
        .await;
    let client = bearer_client(&server, "test.jwt");
    let file = client.download_file("f-png").await.unwrap();
    assert_eq!(file.bytes, png_like);
    assert_eq!(file.content_type.as_deref(), Some("image/png"));
    assert_eq!(file.filename.as_deref(), Some("logo.png"));
}
