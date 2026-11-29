-- V012: Bootstrap 首管理员认领列（WP-BOOTSTRAP-01 / SIMPLIFY）。
--
-- iam_bootstrap_init_requests.admin_user_id：S02 事务内认领的
-- 首管理员 user id（非敏感业务元数据，可持久化）。用途：
--   1. S03/S04 无凭据恢复：按认领的 user id 绑定角色，恢复请求无需
--      重新提交管理员凭据；
--   2. 首管理员唯一性：单行单值 + 唯一索引——整个 Bootstrap 只绑定
--      一个首管理员。
--
-- ⚠️ 迁移执行器先按 ASCII 分号切分、再剥离 -- 注释行，注释里不能出现分号。

ALTER TABLE iam_bootstrap_init_requests
    ADD COLUMN admin_user_id VARCHAR(36) NULL
;

-- 唯一索引：一个管理员用户只能被一个 Bootstrap run 认领（NULL 不参与
-- MySQL 唯一约束，未认领的多行共存）。
CREATE UNIQUE INDEX uk_iam_bootstrap_admin_user
    ON iam_bootstrap_init_requests (admin_user_id)
;

-- ALTER 型迁移无天然业务表可探测，建哨兵表（与 V004~V010 约定一致）。
CREATE TABLE IF NOT EXISTS iam_migration_v012_applied (
    applied_at DATETIME(6) NOT NULL DEFAULT CURRENT_TIMESTAMP(6))
;
