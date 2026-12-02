# test:logic Baseline — CI Run #206

- Date: 2026-12-02
- Workflow: [Logic Tests (no infra) #206](https://github.com/luqizheng/lmms/actions/runs/46877776464)
- PR: [#68](https://github.com/luqizheng/lmms/pull/68)
- Tested merge commit: `59f36ca491feb5b195e6489099fbcb33b0e6b9d2`
- PR head at run: `ae0909c8fed2bb56c26080d8c3361ef1d842d766`
- Result: passed
- Runner: `ubuntu-26.04`, Linux x64
- Cargo build jobs for Stage A: 4
- Cache: rust-cache post step reported "Cache up-to-date"; the logs do not establish whether this run was a cache hit or a cache miss. Treat cache state as **unknown**, not as a confirmed warm-cache measurement.

## Aggregate timings

| Measurement | Seconds |
|---|---:|
| Stage A — `cargo test --workspace --lib -j 4` | 36.3 |
| Stage B — 25 sequential package invocations (sum of rounded package timings) | 126.7 |
| Script-reported total | **162.8** |

The 0.2-second discrepancy between rounded stage totals and script total is rounding/measurement granularity; the script's total is authoritative.

## Stage B package timings

| Package | Seconds |
|---|---:|
| digua_authz | 2.7 |
| digua_common | 3.5 |
| digua_common_cache | 1.4 |
| digua_common_config | 1.4 |
| digua_common_consul | 1.3 |
| digua_common_crypto | 2.0 |
| digua_common_db | 1.8 |
| digua_common_error | 0.9 |
| digua_common_event | 5.1 |
| digua_common_health | 3.9 |
| digua_common_http | 2.4 |
| digua_common_jwt | 2.1 |
| digua_common_log | 1.3 |
| digua_common_ratelimit | 0.7 |
| digua_common_telemetry | 0.6 |
| digua_common_telemetry_axum | 1.9 |
| digua_common_validator | 0.2 |
| digua_jwt_ctx | 2.6 |
| api_gateway | 12.5 |
| audit_service | 21.3 |
| file_service | 7.3 |
| iam_service | 16.2 |
| notification_service | 13.3 |
| prue_backend | 6.7 |
| token_service | 13.6 |

## Test result counts

The job log contains 95 Rust test-harness result summaries: **640 passed, 0 failed, 2 ignored**, with 0 measured and 0 filtered out. This is the observed count from this run; future comparisons must retain the same selected target set and should compare these counts.

## Interpretation and limitations

- Stage B is approximately 77.8% of reported wall-clock time (sum of rounded package timings divided by script total).
- The slowest Stage B packages are `audit_service` (21.3s), `iam_service` (16.2s), `token_service` (13.6s), `notification_service` (13.3s), and `api_gateway` (12.5s).
- Summing the `finished in ...s` values reported by test harnesses gives approximately 5.21s across Stage B (64 harness result lines), compared with 126.7s of Stage B package wall time. This is not a perfect decomposition (harness durations are not process-level profiling), but it strongly indicates that Cargo orchestration/build/link work, rather than test bodies, dominates Stage B. Stage A harness durations sum to 9.6s across 31 result lines, but those tests may run concurrently, so this sum must not be compared directly with Stage A wall time.
- Package elapsed time includes Cargo invocation/build work as well as test execution. Do not interpret package elapsed as pure test runtime.
- This is one CI sample, not yet a stable warm-cache baseline. Repeat on the same runner class/cache state before accepting a scheduling optimization.
- No peak-RSS measurement was captured. Do not increase package concurrency until memory headroom is measured.

## Next experiment

1. Capture a second comparable run to establish variance/cache state.
2. Investigate why Cargo build/link work is repeated or expensive across the 25 Stage B invocations. Inspect Cargo fingerprint/freshness output and dependency feature graphs before changing invocation shape.
3. Only then evaluate bounded Stage B concurrency (start at 2) on the same runner class, with peak memory and identical test-target verification.
4. Keep Stage A unchanged in the first experiment so the comparison isolates Stage B scheduling.


## Follow-up CI Run #211 (not a comparable baseline)

- Workflow: [Logic Tests (no infra) #211](https://github.com/luqizheng/lmms/actions/runs/46879301431)
- PR head: `9c0928f028ca6b28cecf1b8ea260aeeab457677d`
- Tested merge commit: `d7631415f27f1418a1692b28251ab68560a83f6a` (base commit `544bac5ebcf52039657641826cf773e6886c66c2`)
- Result: passed
- Script-reported total: **228.2s** (Stage A 51.0s; Stage B package timings sum to 177.2s)
- Rust cache: restored a 2.3 GB prefix cache, but **full cache-key match was false**. The log shows extensive recompilation. This run is not a valid warm-cache repeat of #206.
- Test result counts: 97 harness summaries; **646 passed, 0 failed, 2 ignored**, 0 measured, 0 filtered. This differs from #206 (640 passed), so the two runs do not execute identical test sets. The merge base changed between runs; use a fixed base/head commit and verify target counts for future comparisons.

### Consequence

Do not use 228.2s as evidence that the harness instrumentation or baseline change regressed performance. It is confounded by a partial cache restore, a different merge base, and a changed test count. Before measuring optimization, pin the comparison to the same source tree and cache key (or run both variants sequentially in the same job after a controlled clean/warm cycle).



## Same-HEAD Follow-up CI Run #218

- Workflow: [Logic Tests (no infra) #218](https://github.com/luqizheng/lmms/actions/runs/46881446119)
- PR head: `b30ddac6abbca32906247a6ccfe0cf3509627f88`
- Tested merge commit: the PR head merged into base `bedd964e512ac0ebaa28f9dd0640c9213ae85972` (same base as this PR's current target at run time).
- Result: passed; all workflow steps succeeded.
- Cache: **full cache-key match** (`full match: true`), unlike #211.
- Script-reported total: **224.4s**; Stage A 44.0s; Stage B sum of rounded package timings 180.1s.
- Test result counts: 97 harness summaries; **646 passed, 0 failed, 2 ignored**, 0 measured, 0 filtered.
- Runner: Linux x64; Stage A Cargo jobs: 4.

### Interpretation

Run #218 is a valid full-cache observation for the current PR HEAD and gives a repeatable target count relative to #211 (646 passed, 2 ignored). However, it is only one full-cache sample and its total is not directly comparable with #206: #206 ran against a different merge base and had 640 passed, 2 ignored. #218 also shows that Stage B remains the dominant measured phase (180.1s of package wall time). Keep the package timings as diagnostic evidence, not as proof of a specific optimization until a controlled before/after experiment uses the exact same source tree and cache conditions.
