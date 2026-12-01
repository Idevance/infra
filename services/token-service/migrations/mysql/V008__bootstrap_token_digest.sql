-- V008: token_bootstrap_tokens.token_hash 明文 → SHA-256 摘要
--（WP-LMMS-CONSUMER-BOOTSTRAP-FIX1）。
--
-- 数据转换在 rust_step（db.rs::v008_digest_bootstrap_tokens）完成：逐行把
-- 非摘要值（存量明文）覆盖为 sha256 hex；64 位纯 hex 视为已摘要跳过。
-- 纯 SQL 无法双方言一致地表达该判别与转换，且要求中断后重跑安全
--（逐行自动提交，已转换行重跑时自然跳过）。
--
-- 本 SQL 文件只建立 marker 哨兵表（rust_step 成功后才会执行到这里，
-- marker 缺失 = 转换未完成）。
--
-- ⚠️ 注释行不得出现 ASCII 分号（迁移执行器先按分号切分）。

CREATE TABLE IF NOT EXISTS token_migration_v008_applied (
  applied_at DATETIME NOT NULL DEFAULT CURRENT_TIMESTAMP
);
