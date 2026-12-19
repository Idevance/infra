# HTTP-04 Phase 1: Shared HTTP Transport Security Assessment

- **Status**: Proposed — read-only security assessment; no implementation authorized
- **Date**: 2026-12-19
- **Evidence baseline**: `main@310a905b73a984a473a4594da560f9873b20262f`
- **Scope**: `sdk/rust/digua-http-client` (v1.10.0), with focus on credential acquisition, token caching, response/error handling, request construction, URL redaction, and transport defaults
- **Out of scope**: service-side token issuance implementation, deployment/network policy not present in this repository, downstream application logging/configuration not audited here

## 1. Executive summary

The shared transport has useful security controls: bearer values are validated before request I/O; transport-owned headers are rejected; request URLs in transport-generated network errors and retry warnings have query/fragment removed; reqwest errors are rendered with `without_url()`; non-GET retries are disabled by default.

The read-only source review nevertheless found **two high-priority data-exposure risks** and **two medium-priority hardening gaps**:

1. **P1 — raw token endpoint response body is retained in an Auth error** when a successful token response has an empty `access_token` (`fetcher.rs`). A malformed or hostile response can therefore place arbitrary response content—including token-like fields or echoed credentials—inside `KudiHttpError::Auth.details`.
2. **P1 — all non-2xx response bodies are copied verbatim into public error details** by `classify_status_error` (`error.rs`). The error enum derives `Debug`, so ordinary `{:?}` logging can expose those details even though the `Display` strings omit them. This applies to Auth, Validation, NotFound, Conflict, RateLimit, Server and HttpStatus variants.
3. **P2 — response bodies are fully buffered without an explicit size bound** in the text path (`response.text()`), including the token endpoint response. A faulty or malicious peer can cause excessive memory consumption.
4. **P2 — URL redaction removes query and fragment but does not remove URL user-info**. A configured URL such as one containing embedded user/password credentials can still expose them in error context or retry logs.

A separate deployment-dependent concern requires confirmation: the default token endpoint is plain HTTP (`http://token-service:8082/tokens/access`), and client credentials are sent in the form body. The source does not establish whether the deployment network is authenticated/encrypted (for example, by a service mesh). This is not classified as a confirmed vulnerability without deployment evidence, but must be an explicit security assumption or configuration requirement.

No source, test, dependency, or configuration files were modified for this assessment.

## 2. Evidence reviewed

The following files were fetched from the stated `main` baseline:

- `sdk/rust/digua-http-client/src/fetcher.rs`
- `sdk/rust/digua-http-client/src/error.rs`
- `sdk/rust/digua-http-client/src/cache.rs`
- `sdk/rust/digua-http-client/src/models.rs`
- `sdk/rust/digua-http-client/src/options.rs`
- `sdk/rust/digua-http-client/src/headers.rs`
- `sdk/rust/digua-http-client/src/transport.rs`
- `sdk/rust/digua-http-client/src/client.rs`
- `sdk/rust/digua-http-client/src/lib.rs`
- `sdk/rust/digua-http-client/Cargo.toml`
- `docs-site/decisions/ADR-009-rust-sdk-http-transport-standard.md`

The review did not inspect production deployment manifests, service-mesh policy, downstream log sinks, or every downstream caller. Findings that depend on those contexts are marked accordingly.

## 3. Findings

### HTTP04-F1 — Token response body retained in Auth error

**Severity: P1 (high)**  
**Location:** `src/fetcher.rs`, `ClientCredentialsFetcher::fetch`, empty-token branch.

After a 2xx response is parsed as `TokenInfo`, an empty `access_token` returns:

```rust
KudiHttpError::Auth {
    status: resp.status,
    message: "token response missing access_token".into(),
    details: Some(resp.body),
}
```

The complete token endpoint body is retained. The code does not constrain the response schema beyond deserialization, nor sanitize or bound `details`. A malformed provider response could contain credentials, token material, or other sensitive diagnostics. The value then travels through the public error type.

**Recommendation:** do not attach raw token endpoint response bodies to authentication errors. Return a fixed safe message and, if diagnostics are required, retain only a bounded, explicitly allow-listed non-sensitive classification. Add regression tests proving token-like sentinel values and echoed client secrets never appear in `Display`, `Debug`, or exposed details.

### HTTP04-F2 — Status classifier exposes arbitrary response bodies through Debug

**Severity: P1 (high)**  
**Location:** `src/error.rs`, `classify_status_error` and `KudiHttpError`.

The classifier starts with `let details = Some(body.to_string())` and stores it in every status-derived variant. `KudiHttpError` derives `Debug`; derived Debug output includes the public `details` field. The `thiserror` Display templates omit details, but this does not protect callers that log errors with `{:?}`, serialize their own diagnostics, or inspect the public field.

Response bodies are server-controlled and can contain echoed credentials, session/token values, personal data, or internal diagnostics. The risk is broader than the token endpoint and affects every service SDK using this shared classifier.

**Recommendation:** make safe-by-default error diagnostics the contract. Do not retain raw response bodies in general-purpose errors. If callers need response diagnostics, expose a bounded and explicitly opt-in mechanism with redaction and clear sensitivity semantics. At minimum, ensure Debug never prints raw details; however, hiding Debug alone is insufficient while the raw value remains publicly accessible.

### HTTP04-F3 — Unbounded text response buffering

**Severity: P2 (medium)**  
**Location:** `src/transport.rs`, `collect_text`.

The text response path calls `response.text()` and buffers the entire response before returning. There is no maximum response size in `KudiHttpOptions` or `HttpRequestOptions`. The token fetcher uses this path, so a peer or intermediary can return a very large response and force memory allocation before JSON parsing or error classification.

The byte path also buffers complete bodies by design, but the HTTP-01 v0.3 contract explicitly describes that behavior and offers `get_stream` for large payloads. This finding is focused on the unbounded text/token-response path where no size cap is currently visible.

**Recommendation:** define a bounded response-body policy for text/token responses, enforce it while streaming rather than after allocation, and return a safe typed error on overflow. Keep byte/multipart buffering semantics separately documented and consider whether those APIs need caller-configurable limits.

### HTTP04-F4 — URL redaction leaves user-info intact

**Severity: P2 (medium)**  
**Location:** `src/headers.rs`, `redact_url`; used by transport errors and retry warnings.

The helper strips query and fragment only. It does not parse the URL or remove user-info. If callers configure a URL containing embedded credentials (for example, `https://user:password@host/path`), the resulting string retains that information.

**Recommendation:** parse URLs and construct a safe diagnostic representation that omits username/password, query, and fragment. Add tests for user-info, query, fragment, IPv6 hosts, and malformed URLs. Avoid logging the original URL on parse failure.

### HTTP04-F5 — Token endpoint defaults to plaintext HTTP (deployment assumption)

**Severity: conditional / requires deployment evidence**  
**Location:** `src/options.rs`, `KudiHttpOptions::default`.

The default token endpoint is `http://token-service:8082/tokens/access`. `ClientCredentialsFetcher` sends `client_id` and `client_secret` as form fields. The repository source does not show whether service-to-service traffic is protected by an authenticated encrypted mesh or another network control.

**Recommendation:** document the required trust boundary and verify deployment policy. If transport-level TLS is required, make HTTPS the default where compatible, or enforce an explicit secure-transport policy for credential-bearing token endpoints. Do not claim this is exploitable without inspecting the actual deployment network.

## 4. Positive controls observed

- Bearer header values are parsed with `HeaderValue::from_str`; invalid values return a safe static `InvalidHeader` reason.
- Caller overrides of authorization, host, and content-length are rejected before network I/O.
- Multipart Content-Type is transport-owned and rejected from callers.
- Transport-generated request errors and retry warnings call `redact_url` and use `reqwest::Error::without_url()`.
- Automatic retries are GET-only by default; non-GET retries require explicit transport-wide opt-in.
- The token cache key uses a SHA-256 digest for map lookup and additionally compares the original client ID/secret to guard against digest-key collision. The cache still retains the raw client secret in its in-memory key and access token in the cached token; this is an in-process secret-lifetime consideration, not a confirmed disclosure path from the reviewed code.
- The token cache stores access-token expiry and applies a refresh skew.

## 5. Recommended remediation order

1. **F1 + F2 first:** remove raw response bodies from token and status errors; establish safe Debug/Display behavior and tests across all error variants.
2. **F3:** add bounded text/token response collection with tests for over-limit and streaming overflow behavior.
3. **F4:** strengthen URL diagnostic sanitization and test user-info handling.
4. **F5:** verify deployment network encryption/authentication and record the accepted trust-boundary requirement.

These changes should be delivered as a separate implementation phase after the assessment is accepted. This document does not authorize implementation.

## 6. Validation still required

This is a source-level assessment, not a runtime penetration test. Before implementation acceptance, validate:

- downstream error logging patterns, especially `{:?}` and structured error capture;
- whether any service response bodies contain credentials, tokens, personal data, or internal diagnostics;
- token-service deployment network protection and whether plaintext HTTP is intentionally confined to an authenticated encrypted mesh;
- redirect behavior for credential-bearing token endpoint POST requests, including cross-origin and 307/308 cases;
- whether response-size limits already exist at an upstream gateway (such limits do not replace client-side bounds).

No claim is made that these external controls are present or absent.

## 7. Conclusion

**Assessment outcome: ACCEPT WITH CONDITIONS for the assessment document; implementation should prioritize F1 and F2.**

The shared transport has meaningful URL/header/retry safeguards, but the current error model undermines safe diagnostics by retaining arbitrary response bodies in public error details. The most important correction is to stop propagating raw response bodies through authentication and status errors, then establish bounded response collection and complete URL credential redaction.

This assessment is documentation-only. No implementation, dependency, test, or runtime configuration change is included.
