# LMMS Plan

## Deferred follow-ups

### FIX-B: enforce `PermEpochCache` capacity in event updates

- **Related PR:** [#61](https://github.com/luqizheng/lmms/pull/61) — WP-IAM-SECURITY-01 FIX-B (IAM-P0-3 / IAM-P0-4).
- **Finding:** `PermEpochCache::set()` enforces `max_entries`, but `update_if_greater()` inserts/updates entries without applying the same capacity bound. A sustained stream of distinct `iam.permission.changed` user IDs could therefore grow the cache beyond its configured maximum.
- **Disposition:** Deferred by user instruction. Do not change the implementation while the current PR batch is still being merged.
- **When:** After all currently tracked PRs in this batch have been merged.
- **Follow-up:** Apply the same bounded-capacity/eviction policy to `update_if_greater()` (prefer sharing one insertion helper with `set()`), add a regression test proving the cache never exceeds its configured capacity under event-driven updates, then run the relevant Rust tests and CI.
- **Status:** Pending — intentionally not fixed yet.
