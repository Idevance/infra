# HTTP-01: Rust Shared HTTP Transport API Design

- Status: Proposed
- Version: 0.1
- Date: 2026-12-17
- Related standard: [ADR-009 — Rust SDK HTTP Transport Standard](ADR-009-rust-sdk-http-transport-standard.md)
- Target implementation crate: `sdk/rust/digua-http-client`
- First migration consumer: `sdk/rust/file-service-sdk`

## 1. Purpose

Define the public API and compatibility constraints required to make `digua_http_client` the shared HTTP transport for Rust service SDKs, including JSON, arbitrary bytes, multipart upload, and streaming download.

This is an API design proposal only. It does not authorize implementation, dependency changes, SDK migration, or acceptance of ADR-009.

## 2. Audited baseline

The design is based on `main` at `7754d9e562b01df08ca7259bd94aa7419d050bc8`.

Current observations:

- `HttpTransport` exposes form POST, JSON POST, GET, JSON PUT, and DELETE.
- `HttpResponse` contains only `status: u16` and `body: String`; the reqwest implementation consumes responses through `resp.text()`.
- `KudiWebClient` resolves its existing Client Credentials bearer token before calling the transport. Explicit bearer passthrough is also supported.
- `HttpTransport` is public and can have downstream implementations. Adding required trait methods would be a source-breaking change.
- `digua_file_sdk` currently has a `KudiWebClient` plus a separate `reqwest::Client`. Multipart upload and byte download use the latter.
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

Request headers are additive to transport defaults. Caller-supplied values must override defaults with the same name, except transport-owned security headers such as Authorization and Host, whose precedence must be explicitly controlled by the client.

### 4.2 Bytes response

Keep the existing string response unchanged and add:

```rust
pub struct HttpBytesResponse {
    pub status: u16,
    pub headers: HeaderMap,
    pub body: Bytes,
}
```

The public `Bytes` type should come from the `bytes` crate and be re-exported by `digua_http_client`.

### 4.3 Streaming response

Add a stream response that transfers ownership of the response body to the caller:

```rust
pub type HttpByteStream =
    Pin<Box<dyn Stream<Item = Result<Bytes, KudiHttpError>> + Send + 'static>>;

pub struct HttpStreamResponse {
    pub status: u16,
    pub headers: HeaderMap,
    pub body: HttpByteStream,
}
```

The stream is single-consumer. It must preserve chunk order, surface mid-stream read failures as transport errors, and release the underlying response when dropped. It must not silently convert a stream read failure into EOF.

### 4.4 Multipart request model

Do not expose reqwest multipart types. Add transport-owned multipart models:

```rust
pub struct MultipartForm {
    // ordered parts
}

pub struct MultipartPart {
    pub name: String,
    pub filename: Option<String>,
    pub content_type: Option<String>,
    pub body: Bytes,
}
```

V1 supports in-memory byte parts and text fields represented as UTF-8 bytes. The model must preserve repeated field names and insertion order. Streaming multipart request bodies are explicitly out of scope for HTTP-01 unless a concrete consumer requirement is identified.

## 5. Proposed trait and client surface

### 5.1 Compatibility strategy

Keep the current `HttpTransport` methods unchanged. New methods should initially have default implementations returning a dedicated `Unsupported` error, rather than returning `Network`. This keeps existing downstream implementations source-compatible while making unsupported capability distinguishable from an actual transport failure.

The default methods are temporary compatibility behavior; the built-in `ReqwestTransport` must implement all HTTP-01 capabilities.

Add a dedicated `KudiHttpError::Unsupported { capability: &'static str }` (or equivalent stable representation). Do not overload `Network` for unsupported operations.

### 5.2 New transport operations

The trait should gain operations equivalent to:

- `get_bytes(url, bearer, request_options)`
- `post_bytes(url, bearer, body, request_options)`
- `post_multipart(url, bearer, form, request_options)`
- `get_stream(url, bearer, request_options)`

A small shared request-options value should carry custom headers. Avoid adding a separate method for every HTTP verb/body combination until a real SDK consumer requires it. If PUT bytes becomes necessary, add it through the same request model rather than a one-off reqwest escape hatch.

### 5.3 KudiWebClient facade

Add matching facade methods to `KudiWebClient`. They must call the existing bearer-resolution path exactly once, then delegate to the shared transport. Explicit bearer arguments retain precedence over the configured Client Credentials cache, matching existing behavior.

Do not duplicate token-cache logic in the new methods.

## 6. HTTP behavior contract

### 6.1 Status and error handling

- A completed HTTP response, including non-2xx, is returned with status and headers at the transport boundary.
- SDK methods remain responsible for mapping non-2xx statuses through the shared `classify_status_error` policy.
- For streaming responses, the caller/SDK must inspect status before consuming the body. Provide a shared helper for collecting an error body only when needed, with a documented size limit.
- Connect, send, body-read, and stream-read failures are `Network` (or a more specific transport error variant), never an HTTP status error.
- Unsupported capability is not a network failure.

### 6.2 Retry policy

- Preserve the existing rule: GET is retryable according to `retry_count`; non-GET retry remains disabled unless the existing explicit transport-wide opt-in is enabled.
- HTTP-01 byte POST and multipart POST must not silently become retryable.
- Streaming responses must not be transparently restarted after any bytes have been yielded.
- A request body is replayable only if the implementation can recreate it exactly. V1 multipart uses owned `Bytes`, but still follows the conservative non-GET policy.
- Do not add 401 refresh/retry in this work. Authentication recovery is a separate design and must account for request replay safety.

### 6.3 Headers and content type

- Preserve response headers, including `Content-Type`, `Content-Length`, `Content-Disposition`, `ETag`, and cache metadata.
- Multipart boundary and Content-Type must be generated by the multipart encoder; callers must not manually set a conflicting multipart Content-Type.
- The transport must not unconditionally attach `application/json` to requests without a JSON body.
- Authorization header construction must reject invalid header values and return a typed error; it must not silently omit a malformed bearer token.

### 6.4 Timeouts and cancellation

- Existing connect and overall request timeout configuration remains authoritative.
- Streaming design must specify whether the configured request timeout applies to the entire body lifetime or only until response headers. Recommended behavior: retain the configured total request timeout unless a separately named stream-idle/total timeout is introduced and documented.
- Dropping the stream must release the response and stop further reads.
- No background buffering task should outlive the caller's stream.

### 6.5 Multipart memory limits

- V1 accepts caller-owned `Bytes`; this does not mean the transport should make additional full-body copies.
- Do not add a hidden unbounded buffer.
- A maximum multipart request size is not introduced here; if required, it must be an explicit configurable limit and not an arbitrary undocumented constant.

## 7. Error model changes

The current `KudiHttpError` status variants remain stable. Add only the minimum variants needed:

- `Unsupported`: the selected transport implementation does not implement a capability.
- `InvalidHeader` (or equivalent): caller-supplied header or bearer value cannot be represented safely.
- Existing `Network`: connection, request send, response read, or stream read failure.

Avoid exposing reqwest errors in public enum fields. Preserve safe operation context while ensuring credentials and authorization headers are never included in error messages or logs.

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
2. Response status and headers are preserved.
3. Multipart supports multiple fields, repeated names, filenames, and per-part content types.
4. Multipart Content-Type includes a generated boundary and the body matches it.
5. Streaming yields multiple chunks in order without aggregating the entire body.
6. Mid-stream socket failure is surfaced as an error, not EOF.
7. Dropping a stream stops further body consumption and releases resources.
8. Unsupported custom transport returns `Unsupported`, not `Network`.
9. Existing JSON/form/GET/PUT/DELETE contract tests remain green.
10. Existing retry semantics remain unchanged for GET and non-GET.

### File SDK regression tests

1. Upload sends expected fields and file bytes through the shared transport.
2. Download exposes filename, content type, and bytes/stream as promised.
3. 401/403/404/409/422/429/5xx retain the established classifier behavior.
4. Missing bearer does not contact the file service.
5. No direct reqwest dependency or client remains in the crate manifest/source.

## 10. Implementation sequence and gates

| Work item | Scope | Gate |
|---|---|---|
| HTTP-01 | Review and accept this API design | Independent API/design review |
| HTTP-02 | Implement public types and ReqwestTransport support | Existing + new transport tests pass |
| HTTP-03 | Migrate file-service-sdk | File regression suite passes; direct reqwest removed |
| HTTP-04 | Audit all Rust SDKs and dependencies | No unauthorized direct HTTP clients |
| HTTP-05 | Add conformance guard | CI prevents new SDK transport bypass |

No implementation should begin until HTTP-01 has an independent review and the API decisions are accepted.

## 11. Decisions requiring reviewer confirmation

1. Confirm `http` and `bytes` as the public header/body vocabulary, re-exported by `digua_http_client`.
2. Confirm that V1 multipart accepts owned `Bytes` parts only; streaming multipart upload remains out of scope.
3. Confirm the boxed `Stream<Item = Result<Bytes, KudiHttpError>>` response model.
4. Confirm default trait methods plus an `Unsupported` error for downstream transport compatibility.
5. Confirm that streaming File SDK API is required for large files, while any `Vec<u8>` convenience API is explicitly buffering.
6. Confirm total request timeout behavior for streaming response bodies.
7. Confirm that Service JWT provider integration and 401 recovery remain separate work items.

## 12. Non-goals

- Implementing or changing OAuth Client Credentials token cache.
- Implementing Service JWT provider/cache/singleflight/background refresh.
- Automatic 401 invalidate-refresh-retry.
- Streaming multipart upload.
- A general-purpose HTTP middleware framework.
- Changing service endpoints, authentication authority, or domain contracts.
- Accepting ADR-009 or merging PR #73.
