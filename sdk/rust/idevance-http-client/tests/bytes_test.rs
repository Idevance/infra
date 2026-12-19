//! HTTP-01 v0.3 §9-1/§9-4：bytes GET/POST 保留任意（含非 UTF-8）字节；
//! status 与响应 header 全保留；post_bytes 的 Content-Type 纪律（§6.3）。

mod common;

use idevance_http_client::client::IdevanceWebClient;
use idevance_http_client::{Bytes, HttpRequestOptions, SdkError};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn client() -> IdevanceWebClient {
    IdevanceWebClient::builder()
        .read_timeout_ms(5_000)
        .connect_timeout_ms(2_000)
        .build()
        .expect("build client")
}

/// 非 UTF-8 探针字节（非法 UTF-8 序列 + 0x00 + 高位字节）。
const BINARY: &[u8] = &[0xFF, 0x00, 0xC3, 0x28, 0x80, 0xFE, 0x7F, 0x00, 0x01];

#[tokio::test]
async fn get_bytes_preserves_arbitrary_bytes_status_and_headers() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/blob"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("Content-Type", "application/octet-stream")
                .insert_header("ETag", "\"abc123\"")
                .set_body_bytes(Vec::from(BINARY)),
        )
        .mount(&server)
        .await;

    let resp = client()
        .get_bytes(
            &format!("{}/blob", server.uri()),
            None,
            &HttpRequestOptions::default(),
        )
        .await
        .expect("get_bytes ok");

    assert_eq!(resp.status, 200);
    assert_eq!(
        resp.body.as_ref(),
        BINARY,
        "non-UTF-8 bytes must be byte-exact"
    );
    assert_eq!(
        resp.headers.get("content-type").unwrap(),
        "application/octet-stream"
    );
    assert_eq!(resp.headers.get("etag").unwrap(), "\"abc123\"");
}

#[tokio::test]
async fn get_bytes_returns_non_2xx_at_transport_boundary_without_classification() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(500).set_body_bytes(b"boom".to_vec()))
        .mount(&server)
        .await;

    // HTTP-01 v0.3 §6.1：完整响应（含非 2xx）在 transport 边界以 status +
    // body 返回；状态分类是 SDK 层（classify_status_error）职责。
    let resp = client()
        .get_bytes(server.uri().as_str(), None, &HttpRequestOptions::default())
        .await
        .expect("transport must return completed response");
    assert_eq!(resp.status, 500);
    assert_eq!(resp.body.as_ref(), b"boom");
}

#[tokio::test]
async fn post_bytes_sends_exact_bytes_with_caller_content_type() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(200))
        .mount(&server)
        .await;

    let mut options = HttpRequestOptions::default();
    options
        .headers
        .insert("content-type", "application/octet-stream".parse().unwrap());

    client()
        .post_bytes(
            server.uri().as_str(),
            None,
            Bytes::from_static(BINARY),
            &options,
        )
        .await
        .expect("post_bytes ok");

    let requests = server.received_requests().await.expect("captured requests");
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].body.as_slice(), BINARY);
    let ct = requests[0]
        .headers
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .expect("caller content-type present");
    assert_eq!(ct, "application/octet-stream");
}

#[tokio::test]
async fn post_bytes_without_explicit_content_type_sends_no_content_type() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(200))
        .mount(&server)
        .await;

    client()
        .post_bytes(
            server.uri().as_str(),
            None,
            Bytes::from_static(b"raw-bytes"),
            &HttpRequestOptions::default(),
        )
        .await
        .expect("post_bytes ok");

    let requests = server.received_requests().await.expect("captured requests");
    assert_eq!(requests.len(), 1);
    assert!(
        requests[0].headers.get("content-type").is_none(),
        "HTTP-01 v0.3 §6.3: post_bytes without caller Content-Type must not carry one"
    );
}

#[tokio::test]
async fn bearer_and_custom_headers_propagate_on_bytes_ops() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(vec![1, 2, 3]))
        .mount(&server)
        .await;

    let mut options = HttpRequestOptions::default();
    options.headers.insert("x-trace", "t-42".parse().unwrap());

    let resp = client()
        .get_bytes(server.uri().as_str(), Some("tok-1"), &options)
        .await
        .expect("get_bytes ok");
    assert_eq!(resp.body.as_ref(), &[1, 2, 3]);

    let requests = server.received_requests().await.expect("captured");
    assert_eq!(
        requests[0].headers.get("authorization").unwrap(),
        "Bearer tok-1"
    );
    assert_eq!(requests[0].headers.get("x-trace").unwrap(), "t-42");
}

#[tokio::test]
async fn bytes_ops_surface_transport_failure_as_network_error() {
    // 连接一个不可能有服务的端口 → 连接失败必须以 Network 浮出，
    // 绝不是 HTTP 状态错误（v0.3 §6.1）。
    let err = client()
        .get_bytes(
            "http://127.0.0.1:9/never",
            None,
            &HttpRequestOptions::default(),
        )
        .await
        .expect_err("connection refused");
    match err {
        SdkError::Network(_) => {}
        other => panic!("expected Network, got {other:?}"),
    }
}
