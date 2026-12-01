-- token-service PostgreSQL V008 — 与 mysql/V008__bootstrap_token_digest.sql 对齐。
--
-- 数据转换在 rust_step（db.rs::v008_digest_bootstrap_tokens）完成：
-- token_bootstrap_tokens.token_hash 存量明文 → SHA-256 hex 摘要（幂等可重试）。
-- 本 SQL 文件只建立 marker 哨兵表。
--
-- ⚠️ 注释行不得出现 ASCII 分号（迁移执行器先按分号切分）。

CREATE TABLE IF NOT EXISTS token_migration_v008_applied (
  applied_at TIMESTAMPTZ NOT NULL DEFAULT CURRENT_TIMESTAMP
);
