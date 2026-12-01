# WP-1C-01: Token Service Store Abstraction and InMemory Test Slice

- **Date**: 2026-12-01
- **Scope**: `services/token-service/` only
- **Goal**: Extract minimal `TokenStore` trait covering `revoke`, `refresh_marker`, and `auth_code`, keep `SqlTokenStore` behavior unchanged, add `InMemoryTokenStore` + `ManualClock` behind explicit `test-kit` feature, and add pure L2 business tests + dual-implementation contract tests.
- **Details**: See `docs/testing/wp1c-token-store/01-stage-a-analysis.md`, `02-architecture-and-next-steps.md`, and `03-performance-and-delivery-report.md`.
