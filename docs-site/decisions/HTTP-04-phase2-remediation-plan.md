# HTTP-04 Phase 2: Shared Transport Security Remediation Plan

- **Status**: Proposed implementation contract
- **Date**: 2026-12-19
- **Parent assessment**: HTTP-04 Phase 1, merged PR #88
- **Implementation baseline**: `main@f7343c54afd08a6447f6def396348f98006b0ea4`
- **Scope**: `sdk/rust/digua-http-client`
- **Delivery rule**: implementation and tests in a separate PR; no direct changes to `main`.

## 1. Goal and non-goals

Convert the confirmed HTTP-04 findings into safe-by-default behavior while preserving existing public API contracts where practical.

In scope:
- remove raw HTTP response bodies from public error values;
- prevent credential-bearing token POST requests from following redirects;
- bound text response buffering during collection;
- remove URL user-info, query, and fragment from diagnostic URLs;
- document the token endpoint transport trust boundary and testable configuration expectations.

Not in scope:
- changing token-service behavior;
- auditing production service-mesh configuration or downstream log sinks;
- redesigning the binary and streaming response APIs beyond what is required for regression coverage;
- changing the default token endpoint from HTTP to HTTPS without deployment compatibility evidence.

## 2. F1/F2 — safe error model

### Contract

1. No status-derived `KudiHttpError` variant may retain the raw response body.
2. The empty-access-token branch must return a fixed safe error and must not retain the token response body.
3. The public `details: Option<String>` fields should be removed from status-derived variants rather than merely omitted from `Debug`. Keeping raw data in a public field would leave the disclosure path open.
4. `Debug` and `Display` output must not contain response-body sentinels, refresh tokens, access tokens, or client secrets.
5. Preserve status and operation context through safe fixed messages. Do not include server-controlled body text in error strings.
6. Review all in-repository pattern matches and downstream source compatibility implications before removing public fields. If source compatibility requires a staged transition, the interim type must not store the raw body.

### Required tests

- Empty `access_token` with a populated `refresh_token` returns an error whose Debug and Display omit both token sentinels.
- A 2xx malformed/empty token response with an echoed client-secret sentinel never appears in the error.
- Exercise every status-classifier branch (400/422, 401/403, 404, 409, 429, 5xx, fallback) with a unique body sentinel; assert no public error representation contains it.
- Assert the error variants do not expose a raw body field/value.
- Keep existing status-to-variant mapping tests.

## 3. Redirect policy for credential-bearing POST

### Contract

- Token acquisition must not automatically follow redirects.
- In particular, 301/302/303/307/308 responses must be surfaced to the caller as a status response; client credentials must not be replayed to a redirect target.
- The behavior must be explicit in code, not an accidental reliance on a library default.
- Before implementation, inspect every `post_form` call site and the transport architecture. Prefer a token-specific no-redirect path if it can be added without an unsafe public API break. If the only safe implementation is a transport-wide redirect policy, document the compatibility impact and add tests for all affected request classes.

### Required tests

- A token endpoint returning 307/308 to a second origin does not cause a request to reach the target.
- Cover 301/302/303 as well as 307/308, or document why a shared no-redirect policy makes a smaller representative matrix sufficient.
- Assert the original endpoint response is surfaced without exposing request form values.

## 4. F3 — bounded text response collection

### Contract

- Enforce a hard byte limit while consuming the response stream; do not call `response.text()` and then check the allocated string length.
- Reject an advertised `Content-Length` above the limit before body collection, but do not rely on that header; enforce the same limit incrementally for chunked/unknown-length bodies.
- Return a dedicated safe error (or an equivalently stable existing error contract) that contains the configured limit but never body bytes.
- Decode UTF-8 only after the bounded byte collection succeeds.
- Keep the byte/multipart buffering contract distinct; do not silently change their public semantics in this change.

### Limit decision

Choose and document a conservative default suitable for service JSON and token responses. The implementation review must check observed response sizes and existing consumers before fixing the value. A 1 MiB default is the initial proposal, not a deployment fact.

### Required tests

- body exactly at the limit succeeds;
- body one byte over the limit fails;
- chunked/unknown-length body over the limit fails during collection;
- oversized declared Content-Length fails before full body collection;
- no body sentinel is present in the resulting error's Debug or Display output.

## 5. F4 — complete diagnostic URL sanitization

### Contract

- Parse URLs with the existing URL parser dependency if already present; otherwise evaluate adding the smallest appropriate dependency.
- Diagnostic output must omit username, password, query, and fragment.
- Preserve safe scheme, host, optional port, and path where parsing succeeds.
- On parse failure, return a fixed placeholder; never fall back to the original input.
- All request errors, retry warnings, and stream errors must use the same sanitizer.

### Required tests

- username-only, password-only, and username/password user-info;
- query and fragment;
- IPv6 host and explicit port;
- malformed URL input;
- ensure no credential sentinel appears in any output.

## 6. F5 — token endpoint trust boundary

The source repository does not prove whether the default `http://token-service:8082/tokens/access` hop is protected by an authenticated encrypted service mesh.

Phase 2 must:
- document that credential-bearing token requests require an authenticated, integrity-protected, confidential service-to-service channel;
- state that plaintext HTTP is acceptable only when that property is provided by a verified deployment layer;
- avoid claiming that the current production deployment satisfies the requirement unless deployment evidence is supplied;
- preserve the configurable token endpoint;
- defer changing the default to HTTPS until deployment compatibility and service discovery are verified.

## 7. Compatibility and migration review

Before finalizing implementation:
- search all workspace call sites and pattern matches for `KudiHttpError` variants and `details`;
- inspect every `post_form` call site to determine redirect-policy blast radius;
- inspect `KudiHttpOptions` construction patterns before adding any public field;
- avoid adding a required public struct field unless a deliberate breaking-change decision is recorded;
- update crate docs/README for changed error and redirect behavior.

## 8. Validation and acceptance gates

- Unit and integration tests cover every required case above.
- Workspace Rust tests and applicable lint/format checks pass.
- Public API/source compatibility is reviewed, with any intentional break documented.
- No test asserts only Display while leaving Debug or public fields unchecked.
- Final PR diff is limited to the shared HTTP crate, its tests, and directly relevant documentation.
- F5 deployment assumptions remain explicitly conditional until supported by deployment evidence.

## 9. Delivery sequence

1. Complete compatibility/call-site inventory.
2. Implement F1/F2 with regression tests.
3. Implement explicit token redirect protection and integration tests.
4. Implement bounded text collection and overflow tests.
5. Implement URL sanitization and tests.
6. Update security documentation and crate-facing docs.
7. Run CI, perform a focused security review, and submit the implementation PR.

This plan defines the Phase 2 work. It does not claim that any remediation has already been implemented.
