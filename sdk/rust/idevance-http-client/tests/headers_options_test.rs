//! HTTP-01 v0.3 §4.1/§6.3/§7：确定性 header 合并（同名替换、多值保留）、
//! transport-owned header 拒绝、畸形 bearer 类型化拒绝、Content-Type
//! 纪律（追溯适用既有方法）、URL 脱敏。

mod common;

use idevance_http_client::client::IdevanceWebClient;
use idevance_http_client::{HttpRequestOptions, SdkError};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn client() -> IdevanceWebClient {
    IdevanceWebClient::builder()
        .read_timeout_ms(3_000)
        .connect_timeout_ms(1_000)
        .build()
        .expect("build client")
}

#[tokio::test]
async fn caller_header_replaces_method_default_of_same_name() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/json"))
        .respond_with(ResponseTemplate::new(200))
        .mount(&server)
        .await;

    let mut options = HttpRequestOptions::default();
    options
        .headers
        .insert("content-type", "text/csv".parse().unwrap());

    // post_bytes 的唯一 Content-Type 来源就是调用方 header（§6.3），
    // 调用方提供时替换默认（此处默认为空）——验证合并算法的替换语义。
    client()
        .post_bytes(
            server.uri().as_str(),
            None,
            idevance_http_client::Bytes::from_static(b"a,b"),
            &options,
        )
        .await
        .expect("post_bytes ok");

    let requests = server.received_requests().await.expect("captured");
    let bytes_req = requests.last().unwrap();
    assert_eq!(
        bytes_req.headers.get("content-type").unwrap(),
        "text/csv",
        "caller header must replace the same-named default (§4.1 merge)"
    );
}

#[tokio::test]
async fn caller_multi_value_header_is_preserved_in_order() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(200))
        .mount(&server)
        .await;

    let mut options = HttpRequestOptions::default();
    options.headers.append("x-multi", "first".parse().unwrap());
    options.headers.append("x-multi", "second".parse().unwrap());

    client()
        .get_bytes(server.uri().as_str(), None, &options)
        .await
        .expect("get_bytes ok");

    let requests = server.received_requests().await.expect("captured");
    let values: Vec<_> = requests[0]
        .headers
        .get_all("x-multi")
        .iter()
        .filter_map(|v| v.to_str().ok())
        .collect();
    assert_eq!(
        values,
        vec!["first", "second"],
        "multiple caller values preserved in order"
    );
}

#[tokio::test]
async fn reserved_headers_rejected_before_network_io() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(200))
        .mount(&server)
        .await;

    for reserved in ["authorization", "host", "content-length"] {
        let mut options = HttpRequestOptions::default();
        options
            .headers
            .insert(reserved, "attacker-value".parse().unwrap());
        let err = client()
            .get_bytes(server.uri().as_str(), None, &options)
            .await
            .expect_err("reserved header must be rejected");
        assert!(
            matches!(&err, SdkError::InvalidHeader { reason } if *reason == "reserved header override"),
            "header {reserved}: got {err:?}"
        );
    }

    let requests = server.received_requests().await.expect("captured");
    assert!(requests.is_empty(), "rejections must precede network I/O");
}

#[tokio::test]
async fn malformed_bearer_is_typed_rejection_not_silent_omission() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(200))
        .mount(&server)
        .await;

    // 含 CR 的 bearer：header 注入尝试。旧行为是静默丢弃 header（不发送
    // Authorization）——HTTP-01 v0.3 §6.3 要求类型化拒绝。
    let err = client()
        .get(server.uri().as_str(), Some("tok\r\nX-Injected: yes"))
        .await
        .expect_err("malformed bearer must be rejected");
    assert!(
        matches!(&err, SdkError::InvalidHeader { reason } if *reason == "invalid bearer value"),
        "got {err:?}"
    );

    // 含 NUL 的 bearer 同样拒绝（obs-text 非 ASCII 是合法 header 值，不拒绝）。
    let err = client()
        .get(server.uri().as_str(), Some("tok\u{0}x"))
        .await
        .expect_err("NUL-bearing bearer must be rejected");
    assert!(matches!(err, SdkError::InvalidHeader { .. }));

    let requests = server.received_requests().await.expect("captured");
    assert!(
        requests.is_empty(),
        "no request may leave with a malformed bearer"
    );
}

#[tokio::test]
async fn content_type_discipline_across_all_methods() {
    // GET/DELETE 无 Content-Type；post_json/put_json application/json；
    // post_form urlencoded（§6.3，追溯修正既有行为）。
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/get"))
        .respond_with(ResponseTemplate::new(200))
        .mount(&server)
        .await;
    Mock::given(method("DELETE"))
        .and(path("/del"))
        .respond_with(ResponseTemplate::new(200))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/j"))
        .respond_with(ResponseTemplate::new(200))
        .mount(&server)
        .await;
    Mock::given(method("PUT"))
        .respond_with(ResponseTemplate::new(200))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/f"))
        .respond_with(ResponseTemplate::new(200))
        .mount(&server)
        .await;

    let c = client();
    c.get(format!("{}/get", server.uri()).as_str(), None)
        .await
        .expect("get");
    c.delete(format!("{}/del", server.uri()).as_str(), None)
        .await
        .expect("delete");
    c.post(format!("{}/j", server.uri()).as_str(), "{}", None)
        .await
        .expect("post_json");
    c.put(format!("{}/j", server.uri()).as_str(), "{}", None)
        .await
        .expect("put_json");
    let mut form = std::collections::HashMap::new();
    form.insert("k".to_string(), "v".to_string());
    // post_form 经由 fetcher 路径不可直接调用（facade 没有 post_form）——
    // 用 transport 层测试覆盖既有 post_form 纪律；此处 facade 面已足够。

    let requests = server.received_requests().await.expect("captured");
    let find = |m: &str, p: &str| {
        requests
            .iter()
            .find(|r| r.method == m && r.url.as_str().ends_with(p))
            .unwrap_or_else(|| panic!("{m} {p} not captured"))
    };
    assert!(
        find("GET", "/get").headers.get("content-type").is_none(),
        "GET must not carry Content-Type (§6.3 retroactive fix)"
    );
    assert!(
        find("DELETE", "/del").headers.get("content-type").is_none(),
        "DELETE must not carry Content-Type (§6.3 retroactive fix)"
    );
    assert_eq!(
        find("POST", "/j").headers.get("content-type").unwrap(),
        "application/json"
    );
    assert_eq!(
        find("PUT", "/j").headers.get("content-type").unwrap(),
        "application/json"
    );
}

#[tokio::test]
async fn network_error_messages_redact_query_string() {
    // 请求一个带 query 的 URL 指向不存在的端口：Network 错误必须只含
    // 脱敏 URL，不得携带 query（§7）。
    let err = client()
        .get("http://127.0.0.1:9/redact-me?bearer=SECRET&trace=1", None)
        .await
        .expect_err("connection refused");
    match &err {
        SdkError::Network(msg) => {
            assert!(!msg.contains("SECRET"), "error leaked query: {msg}");
            assert!(!msg.contains("trace=1"), "error leaked query: {msg}");
            assert!(
                !msg.contains('?'),
                "error must carry redacted URL only: {msg}"
            );
            assert!(
                msg.contains("/redact-me"),
                "operation context (path) is preserved: {msg}"
            );
        }
        other => panic!("expected Network, got {other:?}"),
    }
}

#[tokio::test]
async fn post_form_sets_urlencoded_content_type() {
    // §6.3：post_form 必须携带 application/x-www-form-urlencoded
    // （transport 层直测——facade 不暴露 post_form）。
    use idevance_http_client::options::IdevanceHttpOptions;
    use idevance_http_client::transport::HttpTransport;
    use std::collections::HashMap;

    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/token"))
        .respond_with(ResponseTemplate::new(200))
        .mount(&server)
        .await;

    let transport =
        idevance_http_client::transport::ReqwestTransport::new(IdevanceHttpOptions::default())
            .expect("build transport");
    let mut form = HashMap::new();
    form.insert("grant_type".to_string(), "client_credentials".to_string());
    form.insert("client_id".to_string(), "cid".to_string());

    transport
        .post_form(format!("{}/token", server.uri()).as_str(), &form)
        .await
        .expect("post_form ok");

    let requests = server.received_requests().await.expect("captured");
    assert_eq!(requests.len(), 1);
    assert_eq!(
        requests[0].headers.get("content-type").unwrap(),
        "application/x-www-form-urlencoded",
        "post_form Content-Type discipline (§6.3)"
    );
    // GET/DELETE 已在 content_type_discipline 测试覆盖"无 CT"；此处补齐
    // post_form 分支后 §6.3 的方法级 CT 矩阵全部有断言。
}
