# WP-LMMS-CONSUMER-BOOTSTRAP-FIX3 — V008 Lock-Order Repair

**Status:** READY FOR INDEPENDENT REVIEW.  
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


## FIX4 follow-up — lock-wait evidence and rollout safety

### Database-observed lock-wait tests

The prior fixed-duration `JoinHandle::is_finished()` checks were insufficient evidence: scheduler delay can leave a task unfinished without the database having accepted a lock-waiting statement. FIX4 replaces those checks with backend-native observation while the test transaction deliberately holds the row lock:

- MySQL joins `performance_schema.data_lock_waits` to the requesting row in `performance_schema.data_locks`, scoped by `OBJECT_SCHEMA = DATABASE()` and `OBJECT_NAME = 'token_bootstrap_tokens'`.
- PostgreSQL polls `pg_stat_activity` for a peer backend with `wait_event_type = 'Lock'` and a statement referencing `token_bootstrap_tokens`.
- The test only releases the held transaction after the database itself reports the required waiter count; it fails if the operation finishes first or the observation deadline expires. The real-rotate case requires two concurrent waiters.

This is direct evidence that the migration's production SQL reached a real database lock wait. FIX4 also adds a deterministic integration case that exercises the actual `admin::ops::rotate` path in both dialects: a test transaction holds the parent row; rotate is started first and the database reports its parent-row lock wait; V008 is then started and the database must report two concurrent waiters before the parent lock is released. The test asserts the final main digest, grace digest, and authentication outcomes. The separate parent-first deadlock regression retains a synthetic rotate transaction to isolate the critical state where the main row is already a digest and `#old` remains plaintext.

### Mandatory rollout precondition

No historical production deployment exists for this repository. Therefore the first production rollout has no old token-service instance or background writer, and this condition is satisfied by construction; no separate operator stop/drain step is required for the initial deployment. If V008 is ever run in a deliberately mixed-version development/test environment, stop and drain every old process that can write plaintext `token_hash` before starting the migration. The three-pass rescan remains a bounded defensive check and cannot close the final-empty-scan-to-marker window in such a mixed-version environment.


### FIX4 final CI evidence

Final tested head: `b4c22fa20d094a3837f5d2a32ffd55fda757af71`.

All five required workflows completed successfully:

| Workflow | Run | Result |
|---|---:|---|
| Database Dialect Matrix | `46575120266` | Success — all 7 jobs |
| Logic Tests (no infra) | `46575120319` | Success |
| Core Rust Crate Tests | `46575120187` | Success |
| OpenAPI Generation Validation | `46575120211` | Success |
| Public Release (validation only) | `46575120264` | Success — no publishing |

The Token Service integration job confirms both `v008_parent_first_order_with_real_rotate_path` (MySQL) and `pg_v008_parent_first_order_with_real_rotate_path` (PostgreSQL) passed. The database matrix also passed the existing token-service suite and all other dialect/service jobs.

No PR in this stack has been merged. The remaining gate is independent review and approval of the stacked PR sequence.
