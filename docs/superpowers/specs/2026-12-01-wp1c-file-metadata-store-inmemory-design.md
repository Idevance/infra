# WP-1C-02: File Service Metadata Store Abstraction and InMemory Test Slice

- **Date**: 2026-12-01
- **Baseline**: `github/main` @ `cbc6566fda52b0cdabd8a3ef80e4c444d84c96a5`
- **Scope**: `services/file-service/` metadata read path (`query_files`, `get_file_info`) only.
- **Goal**:
  1. Extract minimal `FileMetadataStore` trait (`query_files`, `get_file_info`) with mandatory `&TenantScope` and explicit `FileMetadataStoreError`.
  2. Keep `SqlFileMetadataStore` SQL text, dialect compatibility (MySQL / PostgreSQL), zero-transaction read behavior, and `FileService` / HTTP APIs completely unchanged.
  3. Expose `InMemoryFileMetadataStore` only under `#[cfg(any(test, feature = "test-kit"))]` (excluded from default production features).
  4. Do not introduce a `Clock` abstraction because metadata reads (`query_files` / `get_file_info`) have no wall-clock dependency.
  5. Add pure normalization L1 unit tests, `file_metadata_store_inmemory_test.rs` (L2, zero DB), and `file_metadata_store_contract_test.rs` (InMemory + real MySQL parity), while retaining all existing 45 tests untouched.
