//! HTTP-01 v0.3 §9-5/§9-6/§10.2：multipart 重复字段/filename/per-part
//! Content-Type；encoder 生成的 boundary 与 body 匹配；元数据校验与
//! owned Content-Type 拒绝均发生在网络 I/O 之前。

mod common;

use idevance_http_client::client::IdevanceWebClient;
use idevance_http_client::{Bytes, HttpRequestOptions, MultipartForm, MultipartPart, SdkError};
use wiremock::matchers::method;
use wiremock::{Mock, MockServer, ResponseTemplate};

fn client() -> IdevanceWebClient {
    IdevanceWebClient::builder()
        .read_timeout_ms(5_000)
        .connect_timeout_ms(2_000)
        .build()
        .expect("build client")
}

fn form() -> MultipartForm {
    MultipartForm {
        parts: vec![
            // 文本字段：无 filename、无 content_type、UTF-8 字节
            MultipartPart {
                name: "note".into(),
                filename: None,
                content_type: None,
                body: Bytes::from_static("hello multipart".as_bytes()),
            },
            // 同名字段重复：两个 tag（顺序保留）
            MultipartPart {
                name: "tag".into(),
                filename: None,
                content_type: None,
                body: Bytes::from_static("first".as_bytes()),
            },
            MultipartPart {
                name: "tag".into(),
                filename: None,
                content_type: None,
                body: Bytes::from_static("second".as_bytes()),
            },
            // 带 filename 与 per-part Content-Type 的文件 part
            MultipartPart {
                name: "upload".into(),
                filename: Some("a.bin".into()),
                content_type: Some("application/octet-stream".into()),
                body: Bytes::copy_from_slice(&[0x00, 0xFF, 0x10]),
            },
            // 只有 filename、无 content type
            MultipartPart {
                name: "doc".into(),
                filename: Some("b.txt".into()),
                content_type: None,
                body: Bytes::from_static("text file body".as_bytes()),
            },
        ],
    }
}

#[tokio::test]
async fn multipart_preserves_repeated_names_order_filenames_and_part_content_types() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(200))
        .mount(&server)
        .await;

    client()
        .post_multipart(
            server.uri().as_str(),
            None,
            form(),
            &HttpRequestOptions::default(),
        )
        .await
        .expect("post_multipart ok");

    let requests = server.received_requests().await.expect("captured");
    assert_eq!(requests.len(), 1);
    let req = &requests[0];
    let ct = req
        .headers
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .expect("multipart content-type")
        .to_string();
    assert!(ct.starts_with("multipart/form-data"), "got {ct}");
    let boundary = ct
        .split("boundary=")
        .nth(1)
        .expect("boundary present")
        .to_string();
    assert!(!boundary.is_empty());

    let body: &[u8] = &req.body;
    let body_text = String::from_utf8_lossy(body);

    // boundary 生成且与 body 完全匹配
    assert!(
        body_text.contains(&format!("--{boundary}")),
        "body must use the header boundary"
    );
    assert!(body_text.trim_end().ends_with(&format!("--{boundary}--")));

    // 顺序：note → tag first → tag second → upload → doc
    let note = body_text.find("name=\"note\"").expect("note part");
    let tag1 = body_text.find("name=\"tag\"").expect("tag1");
    let first = body_text.find("first").expect("tag value 1");
    let second = body_text.find("second").expect("tag value 2");
    let upload = body_text.find("name=\"upload\"").expect("upload part");
    let doc = body_text.find("name=\"doc\"").expect("doc part");
    assert!(note < tag1, "field order must be wire order");
    assert!(tag1 < upload);
    assert!(upload < doc);
    assert!(first < second, "repeated tag values keep insertion order");

    // filename 与 per-part content type 保留
    assert!(body_text.contains("filename=\"a.bin\""));
    assert!(body_text.contains("filename=\"b.txt\""));
    assert!(body_text.contains("application/octet-stream"));

    // 二进制 part 字节精确保留（multipart 内嵌 0x00/0xFF）
    assert!(body.windows(3).any(|w| w == [0x00, 0xFF, 0x10]));
}

#[tokio::test]
async fn multipart_rejects_caller_content_type_before_network_io() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(200))
        .mount(&server)
        .await;

    let mut options = HttpRequestOptions::default();
    options.headers.insert(
        "content-type",
        "multipart/form-data; boundary=fake".parse().unwrap(),
    );

    let err = client()
        .post_multipart(server.uri().as_str(), None, form(), &options)
        .await
        .expect_err("multipart Content-Type is transport-owned");
    match err {
        SdkError::InvalidHeader { reason } => {
            assert!(reason.contains("content-type"), "reason: {reason}");
        }
        other => panic!("expected InvalidHeader, got {other:?}"),
    }
    let requests = server.received_requests().await.expect("captured");
    assert!(
        requests.is_empty(),
        "no network I/O may happen after rejection"
    );
}

#[tokio::test]
async fn multipart_metadata_validation_fails_before_network_io() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(200))
        .mount(&server)
        .await;

    let bad_forms: Vec<MultipartForm> = [
        // 非法 part name：空白 / 引号 / 非 ASCII / 空 / 控制字符
        vec![("a b", None, None)],
        vec![("a\"b", None, None)],
        vec![("名", None, None)],
        vec![("", None, None)],
        vec![("a\nb", None, None)],
        // 非法 filename：路径成分 / 控制字符 / . / ..
        vec![("f", Some("../secret"), None)],
        vec![("f", Some("a/b"), None)],
        vec![("f", Some("a\\b"), None)],
        vec![("f", Some("."), None)],
        vec![("f", Some(".."), None)],
        vec![("f", Some("a\nb"), None)],
        // 非法 content type：非 MIME / 控制字符 / 空段
        vec![("f", None, Some("not-a-mime"))],
        vec![("f", None, Some("text/plain\r\n"))],
        vec![("f", None, Some("text/"))],
    ]
    .iter()
    .map(|parts| {
        let parts = parts
            .iter()
            .map(|(name, filename, ct)| MultipartPart {
                name: (*name).to_string(),
                filename: filename.map(str::to_string),
                content_type: ct.map(str::to_string),
                body: Bytes::from_static(b"x"),
            })
            .collect();
        MultipartForm { parts }
    })
    .collect();

    for form in bad_forms {
        let err = client()
            .post_multipart(
                server.uri().as_str(),
                None,
                form,
                &HttpRequestOptions::default(),
            )
            .await
            .expect_err("invalid metadata must be rejected");
        assert!(
            matches!(err, SdkError::InvalidHeader { .. }),
            "expected InvalidHeader, got {err:?}"
        );
    }

    let requests = server.received_requests().await.expect("captured");
    assert!(
        requests.is_empty(),
        "all rejections must precede network I/O"
    );
}

#[tokio::test]
async fn multipart_returns_status_and_headers_of_completed_response() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(
            ResponseTemplate::new(409)
                .insert_header("X-Request-Id", "rid-1")
                .set_body_bytes(b"conflict detail".to_vec()),
        )
        .mount(&server)
        .await;

    let resp = client()
        .post_multipart(
            server.uri().as_str(),
            None,
            form(),
            &HttpRequestOptions::default(),
        )
        .await
        .expect("completed response returned at transport boundary");
    assert_eq!(resp.status, 409);
    assert_eq!(resp.headers.get("x-request-id").unwrap(), "rid-1");
    assert_eq!(resp.body.as_ref(), b"conflict detail");
}
