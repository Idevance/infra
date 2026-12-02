-- WP-RELEASE-FIX-2 (TEN-P0-1): add tenant_id column and tenant-scoped indexes to all 4 audit tables (MySQL)

ALTER TABLE audit_operation_logs
    ADD COLUMN tenant_id BIGINT NOT NULL DEFAULT 1 COMMENT 'Tenant ID' AFTER id,
    ADD INDEX idx_audit_operation_logs_tenant_created (tenant_id, created_at);

ALTER TABLE audit_login_logs
    ADD COLUMN tenant_id BIGINT NOT NULL DEFAULT 1 COMMENT 'Tenant ID' AFTER id,
    ADD INDEX idx_audit_login_logs_tenant_created (tenant_id, created_at);

ALTER TABLE audit_api_access_logs
    ADD COLUMN tenant_id BIGINT NOT NULL DEFAULT 1 COMMENT 'Tenant ID' AFTER id,
    ADD INDEX idx_audit_api_access_logs_tenant_created (tenant_id, created_at);

ALTER TABLE audit_events
    ADD COLUMN tenant_id BIGINT NOT NULL DEFAULT 1 COMMENT 'Tenant ID' AFTER id,
    ADD INDEX idx_audit_events_tenant_occurred (tenant_id, occurred_at);

CREATE TABLE IF NOT EXISTS audit_migration_v002_applied (
    applied_at DATETIME NOT NULL DEFAULT CURRENT_TIMESTAMP
) ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_unicode_ci;
