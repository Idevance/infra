//! HTTP-01 v0.3 §5.1/§9-10：下游自定义 transport 的默认新方法返回
//! `Unsupported`（而非 `Network`），保持 source compatibility。

use async_trait::async_trait;
use idevance_http_client::client::IdevanceWebClient;
use idevance_http_client::options::IdevanceHttpOptions;
use idevance_http_client::{HttpRequestOptions, MultipartForm, SdkError};
use std::collections::HashMap;
use std::sync::Arc;

/// 仅实现既有 5 个方法的下游 transport（模拟既有第三方实现，不感知
/// HTTP-01 新能力）。
#[derive(Debug, Default)]
struct LegacyTransport;

#[async_trait]
impl idevance_http_client::transport::HttpTransport for LegacyTransport {
    async fn post_form(
        &self,
        _url: &str,
        _form: &HashMap<String, String>,
    ) -> Result<idevance_http_client::HttpResponse, SdkError> {
        Ok(idevance_http_client::HttpResponse {
            status: 200,
            body: "legacy".to_string(),
        })
    }
    async fn post_json(
        &self,
        _url: &str,
        _bearer: Option<&str>,
        _json_body: &str,
    ) -> Result<idevance_http_client::HttpResponse, SdkError> {
        Ok(idevance_http_client::HttpResponse {
            status: 200,
            body: "{}".to_string(),
        })
    }
    async fn get(
        &self,
        _url: &str,
        _bearer: Option<&str>,
    ) -> Result<idevance_http_client::HttpResponse, SdkError> {
        Ok(idevance_http_client::HttpResponse {
            status: 200,
            body: "legacy-get".to_string(),
        })
    }
}

#[tokio::test]
async fn new_capabilities_return_unsupported_not_network() {
    let transport: Arc<dyn idevance_http_client::transport::HttpTransport> =
        Arc::new(LegacyTransport);
    let client = IdevanceWebClient::with_transport(transport, IdevanceHttpOptions::default());

    let options = HttpRequestOptions::default();
    let cases: Vec<(&'static str, SdkError)> = vec![
        (
            "get_bytes",
            client
                .get_bytes("http://legacy/x", None, &options)
                .await
                .expect_err("get_bytes must be Unsupported"),
        ),
        (
            "post_bytes",
            client
                .post_bytes(
                    "http://legacy/x",
                    None,
                    idevance_http_client::Bytes::new(),
                    &options,
                )
                .await
                .expect_err("post_bytes must be Unsupported"),
        ),
        (
            "post_multipart",
            client
                .post_multipart("http://legacy/x", None, MultipartForm::default(), &options)
                .await
                .expect_err("post_multipart must be Unsupported"),
        ),
        (
            "get_stream",
            client
                .get_stream("http://legacy/x", None, &options)
                .await
                .expect_err("get_stream must be Unsupported"),
        ),
    ];

    for (capability, err) in cases {
        match err {
            SdkError::Unsupported { capability: cap } => {
                assert_eq!(
                    cap, capability,
                    "capability name must identify the operation"
                );
            }
            other => panic!("{capability}: expected Unsupported, got {other:?}"),
        }
    }
}

#[tokio::test]
async fn existing_methods_still_work_on_legacy_transport() {
    let transport: Arc<dyn idevance_http_client::transport::HttpTransport> =
        Arc::new(LegacyTransport);
    let client = IdevanceWebClient::with_transport(transport, IdevanceHttpOptions::default());

    let resp = client
        .get("http://legacy/x", None)
        .await
        .expect("legacy get");
    assert_eq!(resp.status, 200);
    assert_eq!(resp.body, "legacy-get");

    let resp = client
        .post("http://legacy/x", "{}", None)
        .await
        .expect("legacy post");
    assert_eq!(resp.status, 200);
}
