// Auto-generated from contracts/error-codes.yaml
// DO NOT EDIT MANUALLY

export type ErrorCode =
  | 'SYS_INTERNAL_0001'
  | 'SYS_DB_0001'
  | 'SYS_DB_0002'
  | 'SYS_HTTP_0001'
  | 'IAM_AUTH_1001'
  | 'IAM_AUTH_1002'
  | 'IAM_AUTH_1003'
  | 'IAM_AUTH_1004'
  | 'IAM_AUTH_1005'
  | 'IAM_AUTH_1006'
  | 'IAM_AUTH_1007'
  | 'IAM_AUTH_1008'
  | 'IAM_AUTH_1009'
  | 'IAM_VALID_2005'
  | 'IAM_VALID_2006'
  | 'IAM_EXT_9201'
  | 'IAM_EXT_9202'
  | 'IAM_BOOTSTRAP_4001'
  | 'IAM_BOOTSTRAP_4002'
  | 'IAM_BOOTSTRAP_4003'
  | 'IAM_BOOTSTRAP_4004'
  | 'IAM_BOOTSTRAP_4005'
  | 'IAM_BOOTSTRAP_5001'
  | 'IAM_BOOTSTRAP_5002'
  | 'VALID_2001'
  | 'VALID_2002'
  | 'VALID_2003'
  | 'VALID_2004'
  | 'IAM_PERM_3001'
  | 'IAM_PERM_3002'
  | 'CFG_ITEM_1001'
  | 'CFG_NS_2001'
  | 'CFG_VALID_3001'
  | 'CFG_VALID_4001'
  | 'CFG_VALID_4002'
  | 'GW_ROUTE_5001'
  | 'GW_ROUTE_5002'
  | 'GW_RATE_5003'
  | 'AUD_LOG_6001'
  | 'AUD_LOG_6002'
  | 'AUD_LOG_6003'
  | 'FILE_ITEM_1001'
  | 'FILE_ITEM_1002'
  | 'FILE_UPLOAD_2001'
  | 'FILE_UPLOAD_2002'
  | 'FILE_UPLOAD_2003'
  | 'FILE_QUERY_2005'
  | 'FILE_PRESIGN_3001'
  | 'FILE_READ_4001'
  | 'FILE_DELETE_4002'
  | 'PMD_PROJECT_1001'
  | 'PMD_MILESTONE_1002'
  | 'PMD_TASK_1003'
  | 'PMD_PROJECT_3001'
  | 'PMD_TASK_4001'
  | 'PMD_LLM_REFINE_5001'
;

export const ErrorMessages: Record<ErrorCode, string> = {
  'SYS_INTERNAL_0001': 'internal server error',
  'SYS_DB_0001': 'database error',
  'SYS_DB_0002': 'row not found',
  'SYS_HTTP_0001': 'http client error',
  'IAM_AUTH_1001': 'invalid credentials',
  'IAM_AUTH_1002': 'token expired',
  'IAM_AUTH_1003': 'token revoked',
  'IAM_AUTH_1004': 'invalid token',
  'IAM_AUTH_1005': 'missing token',
  'IAM_AUTH_1006': 'password too weak',
  'IAM_AUTH_1007': 'username already exists',
  'IAM_AUTH_1008': 'email already exists',
  'IAM_AUTH_1009': 'invalid or expired token',
  'IAM_VALID_2005': 'email is required',
  'IAM_VALID_2006': 'password required when invitation is disabled',
  'IAM_EXT_9201': 'mail is not configured',
  'IAM_EXT_9202': 'mail delivery failed',
  'IAM_BOOTSTRAP_4001': 'bootstrap is not available',
  'IAM_BOOTSTRAP_4002': 'bootstrap already completed',
  'IAM_BOOTSTRAP_4003': 'invalid bootstrap password',
  'IAM_BOOTSTRAP_4004': 'bootstrap request conflict',
  'IAM_BOOTSTRAP_4005': 'invalid bootstrap request',
  'IAM_BOOTSTRAP_5001': 'bootstrap step failed',
  'IAM_BOOTSTRAP_5002': 'bootstrap dependency unavailable',
  'VALID_2001': 'invalid input',
  'VALID_2002': 'missing required field',
  'VALID_2003': 'invalid phone format',
  'VALID_2004': 'invalid email format',
  'IAM_PERM_3001': 'permission denied',
  'IAM_PERM_3002': 'role not found',
  'CFG_ITEM_1001': 'config item not found',
  'CFG_NS_2001': 'namespace not found',
  'CFG_VALID_3001': 'validation failed',
  'CFG_VALID_4001': 'config key not found',
  'CFG_VALID_4002': 'config parse error',
  'GW_ROUTE_5001': 'route not found',
  'GW_ROUTE_5002': 'service unavailable',
  'GW_RATE_5003': 'rate limit exceeded',
  'AUD_LOG_6001': 'audit log not found',
  'AUD_LOG_6002': 'export format not supported',
  'AUD_LOG_6003': 'export generation failed',
  'FILE_ITEM_1001': 'file not found',
  'FILE_ITEM_1002': 'tenant scope required',
  'FILE_UPLOAD_2001': 'file upload failed',
  'FILE_UPLOAD_2002': 'file too large',
  'FILE_UPLOAD_2003': 'temporary file TTL must be positive',
  'FILE_QUERY_2005': 'invalid query parameter',
  'FILE_PRESIGN_3001': 'presign url expired',
  'FILE_READ_4001': 'file read failed',
  'FILE_DELETE_4002': 'file delete failed',
  'PMD_PROJECT_1001': 'project not found',
  'PMD_MILESTONE_1002': 'milestone not found',
  'PMD_TASK_1003': 'task not found',
  'PMD_PROJECT_3001': 'project code already exists',
  'PMD_TASK_4001': 'invalid task state transition',
  'PMD_LLM_REFINE_5001': 'refine forbidden for caller',
};