-- V007: Bootstrap Token 管理审计（WP-LMMS-SERVICE-AUTH-FIX1）。
--
-- 管理面（routes/bootstrap_token_admin.rs / bootstrap_token_web.rs）的
-- append-only 审计：create / rotate / enable / disable / delete 的成功与
-- 拒绝（denied）均落一行。行形对齐 token_service_jwt_grant_audit（V006，
-- 无 audience 列——Bootstrap Token 没有 audience 维度），后续可平移到
-- 跨服务审计链路。审计记录永不携带 token 明文 / token_hash / JWT。
--
-- 注：Bootstrap Token 本体表已在 V003 建立，本迁移只加审计表

CREATE TABLE IF NOT EXISTS token_bootstrap_token_audit (
  id            BIGINT       NOT NULL AUTO_INCREMENT PRIMARY KEY,
  actor_id      VARCHAR(128) NOT NULL,
  actor_type    VARCHAR(16)  NOT NULL,
  owner         VARCHAR(96)  NOT NULL,
  action        VARCHAR(16)  NOT NULL,
  before_status VARCHAR(16)  NULL,
  after_status  VARCHAR(16)  NULL,
  request_id    VARCHAR(64)  NOT NULL,
  result        VARCHAR(16)  NOT NULL,
  detail        VARCHAR(255) NOT NULL DEFAULT '',
  occurred_at   TIMESTAMP    NOT NULL DEFAULT CURRENT_TIMESTAMP,
  INDEX idx_token_bootstrap_token_audit_owner (owner)
);

-- 哨兵表：与既有迁移 marker 探测逻辑一致。
CREATE TABLE IF NOT EXISTS token_migration_v007_applied (
  applied_at DATETIME NOT NULL DEFAULT CURRENT_TIMESTAMP
);
