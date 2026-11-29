-- V011: Bootstrap 初始化状态记录（WP-BOOTSTRAP-01 / SIMPLIFY）。
--
-- iam_bootstrap_init_requests：初始化流程的步骤进度记录。Bootstrap 按
-- 单实例、单请求、顺序执行实现：首个请求创建一条记录，每完成一个 Step
-- 立即持久化到 steps JSON；服务器重启后不自动恢复，用户再次访问同一
-- Bootstrap URL 时读取该记录继续未完成的步骤。
--
-- 并发仲裁相关结构（原 gate 控制行 / execution_owner / execution_epoch /
-- lease_expires_at / winner_request_id）已随并发控制机制一并移除：
-- 首管理员唯一性由 V012 的 admin_user_id 单值列 + 唯一索引保证。
--
-- ⚠️ 迁移执行器先按 ASCII 分号切分、再剥离 -- 注释行，注释里不能出现分号。

CREATE TABLE IF NOT EXISTS iam_bootstrap_init_requests (
    id BIGINT NOT NULL AUTO_INCREMENT PRIMARY KEY,
    status VARCHAR(16) NOT NULL DEFAULT 'running',
    steps JSON NULL,
    started_at DATETIME(6) NULL,
    finished_at DATETIME(6) NULL,
    last_error VARCHAR(255) NULL,
    created_at DATETIME(6) NOT NULL DEFAULT CURRENT_TIMESTAMP(6),
    updated_at DATETIME(6) NOT NULL DEFAULT CURRENT_TIMESTAMP(6) ON UPDATE CURRENT_TIMESTAMP(6))
;

CREATE INDEX idx_iam_bootstrap_init_requests_status ON iam_bootstrap_init_requests (status)
;
