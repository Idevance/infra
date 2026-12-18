# HTTP-01 Owner Acceptance Record

- Date: 2026-12-18
- Repository: Idevance/infra
- Design: [HTTP-01 Rust Shared HTTP Transport API Design](HTTP-01-rust-shared-http-transport-api-design.md)
- Design version accepted: 0.2
- Design blob at acceptance: `2637057dfee6807f6a2d318562ed437dee7b4d86`
- Decision authority: Project Owner
- Independent review: **Pending**

## Owner decision

The Project Owner explicitly accepts all eleven API decisions in §12 of HTTP-01 version 0.2:

1. Use `http` and `bytes` as the public header/body vocabulary and re-export them from `digua_http_client`.
2. V1 multipart accepts owned `Bytes` parts only; streaming multipart upload remains out of scope.
3. Use the boxed `Stream<Item = Result<Bytes, KudiHttpError>>` response model.
4. Preserve downstream source compatibility with default trait methods returning `Unsupported` for unsupported capabilities.
5. Require a streaming File SDK API for large files; any `Vec<u8>` convenience API must explicitly buffer.
6. The total request timeout covers the complete streaming body lifetime; V1 has no stream-idle timeout.
7. Keep Service JWT provider integration and 401 recovery as separate work.
8. V1 request options contain caller headers only; client-level timeouts remain authoritative and transport-owned headers are reserved.
9. Bounded error-body collection reports truncation explicitly and drops the unread remainder.
10. GET stream retries stop once response status/headers are returned; stream read failures are not transparently retried.
11. Multipart metadata validation rejects header injection and invalid field/filename/content-type input before network I/O.

## Gate interpretation

This record documents **Owner acceptance of the API decisions**. It is not an independent review and does not represent an independent Reviewer approval.

The HTTP-01 design document remains **Proposed** until an independent API/design review is completed, findings (if any) are resolved, and the review outcome is recorded. Per §11 of the design, HTTP-02 implementation must not begin before that independent review gate is satisfied.

This record does not authorize HTTP-02 implementation, dependency changes, File SDK migration, or changes to the separate authentication/token lifecycle.

## Follow-up

- Obtain an independent review of HTTP-01 v0.2 and this Owner acceptance record.
- Record the reviewer identity, reviewed commit/blob, findings, remediation, and final outcome.
- Only after the independent gate passes, update HTTP-01's formal status and begin HTTP-02.
- Continue HTTP-02 through HTTP-05 in the planned sequence, retaining separate PRs and their respective test/review gates.
