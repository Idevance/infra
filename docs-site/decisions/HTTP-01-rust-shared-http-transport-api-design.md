# HTTP-01: Rust Shared HTTP Transport API Design

- Status: Proposed
- Version: 0.3
- Date: 2026-12-18
- Revision note: v0.3 makes the public Rust API signatures and streaming deadline contract explicit. It preserves the eleven semantic decisions accepted by the Owner for v0.2; the new signature-level details remain subject to HTTP-01 review and explicit acceptance before implementation.
- Related standard: [ADR-009 — Rust SDK HTTP Transport Standard](ADR-009-rust-sdk-http-transport-standard.md)
- Target implementation crate path: `sdk/rust/digua-http-client` (Cargo package: `digua_http_client`)
- First migration consumer: `sdk/rust/file-service-sdk`

## 1. Purpose

Define the public API and compatibility constraints required to make `digua_http_client` the shared HTTP transport for Rust service SDKs, including JSON, arbitrary bytes, multipart upload, and streaming download.

This is an API design proposal only. It does not authorize implementation, dependency changes, SDK migration, or acceptance of ADR-009.

## 2. Audited baseline

The design is based on `main` at `7754d9e562b01df08ca7259bd94aa7419d050bc8`. This proposal retains the existing `digua_*` package identifiers used by the audited baseline; no crate-namespace migration is proposed.

Current observations:

- `HttpTransport` exposes form POST, JSON POST, GET, JSON PUT, and DELETE.
- `HttpResponse` contains only `status: u16` and `body: String`; the reqwest implementation consumes responses through `resp.text()`.
- `KudiWebClient` resolves its existing Client Credentials bearer token before calling the transport. Explicit bearer passthrough is also supported.
- `HttpTransport` is public and can have downstream implementations. Adding required trait methods would be a source-breaking change.
- At the audited baseline, the File SDK package is `digua_file_sdk`; it has a `KudiWebClient` plus a separate `reqwest::Client`. Multipart upload and byte download use the latter.
- File download currently calls `Response::bytes()`, buffering the complete response in memory; it is not streaming.
- The four other service SDK manifests depend on `digua_http_client` without a direct `reqwest` dependency.

## 3. Design principles

1. **One transport implementation:** SDKs must not create their own `reqwest::Client`.
2. **No reqwest leakage:** public SDK APIs must not expose `reqwest::Client`, `reqwest::RequestBuilder`, `reqwest::Response`, or `reqwest::multipart` types.
3. **Preserve existing JSON APIs:** existing methods and `HttpResponse` remain available.
4. **Preserve response metadata:** binary and streaming responses expose status and response headers.
5. **Bound memory:** streaming download must not aggregate the full response body.
6. **Conservative retries:** no automatic retry for multipart or non-replayable bodies. Existing GET/non-GET policy remains unchanged.
7. **Cancellation propagation:** dropping/cancelling the caller's future or stream must stop further response consumption and release the request resources.
8. **Credential lifecycle remains separate:** this work reuses existing bearer resolution and does not implement Service JWT caching, OAuth changes, or automatic 401 recovery.

## 4. Proposed public types

The following is an API-shape proposal, not final source code. Exact crate choices and signatures are subject to review.

### 4.1 Header types

Use the standalone `http` crate's `HeaderMap`, `HeaderName`, and `HeaderValue` as the public header vocabulary. Add an explicit direct dependency and re-export the types from `digua_http_client` so consumers do not need to depend on reqwest.

Request headers are merged into a clone of the transport's default headers using this deterministic algorithm: for each distinct caller-supplied header name, remove every existing value with that name from the cloned defaults, then append every caller-supplied value for that name in the caller map's iteration order. Header names are case-insensitive as defined by `http::HeaderMap`; values for different names are unaffected. The resulting map preserves multiple caller values for a single name and replaces, rather than appends to, defaults of the same name. The transport owns `Authorization`, `Host`, `Content-Length`, and multipart `Content-Type`: callers cannot override these through custom headers. An attempt to set any transport-owned header returns `KudiHttpError::InvalidHeader` before network I/O. The bearer-resolution path alone constructs Authorization. The multipart encoder alone constructs the multipart Content-Type and boundary.

V1 request options are deliberately small and have this conceptual shape:

```rust
#[derive(Debug, Clone, Default)]
pub struct HttpRequestOptions {
    pub headers: http::HeaderMap,
}
```

Callers pass `HttpRequestOptions::default()` when they have no custom headers; the default value contains an empty map. Connect and total request timeout remain client-level configuration in V1; request-level timeout overrides and per-stream idle timeouts are out of scope. This avoids ambiguous precedence between client defaults and individual SDK calls.

### 4.2 Bytes response

Keep the existing string response unchanged and add:

```rust
#[derive(Debug, Clone)]
pub struct HttpBytesResponse {
    pub status: u16,
    pub headers: http::HeaderMap,
    pub body: bytes::Bytes,
}
```

The public `Bytes` type should come from the `bytes` crate and be re-exported by `digua_http_client`.

### 4.3 Streaming response

Add a stream response that transfers ownership of the response body to the caller:

```rust
pub type HttpByteStream =
    std::pin::Pin<Box<dyn futures_core::Stream<Item = Result<bytes::Bytes, KudiHttpError>> + Send + 'static>>;

pub struct HttpStreamResponse {
    pub status: u16,
    pub headers: http::HeaderMap,
    pub body: HttpByteStream,
}
```

The stream is single-consumer. It must preserve chunk order, surface mid-stream read failures as transport errors, and release the underlying response when dropped. It must not silently convert a stream read failure into EOF.

### 4.4 Multipart request model

Do not expose reqwest multipart types. The V1 public representation is:

```rust
#[derive(Debug, Clone, Default)]
pub struct MultipartForm {
    pub parts: Vec<MultipartPart>,
}

#[derive(Debug, Clone)]
pub struct MultipartPart {
    pub name: String,
    pub filename: Option<String>,
    pub content_type: Option<String>,
    pub body: Bytes,
}
```

`parts` order is wire order; repeated `name` values are retained as separate parts. A text field is represented as a part with `filename: None`, `content_type: None`, and UTF-8 bytes in `body`. V1 supports owned in-memory byte parts only. Streaming multipart request bodies are explicitly out of scope.

## 5. Proposed trait and client surface

### 5.1 Compatibility strategy

Keep the current `HttpTransport` methods unchanged. New methods should initially have default implementations returning a dedicated `Unsupported` error, rather than returning `Network`. This keeps existing downstream implementations source-compatible while making unsupported capability distinguishable from an actual transport failure.

The default methods are temporary compatibility behavior; the built-in `ReqwestTransport` must implement all HTTP-01 capabilities.

Add a dedicated `KudiHttpError::Unsupported { capability: &'static str }` (or equivalent stable representation). Do not overload `Network` for unsupported operations.

### 5.2 New transport operations

The following signatures are normative for HTTP-01 v0.3. They use the crate's existing `async_trait` pattern. Request options are borrowed and immutable; request bodies/forms are owned by the call. Each new trait method has a default body returning `Unsupported`, preserving source compatibility for existing downstream implementations. These defaults apply only to new methods; the existing `put_json` and `delete` defaults are not changed by this design.

```rust
use async_trait::async_trait;

#[async_trait]
pub trait HttpTransport: Send + Sync {
    // Existing methods are retained with their current signatures.

    async fn get_bytes(
        &self, url: &str, bearer: Option<&str>, options: &HttpRequestOptions,
    ) -> Result<HttpBytesResponse, KudiHttpError> {
        Err(KudiHttpError::Unsupported { capability: "get_bytes" })
    }

    async fn post_bytes(
        &self, url: &str, bearer: Option<&str>, body: Bytes,
        options: &HttpRequestOptions,
    ) -> Result<HttpBytesResponse, KudiHttpError> {
        Err(KudiHttpError::Unsupported { capability: "post_bytes" })
    }

    async fn post_multipart(
        &self, url: &str, bearer: Option<&str>, form: MultipartForm,
        options: &HttpRequestOptions,
    ) -> Result<HttpBytesResponse, KudiHttpError> {
        Err(KudiHttpError::Unsupported { capability: "post_multipart" })
    }

    async fn get_stream(
        &self, url: &str, bearer: Option<&str>, options: &HttpRequestOptions,
    ) -> Result<HttpStreamResponse, KudiHttpError> {
        Err(KudiHttpError::Unsupported { capability: "get_stream" })
    }
}
```

The built-in `ReqwestTransport` overrides all four methods. The public facade `KudiWebClient` exposes matching signatures, with the same argument order and types:

```rust
impl KudiWebClient {
    pub async fn get_bytes(
        &self, url: &str, bearer: Option<&str>, options: &HttpRequestOptions,
    ) -> Result<HttpBytesResponse, KudiHttpError> {
        // Resolve bearer once, then delegate to HttpTransport::get_bytes.
        todo!()
    }

    pub async fn post_bytes(
        &self, url: &str, bearer: Option<&str>, body: Bytes,
        options: &HttpRequestOptions,
    ) -> Result<HttpBytesResponse, KudiHttpError> {
        // Resolve bearer once, then delegate to HttpTransport::post_bytes.
        todo!()
    }

    pub async fn post_multipart(
        &self, url: &str, bearer: Option<&str>, form: MultipartForm,
        options: &HttpRequestOptions,
    ) -> Result<HttpBytesResponse, KudiHttpError> {
        // Resolve bearer once, then delegate to HttpTransport::post_multipart.
        todo!()
    }

    pub async fn get_stream(
        &self, url: &str, bearer: Option<&str>, options: &HttpRequestOptions,
    ) -> Result<HttpStreamResponse, KudiHttpError> {
        // Resolve bearer once, then delegate to HttpTransport::get_stream.
        todo!()
    }
}
```

Every facade method calls the existing `resolve_bearer(bearer).await?` exactly once, then passes the resolved `Option<String>` as `Option<&str>` to the matching transport operation. Explicit bearer arguments retain precedence over the configured Client Credentials cache. No new method may duplicate token-cache logic.

`get_bytes`, `post_bytes`, and `post_multipart` return the complete body as `Bytes` and therefore buffer the response body. Large downloads must use `get_stream`. V1 does not add a PUT-bytes operation.

### 5.3 KudiWebClient facade

The exact facade signatures and bearer-resolution requirements are normative in §5.2. The facade must not expose reqwest types or provide a second authentication/cache implementation.

## 6. HTTP behavior contract

### 6.1 Status and error handling

- A completed HTTP response, including non-2xx, is returned with status and headers at the transport boundary.
- SDK methods remain responsible for mapping non-2xx statuses through the shared `classify_status_error` policy.
- For streaming responses, the caller/SDK must inspect status before consuming the body. The public bounded helper is specified below. It consumes the stream, reads at most `limit + 1` bytes to detect truncation, returns at most `limit` bytes, sets `truncated = true` if the detection byte exists, and drops the unread remainder immediately. A zero limit is valid. The helper has no unbounded default; SDKs choose and document a finite limit for status-error parsing. If a status error does not require body parsing, the SDK should drop the stream without reading it.

```rust
pub struct CollectedErrorBody {
    pub body: Bytes,
    pub truncated: bool,
}

pub async fn collect_error_body(
    stream: HttpByteStream,
    limit: usize,
) -> Result<CollectedErrorBody, KudiHttpError> {
    // Read at most limit + 1 bytes; drop the stream on truncation.
    todo!()
}
```

- Connect, send, body-read, and stream-read failures are `Network`, never an HTTP status error. V1 represents deadline expiry as `KudiHttpError::Network("request timed out")`; the message must not include a URL query, bearer, or header value.
- Unsupported capability is not a network failure.

### 6.2 Retry policy

- Preserve the existing rule: GET is retryable according to `retry_count`; non-GET retry remains disabled unless the existing explicit transport-wide opt-in is enabled.
- For `get_stream`, retries are permitted only before a response has been returned to the caller (for example, while establishing the request or awaiting response headers), and only under the existing GET retry policy. Once status/headers are returned, the transport has transferred ownership to the caller and must never restart the request. All attempts and backoff delays for one logical operation share the same absolute deadline captured before the first attempt; retries must not reset or extend it. If the deadline expires during backoff, no further attempt is made.
- A body-read failure after a streaming response has been returned is surfaced as a stream item error. It is never retried or converted into EOF.
- HTTP-01 byte POST and multipart POST must not silently become retryable.
- A request body is replayable only if the implementation can recreate it exactly. V1 multipart uses owned `Bytes`, but still follows the conservative non-GET policy.
- Do not add 401 refresh/retry in this work. Authentication recovery is a separate design and must account for request replay safety.

### 6.3 Headers and content type

- Preserve response headers, including `Content-Type`, `Content-Length`, `Content-Disposition`, `ETag`, and cache metadata.
- Multipart boundary and Content-Type must be generated by the multipart encoder; callers must not manually set a conflicting multipart Content-Type.
- The transport must not unconditionally attach `application/json` to requests without a JSON body. This corrects the current implementation's unconditional default header: GET and DELETE requests have no request `Content-Type`; `post_json` and `put_json` set `application/json`; `post_form` sets `application/x-www-form-urlencoded`; `post_bytes` uses only an explicitly supplied caller `Content-Type` (or no `Content-Type` when omitted); multipart uses only the encoder-generated multipart `Content-Type`. This rule applies to both existing and new methods.
- Authorization header construction must reject invalid header values and return a typed error; it must not silently omit a malformed bearer token.

### 6.4 Timeouts and cancellation

- Existing connect and overall request timeout configuration remains authoritative. In the current implementation, `KudiHttpOptions::read_timeout` configures reqwest's client-wide total request timeout; HTTP-02 must verify the exact behavior against the pinned reqwest 0.12 API and preserve it.
- After `KudiWebClient` has completed its one bearer-resolution step and at the start of the transport operation, before the first retry attempt, `ReqwestTransport` captures one absolute Tokio deadline: `deadline = tokio::time::Instant::now() + read_timeout`. The send/headers future is bounded by that deadline. Retries and backoff share this same deadline and cannot reset it. If a streaming response is returned, the same absolute deadline is moved into the response stream wrapper; every poll of the underlying body is bounded with `tokio::time::timeout_at(deadline, next_chunk)`. The deadline is never recomputed or extended after a chunk. Once elapsed, the wrapper yields exactly one timeout/network error and then terminates. This makes the deadline cover connection/send, response headers, and all caller-driven body consumption, including periods when the caller pauses between polls. A paused caller may therefore receive an already-expired timeout on its next poll. V1 introduces no separate stream-idle timeout. The connect timeout remains limited to connection establishment.
- `get_bytes`, `post_bytes`, and `post_multipart` apply the same total deadline through complete response-body collection. All GET retry attempts and backoff delays remain within the single logical-operation deadline. A stream's lifetime is governed by the request's captured deadline, not by a new timeout started when `get_stream` returns.
- Dropping the stream drops the reqwest response/body immediately; no spawned task or background buffer is permitted.

### 6.5 Multipart memory limits

- V1 accepts caller-owned `Bytes`; this does not mean the transport should make additional full-body copies.
- Do not add a hidden unbounded buffer.
- A maximum multipart request size is not introduced here; if required, it must be an explicit configurable limit and not an arbitrary undocumented constant.

## 7. Error model changes

The current `KudiHttpError` status variants remain stable. Add only the following variants needed by this API:

- `Unsupported { capability: &'static str }`: the selected transport implementation does not implement a capability.
- `InvalidHeader { reason: &'static str }`: a caller-supplied header name/value, bearer value, or forbidden transport-owned header override is invalid. The reason is a safe static classification and must not embed the rejected value.
- Existing `Network`: connection, request send, response read, or stream read failure. V1 represents deadline expiry as `KudiHttpError::Network("request timed out")`; it must not include a URL query, bearer, or header value.

Do not place raw credential values or header contents in error display text. The bounded error-body helper reports truncation separately from transport errors; reaching the byte limit is not itself a network error.

Avoid exposing reqwest errors in public enum fields. Preserve safe operation context while ensuring credentials and authorization headers are never included in error messages or logs. URLs in errors and logs must be redacted to remove query strings and fragments; request/response bodies and header values must never be logged. This applies to retry warnings as well as terminal errors.

## 8. File SDK migration contract

After HTTP-02 implements the API, HTTP-03 migrates `digua_file_sdk`:

- Remove its direct `reqwest` dependency and TLS feature forwarding to reqwest.
- Remove the private `bytes_http: reqwest::Client`.
- Route multipart upload through `KudiWebClient::post_multipart`.
- Route binary download through `KudiWebClient::get_stream` or `get_bytes`, depending on the public File SDK contract.
- Prefer a streaming File SDK method for large files. If a convenience method returning `Vec<u8>` is retained, implement it by explicitly collecting the stream and document that it buffers the complete file.
- Preserve current file API behavior, authentication semantics, status mapping, filename parsing, and content metadata.
- Keep service endpoint composition and file-domain validation inside `digua_file_sdk`.

The migration is not complete merely because direct reqwest is removed; tests must prove multipart content, bearer propagation, response metadata, non-2xx mapping, stream chunking, cancellation, and mid-stream failure behavior.

## 9. Test requirements

### Shared transport tests

1. Bytes GET and POST preserve arbitrary non-UTF-8 bytes.
2. GET retries and backoff share one absolute deadline; retries cannot extend the logical operation beyond that deadline.
3. Every operation uses one absolute request deadline; a delayed multi-chunk body and a caller pause between polls cannot extend it. Expiry yields exactly one terminal stream error, followed by EOF.
4. Response status and headers are preserved.
5. Multipart supports multiple fields, repeated names, filenames, and per-part content types.
6. Multipart Content-Type includes a generated boundary and the body matches it.
7. Streaming yields multiple chunks in order without aggregating the entire body.
8. Mid-stream socket failure is surfaced as an error, not EOF.
9. Dropping a stream stops further body consumption and releases resources.
10. Unsupported custom transport returns `Unsupported`, not `Network`.
11. Existing JSON/form/GET/PUT/DELETE contract tests remain green.
12. Existing retry semantics remain unchanged for GET and non-GET.

### File SDK regression tests

1. Upload sends expected fields and file bytes through the shared transport.
2. Download exposes filename, content type, and bytes/stream as promised.
3. 401/403/404/409/422/429/5xx retain the established classifier behavior.
4. Missing bearer does not contact the file service.
5. No direct reqwest dependency or client remains in the crate manifest/source.

## 10. Compatibility and API contract clarifications

### 10.1 Compatibility scope

Default trait methods preserve **source compatibility** for downstream `HttpTransport` implementations that continue to compile against the updated crate: they do not need to implement the new methods immediately, and calls to unsupported operations return `Unsupported`. This is not a promise of Rust binary/ABI compatibility, nor does it guarantee compatibility across semver-breaking changes or changes to existing method signatures and types. The built-in `ReqwestTransport` must implement every HTTP-01 capability.

### 10.2 Multipart input validation

- Part names must be non-empty ASCII HTTP token characters only: letters, digits, and ``!#$%&'*+-.^_`|~``. Reject whitespace, quotes, backslashes, separators, non-ASCII bytes, and all control characters; do not normalize or rewrite the value.
- Optional filenames must be a single path-free filename component on every supported platform: reject `/`, `\\`, CR, LF, NUL, all Unicode control characters, and the exact values `.` and `..`. Do not normalize or strip path components. The File SDK remains responsible for its domain-level filename policy; the transport must still prevent header injection.
- Optional content types must parse as a valid MIME type and be representable as a valid header value.
- Invalid metadata fails before network I/O with a typed validation/header error.
- Repeated names and insertion order are preserved. The encoder generates a valid boundary and the matching Content-Type. Callers cannot supply the boundary.
- The transport must not silently rewrite invalid metadata into a different value.

## 11. Implementation sequence and gates

| Work item | Scope | Gate |
|---|---|---|
| HTTP-01 | Review and accept this API design | Independent API/design review |
| HTTP-02 | Implement public types and ReqwestTransport support | Existing + new transport tests pass |
| HTTP-03 | Migrate file-service-sdk | File regression suite passes; direct reqwest removed |
| HTTP-04 | Audit all Rust SDKs and dependencies | No unauthorized direct HTTP clients |
| HTTP-05 | Add conformance guard | CI prevents new SDK transport bypass |

No implementation should begin until HTTP-01 has an independent review and the API decisions are accepted.

## 12. Decisions requiring reviewer confirmation

1. Confirm `http` and `bytes` as the public header/body vocabulary, re-exported by `digua_http_client`.
2. Confirm that V1 multipart accepts owned `Bytes` parts only; streaming multipart upload remains out of scope.
3. Confirm the boxed `Stream<Item = Result<Bytes, KudiHttpError>>` response model.
4. Confirm default trait methods plus an `Unsupported` error for downstream transport compatibility.
5. Confirm that streaming File SDK API is required for large files, while any `Vec<u8>` convenience API is explicitly buffering.
6. Confirm the total request timeout covers the complete streaming body lifetime; V1 has no stream-idle timeout.
7. Confirm that Service JWT provider integration and 401 recovery remain separate work items.
8. Confirm V1 request options contain caller headers only, with client-level timeouts authoritative and transport-owned headers reserved.
9. Confirm bounded error-body collection returns an explicit truncation indicator and drops the unread remainder.
10. Confirm GET stream retries stop once response status/headers are returned; stream read failures are never transparently retried.
11. Confirm multipart metadata validation rejects header-injection and invalid field/filename/content-type input before network I/O.

## 13. Dependency and implementation notes

The public `http` and `bytes` types must be direct dependencies (`http = "1"`, `bytes = "1"`) and re-exported from `digua_http_client` (for example, `pub use http::{HeaderMap, HeaderName, HeaderValue}; pub use bytes::Bytes;`); consumers must not need a direct dependency solely to name these public types. `futures-core = "0.3"` must be a direct dependency, and the crate must re-export its `Stream` trait (`pub use futures_core::Stream;`) because it appears in the public `HttpByteStream` alias. HTTP-02 must add these exact re-exports and lock them with compile-time downstream-consumer tests. The existing crate currently uses reqwest 0.12, whose `http` types must be confirmed to be the same major version as the direct `http` dependency.

The implementation must not claim that reqwest's configured timeout alone proves the full stream-lifetime contract. The absolute deadline behavior in §6.4 is normative and must be tested with a delayed multi-chunk response and a caller pause between polls.

## 14. Non-goals

- Implementing or changing OAuth Client Credentials token cache.
- Implementing Service JWT provider/cache/singleflight/background refresh.
- Automatic 401 invalidate-refresh-retry.
- Streaming multipart upload.
- A general-purpose HTTP middleware framework.
- Changing service endpoints, authentication authority, or domain contracts.
- Accepting ADR-009 or merging PR #73.
