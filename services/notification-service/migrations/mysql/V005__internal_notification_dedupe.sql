-- V005：内部服务投递幂等表（POST /notification/internal/notifications）。
-- 主键 (tenant_id, dedupe_key) 保证租户内幂等。announcement_id=0 为事务内占位态（提交前回填）。
CREATE TABLE IF NOT EXISTS ntf_internal_notification_dedupe (
  tenant_id           BIGINT       NOT NULL,
  dedupe_key          VARCHAR(200) NOT NULL,
  payload_fingerprint CHAR(64)     NOT NULL,
  announcement_id     BIGINT       NOT NULL DEFAULT 0,
  recipient_count     BIGINT       NOT NULL DEFAULT 0,
  published_at        DATETIME     NOT NULL,
  created_at          DATETIME     NOT NULL DEFAULT CURRENT_TIMESTAMP,
  PRIMARY KEY (tenant_id, dedupe_key)
) ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_unicode_ci;
