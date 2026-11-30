use crate::error::KudiHttpError;
use crate::options::KudiHttpOptions;
use async_trait::async_trait;
use reqwest::header::{HeaderMap, HeaderName, HeaderValue, CONTENT_TYPE};
use reqwest::{Client, StatusCode};
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

#[derive(Debug, Clone)]
pub struct HttpResponse {
    pub status: u16,
    pub body: String,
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
    ) -> Result<HttpResponse, KudiHttpError>;
    async fn post_json(
        &self,
        url: &str,
        bearer: Option<&str>,
        json_body: &str,
    ) -> Result<HttpResponse, KudiHttpError>;
    async fn get(&self, url: &str, bearer: Option<&str>) -> Result<HttpResponse, KudiHttpError>;
    /// PUT JSON（带可选 bearer）。管理面状态更新端点用。
    ///
    /// 默认实现返回 Network 错误——已有（含下游的）transport
    /// 实现不必同步扩展，需要 PUT/DELETE 能力的实现再覆写。
    async fn put_json(
        &self,
        _url: &str,
        _bearer: Option<&str>,
        _json_body: &str,
    ) -> Result<HttpResponse, KudiHttpError> {
        Err(KudiHttpError::Network(
            "put_json not supported by this transport".into(),
        ))
    }
    /// DELETE（带可选 bearer）。管理面删除端点用。默认实现同 put_json。
    async fn delete(
        &self,
        _url: &str,
        _bearer: Option<&str>,
    ) -> Result<HttpResponse, KudiHttpError> {
        Err(KudiHttpError::Network(
            "delete not supported by this transport".into(),
        ))
    }
}

pub struct ReqwestTransport {
    client: Client,
    options: KudiHttpOptions,
}

impl ReqwestTransport {
    pub fn new(options: KudiHttpOptions) -> Result<Arc<Self>, KudiHttpError> {
        crate::ensure_crypto_provider();
        // Mesh-internal transport: never route through a system proxy — a
        // leaked http_proxy env on dev machines would hijack loopback/intranet
        // calls (same recipe as the JWKS clients in iam/api-gateway).
        let client = Client::builder()
            .no_proxy()
            .connect_timeout(options.connect_timeout)
            .timeout(options.read_timeout)
            .user_agent(options.user_agent.clone())
            .build()
            .map_err(|e| KudiHttpError::Network(format!("build reqwest client: {}", e)))?;
        Ok(Arc::new(Self { client, options }))
    }
}

#[async_trait]
impl HttpTransport for ReqwestTransport {
    async fn post_form(
        &self,
        url: &str,
        form: &HashMap<String, String>,
    ) -> Result<HttpResponse, KudiHttpError> {
        self.send_with_retry(
            "POST",
            url,
            None,
            Some(("application/x-www-form-urlencoded", encode_form(form))),
        )
        .await
    }

    async fn post_json(
        &self,
        url: &str,
        bearer: Option<&str>,
        json_body: &str,
    ) -> Result<HttpResponse, KudiHttpError> {
        self.send_with_retry(
            "POST",
            url,
            bearer,
            Some(("application/json", json_body.to_string())),
        )
        .await
    }

    async fn get(&self, url: &str, bearer: Option<&str>) -> Result<HttpResponse, KudiHttpError> {
        self.send_with_retry("GET", url, bearer, None).await
    }

    async fn put_json(
        &self,
        url: &str,
        bearer: Option<&str>,
        json_body: &str,
    ) -> Result<HttpResponse, KudiHttpError> {
        self.send_with_retry(
            "PUT",
            url,
            bearer,
            Some(("application/json", json_body.to_string())),
        )
        .await
    }

    async fn delete(&self, url: &str, bearer: Option<&str>) -> Result<HttpResponse, KudiHttpError> {
        self.send_with_retry("DELETE", url, bearer, None).await
    }
}

impl ReqwestTransport {
    async fn send_with_retry(
        &self,
        method: &str,
        url: &str,
        bearer: Option<&str>,
        body: Option<(&'static str, String)>,
    ) -> Result<HttpResponse, KudiHttpError> {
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
            let mut headers = HeaderMap::new();
            headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
            if let Some(b) = bearer {
                if let Ok(v) = HeaderValue::from_str(&format!("Bearer {}", b)) {
                    headers.insert(HeaderName::from_static("authorization"), v);
                }
            }

            let m = reqwest::Method::from_bytes(method.as_bytes())
                .map_err(|e| KudiHttpError::Network(format!("bad method: {}", e)))?;
            let mut req = self.client.request(m, url).headers(headers);
            if let Some((ct, body_str)) = body.clone() {
                req = req
                    .header(CONTENT_TYPE, HeaderValue::from_static(ct))
                    .body(body_str);
            }

            match req.send().await {
                Ok(resp) => {
                    let status = resp.status();
                    // F-03: a body read failure is a transport failure and
                    // must surface as Network with operation context —
                    // silently substituting an empty string would make the
                    // caller misread a truncated response as an empty body
                    // (e.g. a broken 5xx detail becomes indistinguishable
                    // from an empty error payload).
                    let text = match resp.text().await {
                        Ok(t) => t,
                        Err(e) => {
                            return Err(KudiHttpError::Network(format!(
                                "{} {}: read response body (HTTP {}): {}",
                                method,
                                url,
                                status.as_u16(),
                                e
                            )));
                        }
                    };
                    return Ok(HttpResponse {
                        status: status.as_u16(),
                        body: text,
                    });
                }
                Err(e) if retryable && attempt < self.options.retry_count => {
                    attempt += 1;
                    // reqwest::Error's Display carries only the error kind,
                    // URL and source — never request headers or body, so the
                    // bearer token / credentials are not logged here.
                    tracing::warn!(
                        "request retry {}/{}: {}",
                        attempt,
                        self.options.retry_count,
                        e
                    );
                    // Exponential backoff with overflow-safe math: the
                    // shift is clamped to 16 and u64 saturating multiply
                    // bounds the delay at 100ms * 2^16 = ~1.8h, so any
                    // `retry_count` value is safe (previously
                    // `100 * (1 << attempt)` on u32 could panic in debug
                    // builds for retry_count >= 26).
                    let backoff_ms = 100u64.saturating_mul(1u64 << attempt.min(16));
                    tokio::time::sleep(Duration::from_millis(backoff_ms)).await;
                    continue;
                }
                Err(e) => return Err(KudiHttpError::Network(e.to_string())),
            }
        }
    }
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
