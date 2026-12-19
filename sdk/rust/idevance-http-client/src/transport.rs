use crate::error::IdevanceHttpError;
use crate::headers::{merge_headers, redact_url, reject_owned_headers, HttpRequestOptions};
use crate::multipart::{validate_form, MultipartForm};
use crate::options::IdevanceHttpOptions;
use crate::stream::{DeadlineStream, HttpStreamResponse, REQUEST_TIMED_OUT};
use async_trait::async_trait;
use bytes::Bytes;
use http::HeaderMap;
use reqwest::{Client, StatusCode};
use std::collections::HashMap;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

#[derive(Debug, Clone)]
pub struct HttpResponse {
    pub status: u16,
    pub body: String,
}

/// 二进制响应（HTTP-01 v0.3 §4.2）：status 与响应 header 全保留；body 为
/// re-export 的 `bytes::Bytes`。注意 `get_bytes`/`post_bytes`/`post_multipart`
/// 会缓冲完整响应体——大文件必须走 `get_stream`。
#[derive(Debug, Clone)]
pub struct HttpBytesResponse {
    pub status: u16,
    pub headers: HeaderMap,
    pub body: Bytes,
}

// clippy 1.99 `double_must_use` 误报源于 async-trait 宏展开（生成的 must_use
// 与 Future 自身重复），仅在宏产生点豁免。
#[allow(clippy::double_must_use)]
#[async_trait]
pub trait HttpTransport: Send + Sync {
    async fn post_form(
        &self,
        url: &str,
        form: &HashMap<String, String>,
    ) -> Result<HttpResponse, IdevanceHttpError>;
    async fn post_json(
        &self,
        url: &str,
        bearer: Option<&str>,
        json_body: &str,
    ) -> Result<HttpResponse, IdevanceHttpError>;
    async fn get(&self, url: &str, bearer: Option<&str>)
        -> Result<HttpResponse, IdevanceHttpError>;
    /// PUT JSON（带可选 bearer）。管理面状态更新端点用。
    ///
    /// 默认实现返回 Network 错误——已有（含下游的）transport
    /// 实现不必同步扩展，需要 PUT/DELETE 能力的实现再覆写。
    async fn put_json(
        &self,
        _url: &str,
        _bearer: Option<&str>,
        _json_body: &str,
    ) -> Result<HttpResponse, IdevanceHttpError> {
        Err(IdevanceHttpError::Network(
            "put_json not supported by this transport".into(),
        ))
    }
    /// DELETE（带可选 bearer）。管理面删除端点用。默认实现同 put_json。
    async fn delete(
        &self,
        _url: &str,
        _bearer: Option<&str>,
    ) -> Result<HttpResponse, IdevanceHttpError> {
        Err(IdevanceHttpError::Network(
            "delete not supported by this transport".into(),
        ))
    }

    // ==== HTTP-01 v0.3 §5.2 新增能力（签名规范化）====

    /// GET 任意字节响应。默认实现返回 [`IdevanceHttpError::Unsupported`]，
    /// 保留下游既有实现的 source compatibility；内置 [`ReqwestTransport`]
    /// 覆写全部新方法。
    async fn get_bytes(
        &self,
        _url: &str,
        _bearer: Option<&str>,
        _options: &HttpRequestOptions,
    ) -> Result<HttpBytesResponse, IdevanceHttpError> {
        Err(IdevanceHttpError::Unsupported {
            capability: "get_bytes",
        })
    }

    /// POST 任意字节 body。默认实现返回 [`IdevanceHttpError::Unsupported`]。
    async fn post_bytes(
        &self,
        _url: &str,
        _bearer: Option<&str>,
        _body: Bytes,
        _options: &HttpRequestOptions,
    ) -> Result<HttpBytesResponse, IdevanceHttpError> {
        Err(IdevanceHttpError::Unsupported {
            capability: "post_bytes",
        })
    }

    /// multipart 表单上传（transport-owned 编码器）。默认实现返回
    /// [`IdevanceHttpError::Unsupported`]。
    async fn post_multipart(
        &self,
        _url: &str,
        _bearer: Option<&str>,
        _form: MultipartForm,
        _options: &HttpRequestOptions,
    ) -> Result<HttpBytesResponse, IdevanceHttpError> {
        Err(IdevanceHttpError::Unsupported {
            capability: "post_multipart",
        })
    }

    /// 流式 GET：header 阶段即返回，body 所有权转移给调用方。默认实现
    /// 返回 [`IdevanceHttpError::Unsupported`]。
    async fn get_stream(
        &self,
        _url: &str,
        _bearer: Option<&str>,
        _options: &HttpRequestOptions,
    ) -> Result<HttpStreamResponse, IdevanceHttpError> {
        Err(IdevanceHttpError::Unsupported {
            capability: "get_stream",
        })
    }
}

pub struct ReqwestTransport {
    client: Client,
    options: IdevanceHttpOptions,
}

impl ReqwestTransport {
    pub fn new(options: IdevanceHttpOptions) -> Result<Arc<Self>, IdevanceHttpError> {
        crate::ensure_crypto_provider();
        // Mesh-internal transport: never route through a system proxy — a
        // leaked http_proxy env on dev machines would hijack loopback/intranet
        // calls (same recipe as the JWKS clients in iam/api-gateway).
        let client = Client::builder()
            .no_proxy()
            // Credential-bearing form requests (notably token acquisition) must
            // never be replayed to a redirect target.
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(options.connect_timeout)
            .timeout(options.read_timeout)
            .user_agent(options.user_agent.clone())
            .build()
            .map_err(|e| IdevanceHttpError::Network(format!("build reqwest client: {}", e)))?;
        Ok(Arc::new(Self { client, options }))
    }
}

/// 单次请求的 body 形态。请求级 Content-Type 纪律（HTTP-01 v0.3 §6.3，
/// 追溯适用于既有方法）由此决定：
/// - `None`（GET/DELETE）：无请求 Content-Type；
/// - `Text`（post_json/put_json/post_form）：方法默认值；
/// - `RawBytes`（post_bytes）：仅调用方显式提供的 Content-Type（经合并
///   算法进入 header，§4.1 同名替换），未提供则无；
/// - `Multipart`：仅 encoder 生成的 multipart Content-Type（reqwest 在
///   挂载 form 时自动设置）。
enum RequestBody {
    None,
    Text {
        content_type: &'static str,
        body: String,
    },
    RawBytes(Bytes),
    Multipart(MultipartForm),
}

#[async_trait]
impl HttpTransport for ReqwestTransport {
    async fn post_form(
        &self,
        url: &str,
        form: &HashMap<String, String>,
    ) -> Result<HttpResponse, IdevanceHttpError> {
        let body = RequestBody::Text {
            content_type: "application/x-www-form-urlencoded",
            body: encode_form(form),
        };
        self.collect_text(
            "POST",
            url,
            None,
            HeaderMap::new(),
            &HttpRequestOptions::default(),
            body,
        )
        .await
    }

    async fn post_json(
        &self,
        url: &str,
        bearer: Option<&str>,
        json_body: &str,
    ) -> Result<HttpResponse, IdevanceHttpError> {
        let body = RequestBody::Text {
            content_type: "application/json",
            body: json_body.to_string(),
        };
        self.collect_text(
            "POST",
            url,
            bearer,
            HeaderMap::new(),
            &HttpRequestOptions::default(),
            body,
        )
        .await
    }

    async fn get(
        &self,
        url: &str,
        bearer: Option<&str>,
    ) -> Result<HttpResponse, IdevanceHttpError> {
        self.collect_text(
            "GET",
            url,
            bearer,
            HeaderMap::new(),
            &HttpRequestOptions::default(),
            RequestBody::None,
        )
        .await
    }

    async fn put_json(
        &self,
        url: &str,
        bearer: Option<&str>,
        json_body: &str,
    ) -> Result<HttpResponse, IdevanceHttpError> {
        let body = RequestBody::Text {
            content_type: "application/json",
            body: json_body.to_string(),
        };
        self.collect_text(
            "PUT",
            url,
            bearer,
            HeaderMap::new(),
            &HttpRequestOptions::default(),
            body,
        )
        .await
    }

    async fn delete(
        &self,
        url: &str,
        bearer: Option<&str>,
    ) -> Result<HttpResponse, IdevanceHttpError> {
        self.collect_text(
            "DELETE",
            url,
            bearer,
            HeaderMap::new(),
            &HttpRequestOptions::default(),
            RequestBody::None,
        )
        .await
    }

    async fn get_bytes(
        &self,
        url: &str,
        bearer: Option<&str>,
        options: &HttpRequestOptions,
    ) -> Result<HttpBytesResponse, IdevanceHttpError> {
        let method = "GET";
        let deadline = self.deadline();
        let (_status, response) = self
            .send_response(
                method,
                url,
                bearer,
                HeaderMap::new(),
                options,
                RequestBody::None,
                deadline,
            )
            .await?;
        self.collect_bytes(method, url, deadline, response).await
    }

    async fn post_bytes(
        &self,
        url: &str,
        bearer: Option<&str>,
        body: Bytes,
        options: &HttpRequestOptions,
    ) -> Result<HttpBytesResponse, IdevanceHttpError> {
        let method = "POST";
        let deadline = self.deadline();
        let (_status, response) = self
            .send_response(
                method,
                url,
                bearer,
                HeaderMap::new(),
                options,
                RequestBody::RawBytes(body),
                deadline,
            )
            .await?;
        self.collect_bytes(method, url, deadline, response).await
    }

    async fn post_multipart(
        &self,
        url: &str,
        bearer: Option<&str>,
        form: MultipartForm,
        options: &HttpRequestOptions,
    ) -> Result<HttpBytesResponse, IdevanceHttpError> {
        // 元数据校验在任何网络 I/O 之前完成（HTTP-01 v0.3 §10.2）。
        // multipart 的 Content-Type 属于 transport-owned（§4.1）——调用方
        // 试图提供即拒绝；boundary 与 multipart Content-Type 仅由 encoder
        // 生成。
        reject_owned_headers(&options.headers, true)?;
        validate_form(&form)?;
        let method = "POST";
        let deadline = self.deadline();
        let (_status, response) = self
            .send_response(
                method,
                url,
                bearer,
                HeaderMap::new(),
                options,
                RequestBody::Multipart(form),
                deadline,
            )
            .await?;
        self.collect_bytes(method, url, deadline, response).await
    }

    async fn get_stream(
        &self,
        url: &str,
        bearer: Option<&str>,
        options: &HttpRequestOptions,
    ) -> Result<HttpStreamResponse, IdevanceHttpError> {
        let method = "GET";
        // deadline 在 facade 完成 bearer 解析之后的 transport 入口捕获，
        // 并随响应移交流包装——流生命周期（含调用方 poll 之间的暂停）受
        // 同一 deadline 约束（HTTP-01 v0.3 §6.4）。
        let deadline = self.deadline();
        let (status, response) = self
            .send_response(
                method,
                url,
                bearer,
                HeaderMap::new(),
                options,
                RequestBody::None,
                deadline,
            )
            .await?;
        let headers = response.headers().clone();
        let redacted = redact_url(url);
        let inner: crate::stream::HttpByteStream = Box::pin(RawChunks::new(
            response.bytes_stream(),
            method,
            redacted.clone(),
        ));
        let body = Box::pin(DeadlineStream::new(inner, deadline));
        Ok(HttpStreamResponse {
            status,
            headers,
            body,
        })
    }
}

/// reqwest body 流 → 公共错误模型的适配层。仅负责把 reqwest chunk 错误
/// 映射为脱敏的 [`IdevanceHttpError::Network`]；deadline 语义由外层
/// [`DeadlineStream`] 统一施加。
struct RawChunks<S> {
    inner: Pin<Box<S>>,
    method: &'static str,
    redacted_url: String,
}

impl<S> RawChunks<S>
where
    S: futures_core::Stream<Item = reqwest::Result<Bytes>> + Send + 'static,
{
    fn new(inner: S, method: &'static str, redacted_url: String) -> Self {
        Self {
            inner: Box::pin(inner),
            method,
            redacted_url,
        }
    }
}

impl<S> futures_core::Stream for RawChunks<S>
where
    S: futures_core::Stream<Item = reqwest::Result<Bytes>> + Send + 'static,
{
    type Item = Result<Bytes, IdevanceHttpError>;

    fn poll_next(
        self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Option<Self::Item>> {
        let this = self.get_mut();
        match this.inner.as_mut().poll_next(cx) {
            std::task::Poll::Pending => std::task::Poll::Pending,
            std::task::Poll::Ready(None) => std::task::Poll::Ready(None),
            std::task::Poll::Ready(Some(Ok(chunk))) => std::task::Poll::Ready(Some(Ok(chunk))),
            std::task::Poll::Ready(Some(Err(e))) => {
                // reqwest::Error 的 Display 含完整 URL——剥离后仅保留安全
                // 的操作上下文（method + 脱敏 URL + 错误类别）；header/
                // body 永不进入错误消息（HTTP-01 v0.3 §7）。
                std::task::Poll::Ready(Some(Err(IdevanceHttpError::Network(format!(
                    "{} {}: read stream chunk: {}",
                    this.method,
                    this.redacted_url,
                    e.without_url()
                )))))
            }
        }
    }
}

impl ReqwestTransport {
    fn deadline(&self) -> tokio::time::Instant {
        tokio::time::Instant::now() + self.options.read_timeout
    }

    /// 既有字符串响应路径：发送（含重试与共享 deadline），然后在**同一**
    /// deadline 内读取完整文本 body（v0.3 §6.4：deadline 覆盖到 body 消费
    /// 完成）。
    async fn collect_text(
        &self,
        method: &'static str,
        url: &str,
        bearer: Option<&str>,
        method_default_headers: HeaderMap,
        options: &HttpRequestOptions,
        body: RequestBody,
    ) -> Result<HttpResponse, IdevanceHttpError> {
        let deadline = self.deadline();
        let (status, response) = self
            .send_response(
                method,
                url,
                bearer,
                method_default_headers,
                options,
                body,
                deadline,
            )
            .await?;
        let redacted = redact_url(url);
        // Bound text response memory while consuming chunks. Content-Length is
        // only an early rejection hint; the incremental check is authoritative.
        const MAX_TEXT_RESPONSE_BYTES: usize = 1024 * 1024;
        if response
            .content_length()
            .is_some_and(|length| length > MAX_TEXT_RESPONSE_BYTES as u64)
        {
            return Err(IdevanceHttpError::Network(format!(
                "{} {}: response body exceeds {} byte limit",
                method, redacted, MAX_TEXT_RESPONSE_BYTES
            )));
        }
        let mut collected = Vec::new();
        let read_result = tokio::time::timeout_at(deadline, async {
            let mut response = response;
            while let Some(chunk) = response.chunk().await.map_err(|_| ())? {
                if collected.len().saturating_add(chunk.len()) > MAX_TEXT_RESPONSE_BYTES {
                    return Err(());
                }
                collected.extend_from_slice(&chunk);
            }
            Ok::<(), ()>(())
        })
        .await;
        match read_result {
            Ok(Ok(())) => {}
            Ok(Err(_)) => {
                if tokio::time::Instant::now() >= deadline {
                    return Err(IdevanceHttpError::Network(REQUEST_TIMED_OUT.into()));
                }
                return Err(IdevanceHttpError::Network(format!(
                    "{} {}: read response body failed or exceeded {} byte limit (HTTP {})",
                    method, redacted, MAX_TEXT_RESPONSE_BYTES, status
                )));
            }
            Err(_elapsed) => return Err(IdevanceHttpError::Network(REQUEST_TIMED_OUT.into())),
        }
        // reqwest's `response.text()` (this crate does not enable the
        // `charset` feature) decodes via `String::from_utf8_lossy`: invalid
        // bytes become U+FFFD and no BOM/charset conversion is applied.
        // Keep that exact compatibility inside the 1 MiB bound — `collected`
        // is already capped above, so lossy decoding cannot grow it.
        let text = String::from_utf8_lossy(&collected).into_owned();
        Ok(HttpResponse { status, body: text })
    }

    /// 缓冲字节路径（get_bytes/post_bytes/post_multipart）：在**同一个**
    /// 逻辑操作 deadline 内读取完整 body。
    async fn collect_bytes(
        &self,
        method: &'static str,
        url: &str,
        deadline: tokio::time::Instant,
        response: reqwest::Response,
    ) -> Result<HttpBytesResponse, IdevanceHttpError> {
        let status = response.status().as_u16();
        let headers = response.headers().clone();
        let body = match tokio::time::timeout_at(deadline, response.bytes()).await {
            Ok(Ok(b)) => b,
            Ok(Err(e)) => {
                // 与 collect_text 相同的 deadline 归一化：deadline 已过的
                // 失败统一为规范 timeout 语义。
                if tokio::time::Instant::now() >= deadline {
                    return Err(IdevanceHttpError::Network(REQUEST_TIMED_OUT.into()));
                }
                return Err(IdevanceHttpError::Network(format!(
                    "{} {}: read response body (HTTP {}): {}",
                    method,
                    redact_url(url),
                    status,
                    e.without_url()
                )));
            }
            Err(_elapsed) => {
                return Err(IdevanceHttpError::Network(REQUEST_TIMED_OUT.into()));
            }
        };
        Ok(HttpBytesResponse {
            status,
            headers,
            body,
        })
    }

    /// HTTP-01 v0.3 §6.2/§6.4 统一发送引擎：deadline 内完成"发送 + 等待
    /// 响应头"。GET 按 `retry_count` 重试；非 GET 仅在 transport 级
    /// `retry_non_get` 显式开启时重试（既有语义，v0.3 §6.2 保留）。重试
    /// 与 backoff 共享同一绝对 deadline，不得重置或延长；deadline 在
    /// backoff 期间过期则不再尝试。流式响应一旦把 status/header 交还
    /// 调用方，所有权即转移，本引擎不再重启请求（v0.3 §6.2）。
    #[allow(clippy::too_many_arguments)]
    async fn send_response(
        &self,
        method: &'static str,
        url: &str,
        bearer: Option<&str>,
        method_default_headers: HeaderMap,
        options: &HttpRequestOptions,
        body: RequestBody,
        deadline: tokio::time::Instant,
    ) -> Result<(u16, reqwest::Response), IdevanceHttpError> {
        let redacted = redact_url(url);

        // owned-header 拒绝在任何网络 I/O 之前（v0.3 §4.1）。multipart
        // 的 Content-Type 拒绝已在 post_multipart 的校验阶段完成（其
        // options 校验也走这里：multipart 调用方传 Content-Type 时，
        // Content-Type 不在 owned 列表内——encoder 生成的值在挂载时由
        // reqwest 直接设置，调用方同名值会被 reqwest 覆盖而非叠加；
        // 为符合 §4.1"multipart Content-Type owned"，multipart 路径在
        // 各自入口先做 include_content_type 检查，见 post_multipart）。
        reject_owned_headers(&options.headers, false)?;

        // v0.3 §6.3：Authorization 构造必须拒绝非法 header 值并返回类型
        // 化错误（不得静默丢弃畸形 bearer）。auth 值跨 attempt 不变，
        // 校验与装配一次完成。
        let mut headers = merge_headers(&method_default_headers, &options.headers);
        if let Some(b) = bearer {
            let raw = format!("Bearer {}", b);
            let value = http::HeaderValue::from_str(&raw).map_err(|_| {
                IdevanceHttpError::InvalidHeader {
                    reason: "invalid bearer value",
                }
            })?;
            headers.insert(reqwest::header::AUTHORIZATION, value);
        }

        let m = reqwest::Method::from_bytes(method.as_bytes())
            .map_err(|e| IdevanceHttpError::Network(format!("bad method: {}", e)))?;

        // F-02: automatic retry is GET-only by default. Every non-GET
        // method (POST / PUT / DELETE / …) is retried only after the caller
        // explicitly opted in via `retry_non_get` — a transport-wide
        // statement that re-sending any request on this transport is safe —
        // because a blind retry can duplicate side effects (double token
        // issuance, double submissions) when the first request actually
        // reached the server but the response was lost. The switch is named
        // after the actual behavior (non-GET), not HTTP idempotency.
        let retryable = method == "GET" || self.options.retry_non_get;
        let mut attempt = 0u32;
        loop {
            // deadline 已过：不再发起任何尝试（含第一次）。
            if tokio::time::Instant::now() >= deadline {
                return Err(IdevanceHttpError::Network(REQUEST_TIMED_OUT.into()));
            }

            let mut req = self.client.request(m.clone(), url).headers(headers.clone());
            match &body {
                RequestBody::None => {}
                RequestBody::Text { content_type, body } => {
                    req = req
                        .header(reqwest::header::CONTENT_TYPE, *content_type)
                        .body(body.clone());
                }
                RequestBody::RawBytes(bytes) => {
                    req = req.body(bytes.clone());
                }
                RequestBody::Multipart(form) => {
                    // boundary 与 multipart Content-Type 由 encoder 生成并
                    // 自动挂载；调用方无法提供。Form 不可 Clone，从公共
                    // 模型按次重建（校验已在入口完成）。
                    let converted = to_reqwest_form(form.clone())?;
                    req = req.multipart(converted);
                }
            }

            match tokio::time::timeout_at(deadline, req.send()).await {
                Ok(Ok(resp)) => {
                    let status = resp.status().as_u16();
                    return Ok((status, resp));
                }
                Ok(Err(e)) if retryable && attempt < self.options.retry_count => {
                    attempt += 1;
                    // reqwest::Error 剥离 URL 后的 Display 只含错误类别与
                    // 来源；URL 以脱敏形式单独输出（v0.3 §7：日志与错误
                    // 中的 URL 不得携带 query/fragment；header/body 永不
                    // 打印）。
                    tracing::warn!(
                        "request retry {}/{} ({} {}): {}",
                        attempt,
                        self.options.retry_count,
                        method,
                        redacted,
                        e.without_url()
                    );
                    // Exponential backoff with overflow-safe math（shift
                    // 钳 16、u64 饱和乘），并以剩余 deadline 封顶：backoff
                    // 不得延长逻辑操作的总时长（v0.3 §6.2/§6.4）。
                    let backoff_ms = 100u64.saturating_mul(1u64 << attempt.min(16));
                    let backoff = Duration::from_millis(backoff_ms);
                    let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
                    tokio::time::sleep(backoff.min(remaining)).await;
                    continue;
                }
                Ok(Err(e)) => {
                    // deadline 已过时的 send 失败统一按 deadline 语义输出。
                    if tokio::time::Instant::now() >= deadline {
                        return Err(IdevanceHttpError::Network(REQUEST_TIMED_OUT.into()));
                    }
                    return Err(IdevanceHttpError::Network(format!(
                        "{} {}: send request: {}",
                        method,
                        redacted,
                        e.without_url()
                    )));
                }
                Err(_elapsed) => {
                    return Err(IdevanceHttpError::Network(REQUEST_TIMED_OUT.into()));
                }
            }
        }
    }
}

/// 公共 multipart 模型 → reqwest 内部 encoder 表单。
///
/// 公共 API 不暴露任何 reqwest multipart 类型；boundary 与 multipart
/// Content-Type 完全由 encoder 生成（调用方同名 header 已在校验阶段
/// 拒绝）。
fn to_reqwest_form(form: MultipartForm) -> Result<reqwest::multipart::Form, IdevanceHttpError> {
    let mut out = reqwest::multipart::Form::new();
    for part in form.parts {
        let mut p = reqwest::multipart::Part::bytes(part.body.to_vec());
        if let Some(filename) = &part.filename {
            p = p.file_name(filename.clone());
        }
        if let Some(ct) = &part.content_type {
            p = p
                .mime_str(ct)
                .map_err(|_| IdevanceHttpError::InvalidHeader {
                    reason: "invalid multipart content type",
                })?;
        }
        out = out.part(part.name.clone(), p);
    }
    Ok(out)
}

fn encode_form(form: &HashMap<String, String>) -> String {
    form.iter()
        .map(|(k, v)| format!("{}={}", url_encode(k), url_encode(v)))
        .collect::<Vec<_>>()
        .join("&")
}

fn url_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char)
            }
            _ => out.push_str(&format!("%{:02X}", b)),
        }
    }
    out
}

impl HttpResponse {
    #[allow(dead_code)]
    pub fn is_success(&self) -> bool {
        (200..300).contains(&self.status)
    }
    #[allow(dead_code)]
    pub fn status_kind(&self) -> StatusCode {
        StatusCode::from_u16(self.status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR)
    }
}
