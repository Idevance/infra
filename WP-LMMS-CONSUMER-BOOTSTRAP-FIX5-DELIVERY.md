# WP-LMMS-CONSUMER-BOOTSTRAP-FIX5 — Versioned digest and seed token length

**Status:** implementation pushed; awaiting CI and independent review  
**Base:** `fix/consumer-bootstrap-fix4-lockwait-rollout`  
**Scope:** resolve the V008 64-hex plaintext ambiguity and align seed token validation with the accepted minimum length.

## Decisions

1. No historical production deployment exists. This change does not preserve compatibility with previously deployed raw-hex digest values.
2. Seed tokens accept 6..=256 Unicode characters. Whitespace and control characters remain forbidden; placeholder detection and duplicate-token rejection remain unchanged.
3. The parser accepts 64-character hexadecimal plaintext. It is not a digest merely because its shape resembles a SHA-256 output. The exact reserved `sha256:<64 hex>` namespace is rejected as user plaintext.
4. Stored digests use an explicit `sha256:<64 lowercase hex>` representation. The prefix is the version discriminator, so plaintext/digest classification is unambiguous and V008 reruns remain idempotent.
5. Randomly generated credentials remain 40-character alphanumeric secrets. Six characters is a compatibility floor, not a security recommendation; production seed values should remain independently generated high-entropy secrets.

## Implementation

- `digest_token` now returns `sha256:<hex>`.
- `is_sha256_digest` recognizes only the explicit versioned representation.
- Seed validation accepts 6..=256 characters, no longer rejects 64-hex values, and reserves the `sha256:<64 hex>` namespace for stored digests.
- Unit tests cover six-character acceptance, five-character rejection, 64-hex acceptance, versioned digest detection, and the updated known SHA-256 vector.
- MySQL and PostgreSQL integration coverage verifies that a 64-hex plaintext row is migrated, stored in versioned form, and still authenticates.
- V008 documentation now describes the explicit version prefix rather than shape-based inference.

## Compatibility / rollout

There is no historical production data to migrate from the previous raw 64-hex representation. Existing development databases containing raw 64-hex digests from an earlier unreleased build must be recreated or reset before testing this branch; they are not treated as already-migrated rows. Normal V008 migration ordering remains in force. Because this is the first production deployment, no legacy production writer exists and the FIX4 stop/drain condition is satisfied by construction; an explicit stop/drain step is only needed if deliberately running mixed-version development/test processes.

## Validation

CI results will be recorded against the final branch head after the pull request is created. No PR is merged by this task.
