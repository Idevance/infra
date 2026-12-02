# test:logic Performance Optimization — Baseline First

- Date: 2026-12-02
- Repository: `luqizheng/lmms`
- Base: `main` (LMMS 1.8.6)
- Status: Phase 1 baseline collection; no test semantics or coverage changes.

## 1. Goal

Reduce wall-clock time of `pnpm run test:logic` without reducing test count, assertions, or isolation. Preserve the no-infrastructure contract: no MySQL, PostgreSQL, Redis, Consul, RabbitMQ, or Docker dependency.

## 2. Current execution model (verified)

The entry point is `scripts/test-logic.js`:

1. Stage A: one `cargo test --workspace --lib -j <CARGO_BUILD_JOBS || 4>`.
2. Stage B: 20 sequential Cargo invocations, one per package, each selecting its PURE/MEMORY/SQLITE integration-test targets from `PURE_TEST_FILES`.
3. Every invocation prints elapsed seconds. The performance branch additionally emits a structured JSON timing report and GitHub Actions job summary with Stage A, each Stage B package, total duration, Cargo job count, and runner platform.
4. `--check` validates whitelist file existence and reports unclassified test files; it does not execute tests.
5. GitHub Actions `.github/workflows/logic-tests.yml` currently runs the whitelist check and the full script on an Ubuntu runner with rust-cache and no service containers.

The script uses `spawnSync`, so Stage B package invocations are strictly serial. This is a candidate bottleneck, not yet a proven optimization target.

## 3. Baseline collection (Phase 1)

Use the existing GitHub Actions job as the reproducible baseline before changing execution behavior. The performance branch adds a `test-logic-timings.json` artifact and a job-summary table; neither changes test selection or execution.

Record:
- workflow run URL, commit SHA, runner image, Rust/Cargo versions;
- Stage A duration;
- each Stage B package duration;
- total duration;
- pass/fail and test counts;
- whether the run is a warm-cache run.

Collect at least two warm-cache measurements if runner variability is material. Do not compare a cold-cache run with a warm-cache run. Preserve the raw log/artifact or link the run in the follow-up report.

Local measurement, when available:
- run `pnpm run test:logic` three times with the same toolchain and unchanged checkout;
- record first (cold) run separately from subsequent (warm) runs;
- keep `CARGO_BUILD_JOBS` fixed and record its value;
- do not run competing builds concurrently.

## 4. Candidate optimization order

Only implement a candidate after the baseline identifies its likely payoff.

1. **Stage B Cargo process consolidation / scheduling.** Evaluate reducing repeated Cargo startup and package-serial wall time. Preserve package-specific features (currently `digua_common_config/config-service`), per-target selection, environment scrubbing, failure propagation, and deterministic diagnostics. Do not assume a single multi-package `--test` invocation has equivalent target-selection semantics; prove it with a test matrix first.
2. **Bounded package parallelism.** Consider only if CPU/RAM headroom exists on the actual runner. Keep concurrency configurable and conservative; avoid multiplying linker memory pressure.
3. **Build/cache configuration.** Verify cache hit rates and duplicate compilation before changing rust-cache keys, target directories, or compiler wrappers. Do not enable sccache globally without evidence and runner support.
4. **Slow-test diagnosis.** For unusually slow tests, inspect their own work (RSA, repeated fixture setup, sleeps/timeouts, serialization) and optimize implementation without removing coverage or weakening assertions.

## 5. Hard constraints

- No test deletion, ignore/skip additions, reduced assertions, or weakened test data.
- No dependency on external infrastructure in `test:logic`.
- No broad Repository/Service trait refactor as a test-speed shortcut.
- No unbounded parallelism; respect runner memory.
- No behavior changes to production code solely to improve test timing unless correctness is independently preserved.
- Keep `--check` whitelist governance intact.
- Existing infrastructure integration tests remain outside this command and unchanged.

## 6. Acceptance

For each optimization, compare against the Phase 1 baseline on the same runner class and cache state:
- full suite passes with identical selected test targets;
- test count and assertions are not reduced;
- warm-cache wall time improves by a measurable amount (target >= 15% overall before accepting meaningful scheduling complexity);
- cold-cache behavior and peak memory are checked separately;
- Windows/macOS/Linux command semantics remain valid where supported.

If the baseline does not justify a candidate, document the result and do not implement it.

## 7. Current decision

Phase 1 instrumentation only. The performance branch emits structured timing data and a job summary, with no change to test selection, order, parallelism, assertions, or environment isolation. Obtain a real CI run and inspect the report before choosing the smallest evidence-backed optimization.