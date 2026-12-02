-- WP-RELEASE-FIX-2 (TEN-P0-1): add tenant_id column and tenant-scoped indexes to all 4 audit tables (PostgreSQL)

ALTER TABLE audit_operation_logs
    ADD COLUMN IF NOT EXISTS tenant_id BIGINT NOT NULL DEFAULT 1;
CREATE INDEX IF NOT EXISTS idx_audit_operation_logs_tenant_created
    ON audit_operation_logs (tenant_id, created_at);

ALTER TABLE audit_login_logs
    ADD COLUMN IF NOT EXISTS tenant_id BIGINT NOT NULL DEFAULT 1;
CREATE INDEX IF NOT EXISTS idx_audit_login_logs_tenant_created
    ON audit_login_logs (tenant_id, created_at);

ALTER TABLE audit_api_access_logs
    ADD COLUMN IF NOT EXISTS tenant_id BIGINT NOT NULL DEFAULT 1;
CREATE INDEX IF NOT EXISTS idx_audit_api_access_logs_tenant_created
    ON audit_api_access_logs (tenant_id, created_at);

ALTER TABLE audit_events
    ADD COLUMN IF NOT EXISTS tenant_id BIGINT NOT NULL DEFAULT 1;
CREATE INDEX IF NOT EXISTS idx_audit_events_tenant_occurred
    ON audit_events (tenant_id, occurred_at);

CREATE TABLE IF NOT EXISTS audit_migration_v002_applied (
    applied_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
);
