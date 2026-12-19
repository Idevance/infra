use crate::cache::ServiceTokenCache;
use crate::error::IdevanceHttpError;
use crate::fetcher::ClientCredentialsFetcher;
use crate::headers::HttpRequestOptions;
use crate::multipart::MultipartForm;
use crate::options::IdevanceHttpOptions;
use crate::stream::HttpStreamResponse;
use crate::transport::{HttpBytesResponse, HttpResponse, HttpTransport, ReqwestTransport};
use bytes::Bytes;
use std::sync::Arc;
use std::time::Duration;

#[derive(Clone)]
pub struct IdevanceWebClient {
    transport: Arc<dyn HttpTransport>,
    options: IdevanceHttpOptions,
    cache: ServiceTokenCache,
    fetcher: Arc<ClientCredentialsFetcher>,
    credential: Option<(String, String)>,
    base_url: Option<String>,
}

#[derive(Debug, Default, Clone)]
pub struct Builder {
    pub options: IdevanceHttpOptions,
    pub client_id: Option<String>,
    pub secret_key: Option<String>,
    pub base_url: Option<String>,
}

impl Builder {
    pub fn credential(
        mut self,
        client_id: impl Into<String>,
        secret_key: impl Into<String>,
    ) -> Self {
        self.client_id = Some(client_id.into());
        self.secret_key = Some(secret_key.into());
        self
    }
    pub fn token_endpoint(mut self, url: impl Into<String>) -> Self {
        self.options.token_endpoint = url.into();
        self
    }
    pub fn read_timeout_ms(mut self, ms: u64) -> Self {
        self.options.read_timeout = Duration::from_millis(ms);
        self
    }
    pub fn connect_timeout_ms(mut self, ms: u64) -> Self {
        self.options.connect_timeout = Duration::from_millis(ms);
        self
    }
    pub fn retry_count(mut self, n: u32) -> Self {
        self.options.retry_count = n;
        self
    }
    /// Transport-level opt-in for retrying **every** non-GET request (POST,
    /// PUT, DELETE, …) on transport errors. This is not a claim about HTTP
    /// idempotency semantics: PUT/DELETE are formally idempotent yet still
    /// excluded until this flag is set. Only enable when the caller
    /// guarantees that duplicate submissions are safe for every endpoint
    /// this transport will hit — see [`IdevanceHttpOptions::retry_non_get`].
    pub fn retry_non_get(mut self, yes: bool) -> Self {
        self.options.retry_non_get = yes;
        self
    }
    pub fn base_url(mut self, url: impl Into<String>) -> Self {
        self.base_url = Some(url.into());
        self
    }
    pub fn build(self) -> Result<IdevanceWebClient, IdevanceHttpError> {
        let transport = ReqwestTransport::new(self.options.clone())?;
        let cache = ServiceTokenCache::new(self.options.refresh_skew);
        let fetcher = Arc::new(ClientCredentialsFetcher::new(
            transport.clone(),
            self.options.token_endpoint.clone(),
        ));
        Ok(IdevanceWebClient {
            transport,
            options: self.options,
            cache,
            fetcher,
            credential: self.client_id.zip(self.secret_key),
            base_url: self.base_url,
        })
    }
}

impl IdevanceWebClient {
    pub fn builder() -> Builder {
        Builder::default()
    }

    pub fn with_transport(transport: Arc<dyn HttpTransport>, options: IdevanceHttpOptions) -> Self {
        let cache = ServiceTokenCache::new(options.refresh_skew);
        let fetcher = Arc::new(ClientCredentialsFetcher::new(
            transport.clone(),
            options.token_endpoint.clone(),
        ));
        Self {
            transport,
            options,
            cache,
            fetcher,
            credential: None,
            base_url: None,
        }
    }

    pub fn with_credential(
        mut self,
        client_id: impl Into<String>,
        secret_key: impl Into<String>,
    ) -> Self {
        self.credential = Some((client_id.into(), secret_key.into()));
        self
    }

    pub fn with_base_url(mut self, url: impl Into<String>) -> Self {
        self.base_url = Some(url.into());
        self
    }

    /// Returns the service base URL previously set on the builder, or `None`
    /// if the caller did not provide one. Service SDKs (iam/token/audit/...)
    /// use this to compose full request paths such as
    /// `format!("{}/v1/iam/auth/login", self.base_url().unwrap())`.
    pub fn base_url(&self) -> Option<&str> {
        self.base_url.as_deref()
    }

    pub fn options(&self) -> &IdevanceHttpOptions {
        &self.options
    }

    pub async fn cache_snapshot(&self) -> crate::cache::TokenCacheSnapshot {
        self.cache.snapshot().await
    }

    /// Invalidate the cached client_credentials access token so the next call
    /// refetches it from the token endpoint. Service SDKs invoke this after
    /// observing a 401 to recover from a rotated/expired token.
    ///
    /// No-op when the client was constructed without `credential(...)` or
    /// `with_credential(...)` (Bearer passthrough has no cache entry).
    pub async fn force_refresh(&self) -> Result<(), IdevanceHttpError> {
        if let Some((cid, sk)) = &self.credential {
            self.cache.invalidate(cid, sk).await;
        }
        Ok(())
    }

    async fn resolve_bearer(
        &self,
        explicit: Option<&str>,
    ) -> Result<Option<String>, IdevanceHttpError> {
        if let Some(b) = explicit {
            return Ok(Some(b.to_string()));
        }
        if let Some((cid, sk)) = &self.credential {
            let cid = cid.clone();
            let sk = sk.clone();
            let f = self.fetcher.clone();
            let token = self
                .cache
                .get_or_fetch(&cid, &sk.clone(), || {
                    let cid2 = cid.clone();
                    let sk2 = sk.clone();
                    async move { f.fetch(&cid2, &sk2).await }
                })
                .await?;
            return Ok(Some(token));
        }
        Ok(None)
    }

    pub async fn post(
        &self,
        url: &str,
        json_body: &str,
        bearer: Option<&str>,
    ) -> Result<HttpResponse, IdevanceHttpError> {
        let bearer = self.resolve_bearer(bearer).await?;
        self.transport
            .post_json(url, bearer.as_deref(), json_body)
            .await
    }

    pub async fn get(
        &self,
        url: &str,
        bearer: Option<&str>,
    ) -> Result<HttpResponse, IdevanceHttpError> {
        let bearer = self.resolve_bearer(bearer).await?;
        self.transport.get(url, bearer.as_deref()).await
    }

    pub async fn get_with_bearer(
        &self,
        url: &str,
        bearer: &str,
    ) -> Result<HttpResponse, IdevanceHttpError> {
        self.transport.get(url, Some(bearer)).await
    }

    /// PUT JSON（带可选 bearer）。token-service 管理面的状态端点用。
    pub async fn put(
        &self,
        url: &str,
        json_body: &str,
        bearer: Option<&str>,
    ) -> Result<HttpResponse, IdevanceHttpError> {
        let bearer = self.resolve_bearer(bearer).await?;
        self.transport
            .put_json(url, bearer.as_deref(), json_body)
            .await
    }

    /// DELETE（带可选 bearer）。token-service 管理面的删除端点用。
    pub async fn delete(
        &self,
        url: &str,
        bearer: Option<&str>,
    ) -> Result<HttpResponse, IdevanceHttpError> {
        let bearer = self.resolve_bearer(bearer).await?;
        self.transport.delete(url, bearer.as_deref()).await
    }

    // ==== HTTP-01 v0.3 §5.2/§5.3 facade ====
    //
    // 每个方法恰好调用一次 `resolve_bearer(...)`，随后把解析结果作为
    // `Option<&str>` 传给匹配的 transport 操作；显式 bearer 实参优先于
    // 配置的 Client Credentials 缓存（与既有方法一致）。不在新方法中
    // 复制任何 token-cache 逻辑。

    /// GET 任意字节响应（缓冲完整 body；大文件请用 [`IdevanceWebClient::get_stream`]）。
    pub async fn get_bytes(
        &self,
        url: &str,
        bearer: Option<&str>,
        options: &HttpRequestOptions,
    ) -> Result<HttpBytesResponse, IdevanceHttpError> {
        let bearer = self.resolve_bearer(bearer).await?;
        self.transport
            .get_bytes(url, bearer.as_deref(), options)
            .await
    }

    /// POST 任意字节 body（缓冲完整响应 body）。
    pub async fn post_bytes(
        &self,
        url: &str,
        bearer: Option<&str>,
        body: Bytes,
        options: &HttpRequestOptions,
    ) -> Result<HttpBytesResponse, IdevanceHttpError> {
        let bearer = self.resolve_bearer(bearer).await?;
        self.transport
            .post_bytes(url, bearer.as_deref(), body, options)
            .await
    }

    /// multipart 表单上传（缓冲完整响应 body；boundary 由 transport
    /// encoder 生成）。
    pub async fn post_multipart(
        &self,
        url: &str,
        bearer: Option<&str>,
        form: MultipartForm,
        options: &HttpRequestOptions,
    ) -> Result<HttpBytesResponse, IdevanceHttpError> {
        let bearer = self.resolve_bearer(bearer).await?;
        self.transport
            .post_multipart(url, bearer.as_deref(), form, options)
            .await
    }

    /// 流式 GET：status/header 立即返回，body 所有权转移给调用方；
    /// 绝对 deadline 覆盖整个流生命周期。
    pub async fn get_stream(
        &self,
        url: &str,
        bearer: Option<&str>,
        options: &HttpRequestOptions,
    ) -> Result<HttpStreamResponse, IdevanceHttpError> {
        let bearer = self.resolve_bearer(bearer).await?;
        self.transport
            .get_stream(url, bearer.as_deref(), options)
            .await
    }
}
