# WP-LMMS-CONSUMER-BOOTSTRAP-FIX3 — V008 Lock-Order Repair

**Status:** Implementation pushed for CI / independent review.  
**Base:** `426692ff99fbbd991ef3aefae5eb5e2fb3765b3b` (FIX2 tip)  
**Scope:** V008 migration lock ordering only; FIX2 seed validation, file creation semantics, and deployment-script checks are unchanged.

## Defect addressed

FIX2 could lock a plaintext `owner#old` row while the corresponding main owner was already a digest. Concurrent rotate locks the main row first and then mutates `#old`; the migration's later full-table `FOR UPDATE` could then wait for the main row while rotate waited for `#old`, creating a deadlock cycle.

## Change

- Build deterministic parent-owner and grace-row sets from the initial plaintext pending list.
- Lock every corresponding main owner first, including parents of pending `#old` rows even when those parents already contain a digest.
- Re-read under lock and convert only values still in plaintext form.
- Lock and re-read pending `#old` rows only after all parent locks have been acquired.
- Remove the late full-table `FOR UPDATE` sweep. Its physical lock acquisition order was not guaranteed to match rotate's parent-then-grace order. Existing plaintext rows are covered by the initial pending set; parent locks prevent concurrent rotate from creating a new plaintext grace row during conversion. Seed/create already write digests.
- Keep the bounded three-pass fail-closed behavior for unsupported legacy writers.

## Regression coverage

Added matching MySQL and PostgreSQL integration cases for the critical state: main row already digest, `#old` still plaintext, and a rotate transaction holding the parent lock while V008 starts. The rotate transaction then moves the current parent digest to `#old`, replaces the main digest, and commits; migration must complete without deadlock and preserve both resulting digests.

## Validation

CI is expected to run on this branch. No local test execution is claimed in this report.
