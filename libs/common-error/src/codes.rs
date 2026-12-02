// Auto-generated from contracts/error-codes.yaml
// DO NOT EDIT MANUALLY

/// Error code constants
#[allow(clippy::module_inception)]
pub mod codes {
    /// internal server error
    pub const SYS_INTERNAL_0001: &str = "SYS_INTERNAL_0001";
    /// database error
    pub const SYS_DB_0001: &str = "SYS_DB_0001";
    /// row not found
    pub const SYS_DB_0002: &str = "SYS_DB_0002";
    /// http client error
    pub const SYS_HTTP_0001: &str = "SYS_HTTP_0001";
    /// invalid credentials
    pub const IAM_AUTH_1001: &str = "IAM_AUTH_1001";
    /// token expired
    pub const IAM_AUTH_1002: &str = "IAM_AUTH_1002";
    /// token revoked
    pub const IAM_AUTH_1003: &str = "IAM_AUTH_1003";
    /// invalid token
    pub const IAM_AUTH_1004: &str = "IAM_AUTH_1004";
    /// missing token
    pub const IAM_AUTH_1005: &str = "IAM_AUTH_1005";
    /// password too weak
    pub const IAM_AUTH_1006: &str = "IAM_AUTH_1006";
    /// username already exists
    pub const IAM_AUTH_1007: &str = "IAM_AUTH_1007";
    /// email already exists
    pub const IAM_AUTH_1008: &str = "IAM_AUTH_1008";
    /// invalid or expired token
    pub const IAM_AUTH_1009: &str = "IAM_AUTH_1009";
    /// email is required
    pub const IAM_VALID_2005: &str = "IAM_VALID_2005";
    /// password required when invitation is disabled
    pub const IAM_VALID_2006: &str = "IAM_VALID_2006";
    /// mail is not configured
    pub const IAM_EXT_9201: &str = "IAM_EXT_9201";
    /// mail delivery failed
    pub const IAM_EXT_9202: &str = "IAM_EXT_9202";
    /// bootstrap is not available
    pub const IAM_BOOTSTRAP_4001: &str = "IAM_BOOTSTRAP_4001";
    /// bootstrap already completed
    pub const IAM_BOOTSTRAP_4002: &str = "IAM_BOOTSTRAP_4002";
    /// invalid bootstrap password
    pub const IAM_BOOTSTRAP_4003: &str = "IAM_BOOTSTRAP_4003";
    /// bootstrap request conflict
    pub const IAM_BOOTSTRAP_4004: &str = "IAM_BOOTSTRAP_4004";
    /// invalid bootstrap request
    pub const IAM_BOOTSTRAP_4005: &str = "IAM_BOOTSTRAP_4005";
    /// bootstrap step failed
    pub const IAM_BOOTSTRAP_5001: &str = "IAM_BOOTSTRAP_5001";
    /// bootstrap dependency unavailable
    pub const IAM_BOOTSTRAP_5002: &str = "IAM_BOOTSTRAP_5002";
    /// invalid input
    pub const VALID_2001: &str = "VALID_2001";
    /// missing required field
    pub const VALID_2002: &str = "VALID_2002";
    /// invalid phone format
    pub const VALID_2003: &str = "VALID_2003";
    /// invalid email format
    pub const VALID_2004: &str = "VALID_2004";
    /// permission denied
    pub const IAM_PERM_3001: &str = "IAM_PERM_3001";
    /// role not found
    pub const IAM_PERM_3002: &str = "IAM_PERM_3002";
    /// config item not found
    pub const CFG_ITEM_1001: &str = "CFG_ITEM_1001";
    /// namespace not found
    pub const CFG_NS_2001: &str = "CFG_NS_2001";
    /// validation failed
    pub const CFG_VALID_3001: &str = "CFG_VALID_3001";
    /// config key not found
    pub const CFG_VALID_4001: &str = "CFG_VALID_4001";
    /// config parse error
    pub const CFG_VALID_4002: &str = "CFG_VALID_4002";
    /// route not found
    pub const GW_ROUTE_5001: &str = "GW_ROUTE_5001";
    /// service unavailable
    pub const GW_ROUTE_5002: &str = "GW_ROUTE_5002";
    /// rate limit exceeded
    pub const GW_RATE_5003: &str = "GW_RATE_5003";
    /// audit log not found
    pub const AUD_LOG_6001: &str = "AUD_LOG_6001";
    /// export format not supported
    pub const AUD_LOG_6002: &str = "AUD_LOG_6002";
    /// export generation failed
    pub const AUD_LOG_6003: &str = "AUD_LOG_6003";
    /// file not found
    pub const FILE_ITEM_1001: &str = "FILE_ITEM_1001";
    /// tenant scope required
    pub const FILE_ITEM_1002: &str = "FILE_ITEM_1002";
    /// file upload failed
    pub const FILE_UPLOAD_2001: &str = "FILE_UPLOAD_2001";
    /// file too large
    pub const FILE_UPLOAD_2002: &str = "FILE_UPLOAD_2002";
    /// temporary file TTL must be positive
    pub const FILE_UPLOAD_2003: &str = "FILE_UPLOAD_2003";
    /// invalid query parameter
    pub const FILE_QUERY_2005: &str = "FILE_QUERY_2005";
    /// presign url expired
    pub const FILE_PRESIGN_3001: &str = "FILE_PRESIGN_3001";
    /// file read failed
    pub const FILE_READ_4001: &str = "FILE_READ_4001";
    /// file delete failed
    pub const FILE_DELETE_4002: &str = "FILE_DELETE_4002";
    /// project not found
    pub const PMD_PROJECT_1001: &str = "PMD_PROJECT_1001";
    /// milestone not found
    pub const PMD_MILESTONE_1002: &str = "PMD_MILESTONE_1002";
    /// task not found
    pub const PMD_TASK_1003: &str = "PMD_TASK_1003";
    /// project code already exists
    pub const PMD_PROJECT_3001: &str = "PMD_PROJECT_3001";
    /// invalid task state transition
    pub const PMD_TASK_4001: &str = "PMD_TASK_4001";
    /// refine forbidden for caller
    pub const PMD_LLM_REFINE_5001: &str = "PMD_LLM_REFINE_5001";
}

/// Get message for error code
pub fn message(code: &str) -> &str {
    match code {
        "SYS_INTERNAL_0001" => "internal server error",
        "SYS_DB_0001" => "database error",
        "SYS_DB_0002" => "row not found",
        "SYS_HTTP_0001" => "http client error",
        "IAM_AUTH_1001" => "invalid credentials",
        "IAM_AUTH_1002" => "token expired",
        "IAM_AUTH_1003" => "token revoked",
        "IAM_AUTH_1004" => "invalid token",
        "IAM_AUTH_1005" => "missing token",
        "IAM_AUTH_1006" => "password too weak",
        "IAM_AUTH_1007" => "username already exists",
        "IAM_AUTH_1008" => "email already exists",
        "IAM_AUTH_1009" => "invalid or expired token",
        "IAM_VALID_2005" => "email is required",
        "IAM_VALID_2006" => "password required when invitation is disabled",
        "IAM_EXT_9201" => "mail is not configured",
        "IAM_EXT_9202" => "mail delivery failed",
        "IAM_BOOTSTRAP_4001" => "bootstrap is not available",
        "IAM_BOOTSTRAP_4002" => "bootstrap already completed",
        "IAM_BOOTSTRAP_4003" => "invalid bootstrap password",
        "IAM_BOOTSTRAP_4004" => "bootstrap request conflict",
        "IAM_BOOTSTRAP_4005" => "invalid bootstrap request",
        "IAM_BOOTSTRAP_5001" => "bootstrap step failed",
        "IAM_BOOTSTRAP_5002" => "bootstrap dependency unavailable",
        "VALID_2001" => "invalid input",
        "VALID_2002" => "missing required field",
        "VALID_2003" => "invalid phone format",
        "VALID_2004" => "invalid email format",
        "IAM_PERM_3001" => "permission denied",
        "IAM_PERM_3002" => "role not found",
        "CFG_ITEM_1001" => "config item not found",
        "CFG_NS_2001" => "namespace not found",
        "CFG_VALID_3001" => "validation failed",
        "CFG_VALID_4001" => "config key not found",
        "CFG_VALID_4002" => "config parse error",
        "GW_ROUTE_5001" => "route not found",
        "GW_ROUTE_5002" => "service unavailable",
        "GW_RATE_5003" => "rate limit exceeded",
        "AUD_LOG_6001" => "audit log not found",
        "AUD_LOG_6002" => "export format not supported",
        "AUD_LOG_6003" => "export generation failed",
        "FILE_ITEM_1001" => "file not found",
        "FILE_ITEM_1002" => "tenant scope required",
        "FILE_UPLOAD_2001" => "file upload failed",
        "FILE_UPLOAD_2002" => "file too large",
        "FILE_UPLOAD_2003" => "temporary file TTL must be positive",
        "FILE_QUERY_2005" => "invalid query parameter",
        "FILE_PRESIGN_3001" => "presign url expired",
        "FILE_READ_4001" => "file read failed",
        "FILE_DELETE_4002" => "file delete failed",
        "PMD_PROJECT_1001" => "project not found",
        "PMD_MILESTONE_1002" => "milestone not found",
        "PMD_TASK_1003" => "task not found",
        "PMD_PROJECT_3001" => "project code already exists",
        "PMD_TASK_4001" => "invalid task state transition",
        "PMD_LLM_REFINE_5001" => "refine forbidden for caller",
        _ => "unknown error",
    }
}

use crate::ErrorKind;

/// Get ErrorKind for error code
pub fn kind(code: &str) -> ErrorKind {
    match code {
        "SYS_INTERNAL_0001" => ErrorKind::Internal,
        "SYS_DB_0001" => ErrorKind::Internal,
        "SYS_DB_0002" => ErrorKind::NotFound,
        "SYS_HTTP_0001" => ErrorKind::External,
        "IAM_AUTH_1001" => ErrorKind::Unauthorized,
        "IAM_AUTH_1002" => ErrorKind::Unauthorized,
        "IAM_AUTH_1003" => ErrorKind::Unauthorized,
        "IAM_AUTH_1004" => ErrorKind::Unauthorized,
        "IAM_AUTH_1005" => ErrorKind::Unauthorized,
        "IAM_AUTH_1006" => ErrorKind::BadRequest,
        "IAM_AUTH_1007" => ErrorKind::Conflict,
        "IAM_AUTH_1008" => ErrorKind::Conflict,
        "IAM_AUTH_1009" => ErrorKind::BadRequest,
        "IAM_VALID_2005" => ErrorKind::BadRequest,
        "IAM_VALID_2006" => ErrorKind::BadRequest,
        "IAM_EXT_9201" => ErrorKind::Internal,
        "IAM_EXT_9202" => ErrorKind::External,
        "IAM_BOOTSTRAP_4001" => ErrorKind::NotFound,
        "IAM_BOOTSTRAP_4002" => ErrorKind::NotFound,
        "IAM_BOOTSTRAP_4003" => ErrorKind::Forbidden,
        "IAM_BOOTSTRAP_4004" => ErrorKind::Conflict,
        "IAM_BOOTSTRAP_4005" => ErrorKind::BadRequest,
        "IAM_BOOTSTRAP_5001" => ErrorKind::Internal,
        "IAM_BOOTSTRAP_5002" => ErrorKind::External,
        "VALID_2001" => ErrorKind::BadRequest,
        "VALID_2002" => ErrorKind::BadRequest,
        "VALID_2003" => ErrorKind::BadRequest,
        "VALID_2004" => ErrorKind::BadRequest,
        "IAM_PERM_3001" => ErrorKind::Forbidden,
        "IAM_PERM_3002" => ErrorKind::NotFound,
        "CFG_ITEM_1001" => ErrorKind::NotFound,
        "CFG_NS_2001" => ErrorKind::NotFound,
        "CFG_VALID_3001" => ErrorKind::BadRequest,
        "CFG_VALID_4001" => ErrorKind::NotFound,
        "CFG_VALID_4002" => ErrorKind::Internal,
        "GW_ROUTE_5001" => ErrorKind::NotFound,
        "GW_ROUTE_5002" => ErrorKind::External,
        "GW_RATE_5003" => ErrorKind::TooManyRequests,
        "AUD_LOG_6001" => ErrorKind::NotFound,
        "AUD_LOG_6002" => ErrorKind::BadRequest,
        "AUD_LOG_6003" => ErrorKind::Internal,
        "FILE_ITEM_1001" => ErrorKind::NotFound,
        "FILE_ITEM_1002" => ErrorKind::Forbidden,
        "FILE_UPLOAD_2001" => ErrorKind::Internal,
        "FILE_UPLOAD_2002" => ErrorKind::BadRequest,
        "FILE_UPLOAD_2003" => ErrorKind::BadRequest,
        "FILE_QUERY_2005" => ErrorKind::BadRequest,
        "FILE_PRESIGN_3001" => ErrorKind::Unauthorized,
        "FILE_READ_4001" => ErrorKind::Internal,
        "FILE_DELETE_4002" => ErrorKind::Internal,
        "PMD_PROJECT_1001" => ErrorKind::NotFound,
        "PMD_MILESTONE_1002" => ErrorKind::NotFound,
        "PMD_TASK_1003" => ErrorKind::NotFound,
        "PMD_PROJECT_3001" => ErrorKind::Conflict,
        "PMD_TASK_4001" => ErrorKind::BadRequest,
        "PMD_LLM_REFINE_5001" => ErrorKind::Forbidden,
        _ => ErrorKind::Internal,
    }
}
