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

## Interpretation and limitations

- Stage B is approximately 77.8% of reported wall-clock time (sum of rounded package timings divided by script total).
- The slowest Stage B packages are `audit_service` (21.3s), `iam_service` (16.2s), `token_service` (13.6s), `notification_service` (13.3s), and `api_gateway` (12.5s).
- The test output itself shows many individual test binaries completing in fractions of a second; package elapsed time includes Cargo invocation/build work as well as test execution. Do not interpret package elapsed as pure test runtime.
- This is one CI sample, not yet a stable warm-cache baseline. Repeat on the same runner class/cache state before accepting a scheduling optimization.
- No peak-RSS measurement was captured. Do not increase package concurrency until memory headroom is measured.

## Next experiment

1. Capture a second comparable run to establish variance/cache state.
2. Inspect Cargo verbose/freshness output and test-binary runtime by package to separate compile/link overhead from actual test work.
3. Only then evaluate bounded Stage B concurrency (start at 2) on the same runner class, with peak memory and identical test-target verification.
4. Keep Stage A unchanged in the first experiment so the comparison isolates Stage B scheduling.
