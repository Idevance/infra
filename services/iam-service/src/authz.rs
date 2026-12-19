//! IAM authorization policy helpers (WP-IAM-SECURITY-01 FIX-A).
//!
//! Centralizes fail-closed RBAC checks, reserved role protection, platform-only
//! permission isolation, and trusted `cross_tenant` claim derivation.

use axum::http::StatusCode;
use idevance_common_error::AppError;
use idevance_jwt_ctx::Principal;

/// The single trusted platform tenant id where `platform_admin` is allowed to exist.
pub const PLATFORM_TENANT_ID: i64 = 1;

/// System reserved role codes that must not be created, disabled, renamed, or deleted
/// through regular role management APIs.
pub const RESERVED_ROLE_CODES: &[&str] = &["platform_admin", "tenant_admin"];

/// SQL predicate (MySQL & PostgreSQL compatible) selecting only tenant-delegable
/// permissions while excluding platform-only permissions.
pub const TENANT_DELEGABLE_PERM_SQL_PREDICATE: &str = "code NOT LIKE 'IAM_TENANT_%' \
    AND code NOT LIKE 'TOKEN_%' \
    AND code NOT LIKE 'SYS_%' \
    AND code NOT IN ('CFG_CONFIG_REVEAL', 'AUD_LOG_EXPORT')";

/// Returns true if `code` collides with a system reserved role code
/// (case-insensitive, trimmed to prevent whitespace/collation bypass).
pub fn is_reserved_role_code(code: &str) -> bool {
    let normalized = code.trim();
    RESERVED_ROLE_CODES
        .iter()
        .any(|reserved| normalized.eq_ignore_ascii_case(reserved))
}

/// Returns true if `code` is a platform-only permission that must never be
/// auto-granted to a regular tenant's `tenant_admin` or assigned by non-platform admins.
pub fn is_platform_only_permission(code: &str) -> bool {
    let upper = code.trim().to_ascii_uppercase();
    upper.starts_with("IAM_TENANT_")
        || upper.starts_with("TOKEN_")
        || upper.starts_with("SYS_")
        || upper == "CFG_CONFIG_REVEAL"
        || upper == "AUD_LOG_EXPORT"
}

/// Returns true only when `principal` is a trusted platform administrator
/// belonging to the platform tenant (`tenant_id == 1`).
pub fn is_platform_admin(principal: &Principal) -> bool {
    principal.cross_tenant
        && principal.tenant_id == PLATFORM_TENANT_ID
        && principal.has_role("platform_admin")
}

/// Derives the JWT `ct` (`cross_tenant`) claim strictly: only users in the
/// platform tenant (`tenant_id == 1`) holding an active `platform_admin` role
/// in that tenant may receive `ct = true`.
pub fn can_grant_cross_tenant(user_tenant_id: i64, roles: &[String]) -> bool {
    user_tenant_id == PLATFORM_TENANT_ID && roles.iter().any(|r| r == "platform_admin")
}

/// Fail-closed permission check for handlers returning `(StatusCode, &'static str)`.
pub fn require_permission(
    principal: &Principal,
    perm: &str,
) -> Result<(), (StatusCode, &'static str)> {
    if principal.has_permission(perm) {
        Ok(())
    } else {
        Err((StatusCode::FORBIDDEN, "permission denied"))
    }
}

/// Fail-closed permission check for handlers returning `(StatusCode, String)`.
pub fn require_permission_str(
    principal: &Principal,
    perm: &str,
) -> Result<(), (StatusCode, String)> {
    if principal.has_permission(perm) {
        Ok(())
    } else {
        Err((StatusCode::FORBIDDEN, "permission denied".to_string()))
    }
}

/// Fail-closed permission check for handlers returning `AppError`.
pub fn require_permission_app(principal: &Principal, perm: &str) -> Result<(), AppError> {
    if principal.has_permission(perm) {
        Ok(())
    } else {
        Err(AppError::forbidden("IAM_AUTHZ_4001", "permission denied"))
    }
}

/// Requires both trusted platform administrator status and the explicit permission code.
pub fn require_platform_permission(
    principal: &Principal,
    perm: &str,
) -> Result<(), (StatusCode, &'static str)> {
    if !is_platform_admin(principal) || !principal.has_permission(perm) {
        return Err((StatusCode::FORBIDDEN, "permission denied"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mk_principal(
        tenant_id: i64,
        cross_tenant: bool,
        roles: &[&str],
        perms: &[&str],
    ) -> Principal {
        Principal {
            jti: "jti-1".into(),
            user_id: "u-1".into(),
            user_code: "u-1".into(),
            tenant_id,
            cross_tenant,
            dept_id: None,
            roles: roles.iter().map(|s| s.to_string()).collect(),
            permissions: perms.iter().map(|s| s.to_string()).collect(),
        }
    }

    #[test]
    fn reserved_role_codes_case_and_whitespace_insensitive() {
        assert!(is_reserved_role_code("platform_admin"));
        assert!(is_reserved_role_code("PLATFORM_ADMIN"));
        assert!(is_reserved_role_code("  Platform_Admin "));
        assert!(is_reserved_role_code("tenant_admin"));
        assert!(is_reserved_role_code("TENANT_ADMIN"));
        assert!(!is_reserved_role_code("project_admin"));
    }

    #[test]
    fn platform_only_permissions_classified_strictly() {
        assert!(is_platform_only_permission("IAM_TENANT_CREATE"));
        assert!(is_platform_only_permission("TOKEN_BOOTSTRAP_CREATE"));
        assert!(is_platform_only_permission("TOKEN_SERVICE_JWT_GRANT_READ"));
        assert!(is_platform_only_permission("SYS_SETTING_UPDATE"));
        assert!(is_platform_only_permission("CFG_CONFIG_REVEAL"));
        assert!(is_platform_only_permission("AUD_LOG_EXPORT"));
        assert!(!is_platform_only_permission("IAM_USER_CREATE"));
        assert!(!is_platform_only_permission("IAM_ROLE_UPDATE"));
        assert!(!is_platform_only_permission("IAM_PERM_READ"));
        assert!(!is_platform_only_permission("IAM_PERM_ASSIGN"));
        assert!(!is_platform_only_permission("FILE_UPLOAD"));
    }

    #[test]
    fn cross_tenant_only_granted_to_platform_tenant() {
        assert!(can_grant_cross_tenant(1, &["platform_admin".into()]));
        assert!(!can_grant_cross_tenant(2, &["platform_admin".into()]));
        assert!(!can_grant_cross_tenant(1, &["tenant_admin".into()]));
    }

    #[test]
    fn platform_permission_rejects_non_platform_tenant_even_with_perm() {
        let evil_tenant_admin = mk_principal(2, true, &["platform_admin"], &["IAM_TENANT_CREATE"]);
        assert!(require_platform_permission(&evil_tenant_admin, "IAM_TENANT_CREATE").is_err());

        let platform_without_perm = mk_principal(1, true, &["platform_admin"], &[]);
        assert!(require_platform_permission(&platform_without_perm, "IAM_TENANT_CREATE").is_err());

        let valid_platform_admin =
            mk_principal(1, true, &["platform_admin"], &["IAM_TENANT_CREATE"]);
        assert!(require_platform_permission(&valid_platform_admin, "IAM_TENANT_CREATE").is_ok());
    }
}
