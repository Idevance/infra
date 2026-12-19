//! HTTP-01 v0.3 §13：公共 vocabulary re-export 的编译期锁定。
//!
//! 下游（以及本测试，作为"下游消费者"替身）必须能够**仅依赖本 crate**
//! 命名 `http`/`bytes`/`futures-core` 的公共类型；类型恒等由签名级断言
//! 保证（别名必须就是 re-export 的类型，而非包装）。

use idevance_http_client::{
    collect_error_body, Bytes, CollectedErrorBody, HeaderMap, HeaderName, HeaderValue,
    HttpByteStream, HttpRequestOptions, HttpStreamResponse, MultipartForm, MultipartPart, SdkError,
    Stream,
};
use std::pin::Pin;

/// 类型恒等断言：`HttpByteStream` 必须恰为用 re-export `Stream`/`Bytes`
/// 与 `SdkError` 表达的类型（不同类型则编译失败）。
#[allow(dead_code)]
fn assert_stream_alias_identity(
    s: HttpByteStream,
) -> Pin<Box<dyn Stream<Item = Result<Bytes, SdkError>> + Send + 'static>> {
    s
}

#[test]
fn public_vocabulary_types_are_nameable_without_direct_deps() {
    // http vocabulary
    let mut map = HeaderMap::new();
    let name = HeaderName::from_static("x-test");
    let value = HeaderValue::from_static("v");
    map.insert(name, value);

    // bytes vocabulary
    let payload = Bytes::from_static(b"\x00\xff");

    // 请求选项/响应/表单模型
    let _options = HttpRequestOptions {
        headers: HeaderMap::new(),
    };
    let _options_default = HttpRequestOptions::default();
    let _form = MultipartForm::default();
    let _part = MultipartPart {
        name: String::new(),
        filename: None,
        content_type: None,
        body: payload.clone(),
    };

    // 响应类型的字段即公共 vocabulary 类型
    let resp_bytes = idevance_http_client::HttpBytesResponse {
        status: 200,
        headers: HeaderMap::new(),
        body: payload,
    };
    let _: &HeaderMap = &resp_bytes.headers;

    // 常量可访问（流错误规范文本）
    assert!(!SdkError::Unsupported { capability: "x" }
        .to_string()
        .is_empty());
}

/// `collect_error_body` 的规范签名：`(HttpByteStream, usize) ->
/// Result<CollectedErrorBody, SdkError>`——签名漂移将导致编译失败。
#[allow(dead_code)]
async fn assert_collect_signature(s: HttpByteStream, limit: usize) -> CollectedErrorBody {
    collect_error_body(s, limit).await.expect("collect ok")
}

/// 流式响应类型的字段即公共 vocabulary 类型（构造漂移将导致编译失败）。
#[allow(dead_code)]
fn assert_stream_response_shape(
    status: u16,
    headers: HeaderMap,
    body: HttpByteStream,
) -> HttpStreamResponse {
    HttpStreamResponse {
        status,
        headers,
        body,
    }
}
