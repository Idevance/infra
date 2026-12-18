# ADR-009: Rust SDK HTTP Transport Standard

- **Status**: Proposed
- **Date**: 2026-12-17
- **Decision owners**: Idevance platform architecture
- **Scope**: Rust SDK crates under `sdk/rust/` and future Rust SDK crates in this repository

## Context

Rust SDKs need a consistent HTTP transport implementation for connection handling, request execution, timeouts, headers, authentication integration, response handling, and error classification.

The repository baseline contains the shared `digua_http_client` Cargo package in `sdk/rust/digua-http-client`; the target package name after the Rust-crate namespace migration is `idevance_http_client`. Most HTTP-based Rust service SDKs use it, while `file-service-sdk` also creates a direct `reqwest::Client` for multipart uploads and binary downloads because the shared client does not currently expose the required body/response capabilities.

Allowing every SDK to select or construct its own HTTP client creates duplicated transport behavior and makes cross-SDK improvements, observability, security controls, and operational defaults harder to maintain. Conversely, requiring every Rust crate to depend on an HTTP client would impose an unnecessary dependency on crates that only define data types, protocol contracts, or serialization.

Authentication lifecycle is a separate concern. OAuth Client Credentials tokens and Token Service-issued Service JWTs have different issuance, refresh, audience, and trust semantics. A common transport must not collapse those credential systems into one cache or token lifecycle.

## Decision

The Rust package namespace target is established by [ADR-010: Rust Crate Namespace Uses Idevance](ADR-010-idevance-rust-crate-namespace.md), which supersedes only the Rust package naming portion of ADR-007. This ADR applies that target name to the shared HTTP transport. The current baseline still uses `digua_http_client`; the source directory path `sdk/rust/digua-http-client` remains unchanged.

Adopt `idevance_http_client` as the **mandatory default HTTP transport for Rust SDKs** in this repository.

This decision applies to crates that perform outbound HTTP communication. It does not require non-HTTP crates to depend on the transport.

### Normative requirements

1. **HTTP SDKs MUST use `idevance_http_client`.** An SDK that sends HTTP requests to a service MUST use the shared client for request transport.
2. **HTTP SDKs MUST NOT construct an independent HTTP client.** In particular, SDK implementations MUST NOT create their own `reqwest::Client` or duplicate timeout, connection, retry, response, or transport-error handling.
3. **SDKs MUST NOT bypass the shared transport for individual endpoints or payload types.** JSON, text, bytes, multipart, and streaming operations are all within the transport boundary.
4. **Missing transport capability MUST be added to `idevance_http_client` first.** An SDK MUST NOT introduce a private transport workaround merely because a required operation is not yet supported.
5. **Non-HTTP crates are exempt.** Crates containing only models, protocol definitions, serialization, validation, or other logic that does not perform outbound HTTP MUST NOT take a dependency on `idevance_http_client` solely to satisfy this ADR.
6. **Exceptions require explicit architecture approval.** An exception MUST document the concrete protocol/transport limitation, why extending `idevance_http_client` is unsuitable, the affected surface, and whether/when the exception can be removed. Convenience or local implementation preference is not sufficient justification.

### Responsibility boundaries

- `idevance_http_client` owns HTTP transport mechanics and shared transport policy: client construction, request execution, timeout configuration, header application, response-body handling, cancellation behavior, and normalized transport errors.
- Service SDKs own service-specific endpoint paths, request/response types, domain-level validation, and mapping of service API errors into SDK-level errors.
- Credential providers own credential acquisition and lifecycle. The transport may accept a provider/interface that supplies an authorization value, but it MUST NOT merge OAuth Client Credentials and Service JWT issuance, caching, refresh, audience, or revocation semantics into one credential implementation.
- Authentication recovery (for example, invalidation and a bounded retry after an authentication failure) must be an explicit, centrally defined policy. SDKs MUST NOT independently implement divergent token-refresh retry loops.

### Required transport capability direction

The shared transport API should support the following capabilities as needed by SDK consumers:

- JSON request and response bodies.
- Text request and response bodies.
- Raw byte request and response bodies.
- Multipart form uploads, including file parts and metadata fields.
- Streaming response/download handling without requiring the full payload to be buffered in memory.
- Caller-supplied headers and content metadata.
- Pluggable bearer-token/authorization providers without coupling the transport to a particular token issuance protocol.
- Configurable request timeouts and cancellation propagation.
- Consistent transport error classification that distinguishes transport failures from HTTP status/API errors.

The list defines the target capability surface, not a claim that every item is implemented today. API design should preserve a small, composable core and avoid exposing `reqwest` implementation types as part of the public SDK contract unless separately justified.

## Consequences

### Positive

- HTTP transport behavior is consistent across Rust SDKs.
- Security, timeout, error-handling, and observability improvements can be made centrally.
- Service SDKs focus on service contracts instead of transport plumbing.
- Authentication mechanisms remain independently evolvable while sharing a transport integration point.
- Non-HTTP crates avoid unnecessary dependencies.

### Costs and constraints

- `idevance_http_client` must grow beyond its current String-oriented request/response surface to cover binary, multipart, and streaming use cases.
- Some SDK migrations must wait for those capabilities to be implemented and tested.
- The shared API needs careful design to avoid leaking transport-library details or forcing unnecessary buffering.

## Migration plan

1. **Baseline and API design**: audit all crates under `sdk/rust/` for direct HTTP-client construction and document the current transport capabilities.
2. **Transport capability work**: extend `idevance_http_client` with the missing byte, multipart, and streaming operations, plus shared header, timeout, cancellation, and error semantics where gaps exist.
3. **SDK migration**: migrate any remaining direct HTTP usage to `idevance_http_client`. In particular, migrate `file-service-sdk` multipart upload and binary download paths after the shared APIs are available.
4. **Dependency cleanup**: remove direct `reqwest` dependencies from SDK crates when no longer needed by their implementation.
5. **Compliance check**: audit all Rust SDKs and add a repeatable check or review rule to prevent new unapproved direct HTTP-client construction.

The migration is not part of this ADR's documentation-only change. Each implementation phase should be delivered and validated independently.

## Current known conformance snapshot

At the time this ADR was drafted, the reviewed Rust SDK set was:

| SDK | Shared client usage | Direct `reqwest` usage | Assessment |
|---|---|---|---|
| `audit-service-sdk` | Yes | No | Conforms |
| `iam-service-sdk` | Yes | No | Conforms |
| `notification-service-sdk` | Yes | No | Conforms |
| `token-service-sdk` | Yes | No | Conforms |
| `file-service-sdk` | Yes | Yes, for multipart upload and binary download | Transitional gap; migrate after shared capability work |

This table is a point-in-time audit snapshot, not a substitute for checking the current source before implementation.

## Alternatives considered

### Let each SDK choose its own HTTP client

Rejected. This duplicates transport policy and makes behavior inconsistent across SDKs.

### Require every Rust crate to depend on the shared HTTP client

Rejected. Model-only and protocol-only crates do not perform HTTP and should remain transport-independent.

### Keep direct `reqwest` for unsupported operations

Rejected as a permanent pattern. It preserves a second transport path and makes the shared client incomplete. The appropriate response is to extend the shared transport first. A narrowly scoped, explicitly approved exception remains possible where a genuine protocol constraint makes centralization unsuitable.

## Review and acceptance criteria

This ADR can be accepted when reviewers confirm:

- The scope distinguishes HTTP SDKs from non-HTTP crates.
- The mandatory shared-transport rule and exception process are unambiguous.
- Transport responsibilities are separated from credential lifecycle responsibilities.
- The target capability list covers current SDK requirements without claiming unimplemented functionality.
- The migration plan is independently actionable and does not silently authorize implementation or release work.

## References

- [Rust SDK directory](../../sdk/rust/)
- [digua-http-client](../../sdk/rust/digua-http-client/)
- [file-service-sdk](../../sdk/rust/file-service-sdk/)
- [ADR-010: Rust Crate Namespace Uses Idevance](ADR-010-idevance-rust-crate-namespace.md)
- [ADR index and architecture context](../ai-context.md)
