# HTTP-04 Phase 2: Shared Transport Security Remediation Closeout

- **Status**: Implementation complete; deployment-dependent F5 acceptance remains open
- **Date**: 2026-12-19
- **Implementation baseline**: `main@f7343c54afd08a6447f6def396348f98006b0ea4`
- **Closeout baseline**: `main@1395f5775122bab0b040d366035534c01e2517dc`
- **Assessment**: [HTTP-04 Phase 1 security assessment, PR #88](https://github.com/Idevance/infra/pull/88)
- **Implementation PRs**: [PR #90](https://github.com/Idevance/infra/pull/90), [PR #91](https://github.com/Idevance/infra/pull/91)

## 1. Executive disposition

HTTP-04 Phase 2 code remediation for F1–F4 and the credential-redirect concern is merged into `main`.

**Overall HTTP-04 status: ACCEPT WITH CONDITIONS.** The repository-level remediation is complete, but HTTP-04 must not be represented as fully security-accepted for production until deployment owners provide evidence for F5. This closeout does not infer deployment properties from the repository or CI.

## 2. Finding disposition

| Finding | Severity | Disposition | Evidence |
|---|---|---|---|
| F1 — token response body retained in Auth error | P1 | **Remediated** | PR #90: empty-access-token errors set `details=None`; regression test echoes refresh-token and client-secret sentinels and checks details, Debug and Display. |
| F2 — arbitrary non-2xx body retained in public error details | P1 | **Remediated** | PR #90: shared status classifier discards body content; file-service SDK no longer constructs body/hex previews in public errors; regression tests check details, Debug and Display. |
| Redirect replay of credential-bearing POST | Security hardening | **Remediated** | PR #91: reqwest redirect policy is explicitly disabled; 307 integration test verifies the redirect target receives no request. All 3xx responses are surfaced to callers. |
| F3 — unbounded text response buffering | P2 | **Remediated** | PR #91: text responses are streamed into a 1 MiB bounded buffer; Content-Length is an early rejection hint and incremental byte counting is authoritative. Exact-limit, over-limit and chunked tests added. |
| F4 — URL user-info survives diagnostic redaction | P2 | **Remediated** | PR #91: parsed diagnostic URLs remove username, password, query and fragment; parse failures return a fixed placeholder; tests cover credentials and IPv6. |
| F5 — token endpoint transport trust boundary | Conditional | **OPEN — deployment evidence required** | Code documentation states the default endpoint uses HTTP and deployments MUST provide an authenticated, integrity-protected and confidential service-to-service channel. No production deployment evidence was available in this repository review. |

## 3. Implementation details and accepted compatibility decisions

### F1/F2 error compatibility

The public `details: Option<String>` fields remain in the error variants for source compatibility. They are set to `None` for the affected token-response and status-classification paths. Raw server-controlled response bodies are not retained in these public error values, and the regression tests assert that sentinels do not appear in Debug or Display.

This is a deliberate compatibility-preserving implementation of the safety requirement. Removing the public fields outright is not part of this remediation and would require a separately reviewed breaking API change.

### Redirect behavior

The shared reqwest client uses `Policy::none()`, so redirects are disabled for all request methods, not only token acquisition. This is intentionally broader than a token-only policy: it prevents credential-bearing POST replay without adding a weaker per-call escape hatch. Callers that previously relied on automatic redirects must handle 3xx responses explicitly. The integration test verifies a 307 response is surfaced and no request reaches the redirect target.

### F3 response-size boundary

The 1 MiB limit applies to the shared text-response collection path. It is enforced on raw bytes during chunk collection, before lossy UTF-8 decoding. The existing byte/binary and caller-owned streaming APIs retain their prior semantics and are not claimed to be bounded by this text-path change.

## 4. CI evidence

The following GitHub Actions workflows completed successfully for PR #91's exact head `d707bf612d20b6647285d6a353d718f231236c3f`:

| Workflow | Run | Result |
|---|---:|---|
| Core Rust Crate Tests | #413 | success |
| OpenAPI Generation Validation | #449 | success |
| Public Release | #332 | success |
| Database Dialect Matrix | #505 | success |
| Logic Tests (no infra) | #329 | success |

PR #90's full CI also completed successfully before its merge. The merge commits are:

- PR #90: `ca4c82d68c986a3a7691c947a41c2e26495fa54b`
- PR #91: `1395f5775122bab0b040d366035534c01e2517dc`

CI proves the repository's configured checks passed; it does not prove production network topology, service identity, or transport encryption.

## 5. F5 deployment acceptance gate

F5 remains open until the deployment owner supplies reviewable, non-secret evidence for the actual production path used by the token client. The evidence package must establish:

1. **Actual endpoint and route**: the effective token endpoint and the network path from the workload to the token service, including any sidecar, gateway or service-mesh hop.
2. **Peer authentication**: how the client authenticates the token-service peer and validates its identity (for example, verified mTLS identity and certificate validation).
3. **Confidentiality and integrity in transit**: evidence that the credential-bearing hop is encrypted and integrity-protected end to end across the relevant network segment. Plain HTTP is acceptable only when a verified deployment layer supplies these properties.
4. **Policy enforcement**: the policy/configuration that prevents an alternate plaintext or unauthenticated route, plus the relevant workload identity and destination binding.
5. **Operational assurance**: certificate/key issuance, rotation and expiry handling, and a runtime/deployment verification showing that the policy is active.

Evidence may be redacted to remove secrets, private keys, tokens and unrelated infrastructure details. It must retain enough identifiers, policy semantics, timestamps/version information and verification output for an independent reviewer to confirm the control. A statement that traffic is “inside the cluster” or “internal” is not sufficient.

**F5 acceptance rule:** PASS only when all five evidence areas are reviewed and establish an authenticated, integrity-protected and confidential channel for the actual credential-bearing hop. Otherwise F5 remains OPEN and production acceptance remains conditional. If the deployment cannot establish those properties, the endpoint must be moved to a transport/configuration that does.

## 6. Final conclusion

- **F1:** PASS — remediated in merged PR #90.
- **F2:** PASS — remediated in merged PR #90.
- **Redirect replay:** PASS — remediated in merged PR #91.
- **F3:** PASS — remediated in merged PR #91.
- **F4:** PASS — remediated in merged PR #91.
- **F5:** PENDING — deployment evidence has not been supplied or verified.

**HTTP-04 Phase 2 repository implementation: COMPLETE.**  
**HTTP-04 overall production security acceptance: ACCEPT WITH CONDITIONS, pending F5 evidence.**

No claim is made that production deployment controls have been inspected or that F5 has passed.
