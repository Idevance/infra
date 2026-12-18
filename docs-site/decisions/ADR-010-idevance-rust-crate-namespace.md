# ADR-010: Rust Crate Namespace Uses Idevance

- **Status**: Proposed
- **Date**: 2026-12-18
- **Decision owners**: Idevance platform architecture
- **Scope**: The 24 existing Digua-prefixed Rust Cargo packages under `libs/*` and `sdk/rust/*`

## Context

ADR-007 established the `digua_*` namespace for Rust crates as part of a broader multi-ecosystem Digua naming decision. The repository has since evolved, and the product owner has directed that Rust crates in `Idevance/infra` use the Idevance namespace.

The current main-branch baseline contains 24 Rust Cargo packages in `libs/*` and `sdk/rust/*` whose package names use the `digua_*` prefix. The repository also contains service crates under `services/*`, but their package identifiers are already unprefixed service identifiers (for example, `api_gateway` and `iam_service`); they are not part of this namespace migration. The previous ADR's Rust inventory is no longer an accurate snapshot: the current workspace includes `common-consul`, while some previously listed packages are no longer present.

This decision is deliberately limited to Rust Cargo package identifiers. It does not rename the GitHub repository, filesystem directories, Rust service names, Maven coordinates, npm scopes, Docker images, or user-facing product branding.

## Decision

Adopt the `idevance_*` namespace for all 24 existing Digua-prefixed Rust Cargo packages listed below.

1. Every current and future first-party Rust Cargo package in the scoped `libs/*` and `sdk/rust/*` namespace MUST use the `idevance_` prefix in its Cargo `[package].name`.
2. Rust source imports MUST use the corresponding underscore crate identifier, for example `use idevance_common_jwt::...`.
3. Workspace member paths and filesystem directory names remain unchanged. This is a package/crate identifier migration, not a directory rename.
4. All in-repository path dependencies, dependency keys, feature references, Cargo.lock package entries, build scripts, CI checks, documentation, and release metadata that refer to the old Cargo package identifiers MUST be updated consistently.
5. No compatibility alias or duplicate package with the old name will be published as part of this migration. The migration is a coordinated breaking package-name change.
6. This ADR does not authorize publication, registry ownership changes, credential changes, or deployment. Those require separate approval and release gates.

## Current package mapping

The following mapping was verified against the 24 Cargo manifests on the main branch at the time this ADR was drafted. Directory paths remain unchanged.

### Libraries

| Cargo manifest path | Current package name | Target package name |
|---|---|---|
| `libs/authz/Cargo.toml` | `digua_authz` | `idevance_authz` |
| `libs/common/Cargo.toml` | `digua_common` | `idevance_common` |
| `libs/common-cache/Cargo.toml` | `digua_common_cache` | `idevance_common_cache` |
| `libs/common-config/Cargo.toml` | `digua_common_config` | `idevance_common_config` |
| `libs/common-consul/Cargo.toml` | `digua_common_consul` | `idevance_common_consul` |
| `libs/common-crypto/Cargo.toml` | `digua_common_crypto` | `idevance_common_crypto` |
| `libs/common-db/Cargo.toml` | `digua_common_db` | `idevance_common_db` |
| `libs/common-error/Cargo.toml` | `digua_common_error` | `idevance_common_error` |
| `libs/common-event/Cargo.toml` | `digua_common_event` | `idevance_common_event` |
| `libs/common-health/Cargo.toml` | `digua_common_health` | `idevance_common_health` |
| `libs/common-http/Cargo.toml` | `digua_common_http` | `idevance_common_http` |
| `libs/common-jwt/Cargo.toml` | `digua_common_jwt` | `idevance_common_jwt` |
| `libs/common-log/Cargo.toml` | `digua_common_log` | `idevance_common_log` |
| `libs/common-ratelimit/Cargo.toml` | `digua_common_ratelimit` | `idevance_common_ratelimit` |
| `libs/common-telemetry-axum/Cargo.toml` | `digua_common_telemetry_axum` | `idevance_common_telemetry_axum` |
| `libs/common-telemetry/Cargo.toml` | `digua_common_telemetry` | `idevance_common_telemetry` |
| `libs/common-validator/Cargo.toml` | `digua_common_validator` | `idevance_common_validator` |
| `libs/jwt-ctx/Cargo.toml` | `digua_jwt_ctx` | `idevance_jwt_ctx` |

### Rust SDKs

| Cargo manifest path | Current package name | Target package name |
|---|---|---|
| `sdk/rust/audit-service-sdk/Cargo.toml` | `digua_audit_sdk` | `idevance_audit_sdk` |
| `sdk/rust/digua-http-client/Cargo.toml` | `digua_http_client` | `idevance_http_client` |
| `sdk/rust/file-service-sdk/Cargo.toml` | `digua_file_sdk` | `idevance_file_sdk` |
| `sdk/rust/iam-service-sdk/Cargo.toml` | `digua_iam_sdk` | `idevance_iam_sdk` |
| `sdk/rust/notification-service-sdk/Cargo.toml` | `digua_notification_sdk` | `idevance_notification_sdk` |
| `sdk/rust/token-service-sdk/Cargo.toml` | `digua_token_sdk` | `idevance_token_sdk` |

## Explicit non-goals

- Renaming the `Idevance/infra` GitHub repository or organization.
- Renaming filesystem directories, including `sdk/rust/digua-http-client`.
- Renaming Rust service packages under `services/*` (for example, `api_gateway`, `iam_service`) or service registration names.
- Renaming Java Maven groupIds/artifactIds or npm package scopes.
- Renaming Docker images, Compose service names, JWT audiences, environment variable names, or product branding.
- Publishing any package to crates.io or another registry.

## Relationship to ADR-007 and ADR-009

This ADR supersedes **only the Rust Cargo package namespace decision and Rust package mapping** in ADR-007. The remaining Maven, npm, repository, service, Docker, and branding decisions in ADR-007 are unaffected.

ADR-009 defines the shared HTTP transport policy. Its references to `idevance_http_client` are consistent with this namespace decision. ADR-009 does not independently define the namespace mapping.

## Migration and acceptance gates

The implementation is a separate change set and MUST:

1. Re-audit all Cargo manifests and workspace membership against the current main branch.
2. Rename all 24 package identifiers and update every dependent manifest, source import, lockfile entry, script, CI rule, documentation reference, and release metadata.
3. Keep all filesystem paths unchanged unless a separate decision approves path changes.
4. Run `cargo fmt --all -- --check`, `cargo check --workspace`, `cargo test --workspace`, and the repository's relevant CI/release validation.
5. Include a repository-wide stale-reference check that distinguishes Cargo package identifiers from intentionally retained historical references and directory paths.
6. Obtain independent review and passing required CI before merge.
7. Keep registry publication and deployment out of scope until separately authorized.

This ADR is accepted only when the package mapping, limited supersession of ADR-007, and migration gates have been reviewed and approved.
