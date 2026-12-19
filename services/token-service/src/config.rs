//! token-service config loader.
//!
//! ```text
//! Priority: env > yaml file > Config::default()
//! ```
//!
//! Historical note (2026-07): earlier versions of this file used
//! `idevance_common_config::Loader`, which layered `config::Environment::with_prefix
//! ("TOKEN").separator("_")` on top of the yaml source. That auto-binder
//! treats **every** `_` in an env var name as a nesting separator, so
//! `TOKEN_DATABASE_DB_TYPE` unbindingly resolved to path
//! `database.db.type` — never `database.db_type`. YAML with `db_type` +
//! env `TOKEN_DATABASE_DB_TYPE` would silently disagree, and serde would
//! then blame the yaml for a "missing field `db_type`".
//!
//! We now match the shape used by iam-service / notification-service:
//! parse yaml with serde, then explicitly overlay a hand-written list of
//! env vars. Failed env parses log + fall through instead of crashing.
//! The merged struct is then validated with a hard fail on missing
//! deployment-critical fields.
//!
//! The `apply_env_overrides` fn takes an env-source closure so it can be
//! unit-tested against a `HashMap` without touching the process-wide env
//! table. `main.rs` also uses this closure hook to layer optional
//! `config-service` fetched values *underneath* process env, so ops env
//! vars still win.

use anyhow::{Context, Result};
use serde::Deserialize;
use std::fs;

pub const DEFAULT_CONFIG_PATH: &str = "config/config.yaml";

// ─────────────────────────────────────────────────────────────────────────────
// Types
// ─────────────────────────────────────────────────────────────────────────────

#[derive(Debug, Clone, Copy, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum DbType {
    Mysql,
    /// 本轮新增：连接池按 `url` 的 scheme 判定方言（`postgres://` / `postgresql://`），
    /// `db_type` 仅作为配置可读性与校验用途，不参与建池分支。
    Postgres,
}

#[derive(Debug, Clone, Deserialize)]
pub struct ServerCfg {
    pub host: String,
    pub port: u16,
}

#[derive(Debug, Clone, Deserialize)]
pub struct DatabaseCfg {
    pub db_type: DbType,
    #[serde(default)]
    pub url: String,
    pub max_connections: u32,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct ConsulCfg {
    pub addr: String,
    pub service_name: String,
    pub service_id_file: String,
}

impl Default for ConsulCfg {
    fn default() -> Self {
        Self {
            addr: "http://localhost:8500".into(),
            service_name: "token-service".into(),
            service_id_file: "/tmp/token-service-id".into(),
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct Config {
    pub server: ServerCfg,
    pub database: DatabaseCfg,
    pub consul: ConsulCfg,
    pub jwt_private_key_path: String,
    pub jwt_public_key_path: String,
    /// Keystore file (all signing keys, active + retiring + retired).
    /// Empty = derive as `keystore.json` next to `jwt_private_key_path`
    /// (env: TOKEN_JWT_KEYSTORE_PATH). See keystore.rs / 2026-11-23 spec.
    #[serde(default)]
    pub jwt_keystore_path: String,
    /// Minimum seconds a key must stay `retired` before deletion — tokens
    /// signed by it may still be unexpired. Defaults to the refresh TTL.
    #[serde(default)]
    pub jwt_min_retention_sec: i64,
    pub issuer: String,
    pub default_access_ttl_sec: i64,
    pub default_refresh_ttl_sec: i64,
    pub default_resource_ttl_sec: i64,
    pub user_service_url: String,
    /// WP-LMMS-SERVICE-JWT-AUDIENCE-ADMIN-02 (P1-01)：允许管理 service-jwt
    /// audience grants 的 **service-jwt 主体清单**（canonical bootstrap owner，
    /// 逗号分隔）。空 = fail-closed：任何 service-jwt 都不能调用
    /// `/admin/service-jwt-grants*` 管理面（Web UI 的 user-jwt + 权限码入口
    /// 不受影响）。env：`TOKEN_SERVICE_JWT_GRANT_ADMINS`。
    #[serde(default)]
    pub service_jwt_grant_admins: Vec<String>,
    /// WP-LMMS-SERVICE-AUTH-FIX1：允许管理 **Bootstrap Token** 的 service-jwt
    /// 主体清单（canonical bootstrap owner，逗号分隔）。与 grant 清单
    /// **完全独立**（能管 grant ≠ 能管服务身份凭据）。空 = fail-closed：
    /// 任何 service-jwt 都不能调用 `/admin/bootstrap-tokens*`（Web UI 的
    /// user-jwt + 权限码入口不受影响）。env：
    /// `TOKEN_SERVICE_BOOTSTRAP_TOKEN_ADMINS`。
    #[serde(default)]
    pub service_jwt_bootstrap_token_admins: Vec<String>,
    /// WP-IAM-SECURITY-01 FIX-E (IAM-P1-2): allowlist for `/admin/keys*`. Empty = fail-closed.
    #[serde(default)]
    pub key_admins: Vec<String>,
    /// Allowlist for `/admin/oauth-clients*`, `/api-keys`, `/tokens/resource`. Empty = fail-closed.
    #[serde(default)]
    pub oauth_client_admins: Vec<String>,
    /// Allowlist for `/tokens/user-jwt`. Defaults to `["iam-service"]`.
    #[serde(default = "default_iam_only_callers")]
    pub user_jwt_callers: Vec<String>,
    /// Allowlist for `/internal/bootstrap/*`. Defaults to `["iam-service"]`.
    #[serde(default = "default_iam_only_callers")]
    pub internal_bootstrap_callers: Vec<String>,
    /// WP-IAM-SECURITY-01 FIX-E (IAM-P1-1): allowlist of services permitted to mint `ct=true`
    /// service-jwt tokens. Defaults to `["iam-service"]`.
    #[serde(default = "default_iam_only_callers")]
    pub cross_tenant_service_callers: Vec<String>,
}

fn default_iam_only_callers() -> Vec<String> {
    vec!["iam-service".to_string()]
}

impl Default for Config {
    fn default() -> Self {
        // Non-secret operational defaults only. Fields tied to a specific
        // deployment (database.url, user_service_url) or that could cause
        // silent misconfiguration if wrong (jwt key paths, issuer) start
        // empty and are enforced by `validate_all_fields_present` after
        // the env overlay has been applied.
        Self {
            server: ServerCfg {
                host: "0.0.0.0".into(),
                port: 4000,
            },
            database: DatabaseCfg {
                db_type: DbType::Mysql,
                url: String::new(),
                max_connections: 16,
            },
            consul: ConsulCfg::default(),
            jwt_private_key_path: String::new(),
            jwt_public_key_path: String::new(),
            jwt_keystore_path: String::new(),
            jwt_min_retention_sec: 2_592_000,
            issuer: String::new(),
            default_access_ttl_sec: 3600,
            default_refresh_ttl_sec: 2592000,
            default_resource_ttl_sec: 300,
            user_service_url: String::new(),
            service_jwt_grant_admins: Vec::new(),
            service_jwt_bootstrap_token_admins: Vec::new(),
            key_admins: Vec::new(),
            oauth_client_admins: Vec::new(),
            user_jwt_callers: default_iam_only_callers(),
            internal_bootstrap_callers: default_iam_only_callers(),
            cross_tenant_service_callers: default_iam_only_callers(),
        }
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// Loader
// ─────────────────────────────────────────────────────────────────────────────

/// Pure yaml loader (no env). Kept for tests / tooling. Missing file =>
/// `Config::default()` (the default has enough non-secret knobs to boot a
/// dev instance if every deployment-critical field is provided via env).
pub fn load_config(path: &str) -> Result<Config> {
    match fs::read_to_string(path) {
        Ok(raw) => {
            serde_yaml::from_str::<Config>(&raw).with_context(|| format!("parse config {path}"))
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            tracing::warn!(
                path = path,
                "config file not found; falling back to Config::default() (env is expected to fill required fields)"
            );
            Ok(Config::default())
        }
        Err(e) => Err(e).with_context(|| format!("read config {path}")),
    }
}

/// Load config from `path`, then apply env overrides via `env_lookup`.
///
/// The env-source closure lets callers layer additional sources under the
/// process env (e.g. main.rs merges a `config-service` fetched HashMap so
/// process env still wins the final say). The closure is checked for each
/// env-var name listed in `apply_env_overrides`.
pub fn load_config_with_env<F>(path: &str, env_lookup: F) -> Result<Config>
where
    F: Fn(&str) -> Option<String>,
{
    let mut cfg = load_config(path)?;
    apply_env_overrides(&mut cfg, &env_lookup);
    validate_all_fields_present(&cfg)?;
    Ok(cfg)
}

// ─────────────────────────────────────────────────────────────────────────────
// Env overrides
// ─────────────────────────────────────────────────────────────────────────────

/// Overwrites config fields from env. Malformed numeric values are logged
/// and the yaml value is kept, so a typo in one env var never turns into
/// a hard startup failure — `validate_all_fields_present` will catch true
/// absence later.
///
/// Env name convention: `TOKEN_<UPPER_YAML_PATH_WITH_SINGLE_UNDERSCORES>`,
/// treating `_` as *part of a field name*, not as a nesting separator.
/// This is the whole point of the hand-written overlay — see the file
/// header for the history.
pub fn apply_env_overrides<F>(cfg: &mut Config, env: &F)
where
    F: Fn(&str) -> Option<String>,
{
    // ── server ──
    if let Some(v) = env("TOKEN_SERVER_HOST") {
        cfg.server.host = v;
    }
    if let Some(v) = env("TOKEN_SERVER_PORT") {
        parse_or_warn("TOKEN_SERVER_PORT", &v, &mut cfg.server.port);
    }

    // ── database ──
    if let Some(v) = env("TOKEN_DATABASE_URL") {
        cfg.database.url = v;
    }
    if let Some(v) = env("TOKEN_DATABASE_MAX_CONNECTIONS") {
        parse_or_warn(
            "TOKEN_DATABASE_MAX_CONNECTIONS",
            &v,
            &mut cfg.database.max_connections,
        );
    }
    if let Some(v) = env("TOKEN_DATABASE_DB_TYPE") {
        match v.to_ascii_lowercase().as_str() {
            "mysql" => cfg.database.db_type = DbType::Mysql,
            "postgres" | "postgresql" => cfg.database.db_type = DbType::Postgres,
            other => tracing::warn!(
                key = "TOKEN_DATABASE_DB_TYPE",
                raw = other,
                "unknown db_type; keeping yaml value (supported: 'mysql', 'postgres')"
            ),
        }
    }

    // ── consul ──
    if let Some(v) = env("TOKEN_CONSUL_ADDR") {
        cfg.consul.addr = v;
    }
    if let Some(v) = env("TOKEN_CONSUL_SERVICE_NAME") {
        cfg.consul.service_name = v;
    }
    if let Some(v) = env("TOKEN_CONSUL_SERVICE_ID_FILE") {
        cfg.consul.service_id_file = v;
    }

    // ── jwt keys / issuer ──
    if let Some(v) = env("TOKEN_JWT_PRIVATE_KEY_PATH") {
        cfg.jwt_private_key_path = v;
    }
    if let Some(v) = env("TOKEN_JWT_PUBLIC_KEY_PATH") {
        cfg.jwt_public_key_path = v;
    }
    if let Some(v) = env("TOKEN_JWT_KEYSTORE_PATH") {
        cfg.jwt_keystore_path = v;
    }
    if let Some(v) = env("TOKEN_JWT_MIN_RETENTION_SEC") {
        parse_or_warn(
            "TOKEN_JWT_MIN_RETENTION_SEC",
            &v,
            &mut cfg.jwt_min_retention_sec,
        );
    }
    if let Some(v) = env("TOKEN_ISSUER") {
        cfg.issuer = v;
    }

    // ── ttl knobs ──
    if let Some(v) = env("TOKEN_DEFAULT_ACCESS_TTL_SEC") {
        parse_or_warn(
            "TOKEN_DEFAULT_ACCESS_TTL_SEC",
            &v,
            &mut cfg.default_access_ttl_sec,
        );
    }
    if let Some(v) = env("TOKEN_DEFAULT_REFRESH_TTL_SEC") {
        parse_or_warn(
            "TOKEN_DEFAULT_REFRESH_TTL_SEC",
            &v,
            &mut cfg.default_refresh_ttl_sec,
        );
    }
    if let Some(v) = env("TOKEN_DEFAULT_RESOURCE_TTL_SEC") {
        parse_or_warn(
            "TOKEN_DEFAULT_RESOURCE_TTL_SEC",
            &v,
            &mut cfg.default_resource_ttl_sec,
        );
    }

    // ── downstream service urls ──
    if let Some(v) = env("TOKEN_USER_SERVICE_URL") {
        cfg.user_service_url = v;
    }

    // ── grant 管理主体清单（WP-LMMS-SERVICE-JWT-AUDIENCE-ADMIN-02 P1-01）──
    if let Some(v) = env("TOKEN_SERVICE_JWT_GRANT_ADMINS") {
        cfg.service_jwt_grant_admins = parse_admin_subjects(&v);
    }

    // ── Bootstrap Token 管理主体清单（WP-LMMS-SERVICE-AUTH-FIX1）──
    if let Some(v) = env("TOKEN_SERVICE_BOOTSTRAP_TOKEN_ADMINS") {
        cfg.service_jwt_bootstrap_token_admins = parse_admin_subjects(&v);
    }

    // ── WP-IAM-SECURITY-01 FIX-E (IAM-P1-1 & IAM-P1-2) caller allowlists ──
    if let Some(v) = env("TOKEN_SERVICE_KEY_ADMINS") {
        cfg.key_admins = parse_admin_subjects(&v);
    }
    if let Some(v) = env("TOKEN_SERVICE_OAUTH_CLIENT_ADMINS") {
        cfg.oauth_client_admins = parse_admin_subjects(&v);
    }
    if let Some(v) = env("TOKEN_SERVICE_USER_JWT_CALLERS") {
        cfg.user_jwt_callers = parse_admin_subjects(&v);
    }
    if let Some(v) = env("TOKEN_SERVICE_BOOTSTRAP_CALLERS") {
        cfg.internal_bootstrap_callers = parse_admin_subjects(&v);
    }
    if let Some(v) = env("TOKEN_SERVICE_CROSS_TENANT_CALLERS") {
        cfg.cross_tenant_service_callers = parse_admin_subjects(&v);
    }
}

/// 解析逗号分隔的 service-jwt 管理主体清单（grant / Bootstrap Token 两个
/// 管理面共用同一解析语义）：逐项 trim、剥宽限期 `#old` 后缀（与 grant 的
/// canonical owner 语义一致）、过滤空项。重复项去重（保序）。
pub fn parse_admin_subjects(raw: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for item in raw.split(',') {
        let canonical = crate::models::service_jwt_grant::canonical_owner(item.trim()).to_string();
        if canonical.is_empty() || out.iter().any(|s| s == &canonical) {
            continue;
        }
        out.push(canonical);
    }
    out
}

fn parse_or_warn<T: std::str::FromStr>(key: &str, raw: &str, slot: &mut T)
where
    <T as std::str::FromStr>::Err: std::fmt::Display,
{
    match raw.parse::<T>() {
        Ok(v) => *slot = v,
        Err(e) => tracing::warn!(
            key = key,
            raw = raw,
            error = %e,
            "env override failed to parse; keeping yaml value"
        ),
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// Merged-value validation
// ─────────────────────────────────────────────────────────────────────────────

/// Verifies every deployment-required field has a non-empty value AFTER
/// env merge. Non-sensitive operational knobs (server.host/port, consul.*,
/// ttl_sec) still fall back to `Default`. See `services/token-service/
/// AGENTS.md` for the full env var table.
pub fn validate_all_fields_present(cfg: &Config) -> Result<()> {
    let mut missing: Vec<&'static str> = Vec::new();

    if cfg.database.url.trim().is_empty() {
        missing.push("database.url (TOKEN_DATABASE_URL or yaml)");
    }
    if cfg.jwt_private_key_path.trim().is_empty() {
        missing.push("jwt_private_key_path (TOKEN_JWT_PRIVATE_KEY_PATH or yaml)");
    }
    if cfg.jwt_public_key_path.trim().is_empty() {
        missing.push("jwt_public_key_path (TOKEN_JWT_PUBLIC_KEY_PATH or yaml)");
    }
    if cfg.issuer.trim().is_empty() {
        missing.push("issuer (TOKEN_ISSUER or yaml)");
    }
    if cfg.user_service_url.trim().is_empty() {
        missing.push("user_service_url (TOKEN_USER_SERVICE_URL or yaml)");
    }

    if missing.is_empty() {
        Ok(())
    } else {
        Err(anyhow::anyhow!(
            "token-service config missing required fields after env merge: {}",
            missing.join(", ")
        ))
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// Tests
// ─────────────────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn env_from(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
        let map: HashMap<String, String> = pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        move |k: &str| map.get(k).cloned()
    }

    #[test]
    fn parse_mysql_config() {
        let yaml = r#"
server: { host: "0.0.0.0", port: 4000 }
database:
  db_type: mysql
  url: "mysql://u:p@localhost:3306/db"
  max_connections: 8
"#;
        let cfg: Config = serde_yaml::from_str(yaml).unwrap();
        assert_eq!(cfg.database.db_type, DbType::Mysql);
        assert_eq!(cfg.server.port, 4000);
        assert_eq!(cfg.database.max_connections, 8);
    }

    #[test]
    fn parse_invalid_db_type() {
        let yaml = r#"
server: { host: "0.0.0.0", port: 4000 }
database:
  db_type: oracle
  url: "x"
  max_connections: 1
"#;
        assert!(serde_yaml::from_str::<Config>(yaml).is_err());
    }

    #[test]
    fn consul_default_applied() {
        let yaml = r#"
server: { host: "0.0.0.0", port: 4000 }
database:
  db_type: mysql
  url: "mysql://u:p@localhost:3306/db"
  max_connections: 8
"#;
        let cfg: Config = serde_yaml::from_str(yaml).unwrap();
        assert_eq!(cfg.consul.service_name, "token-service");
    }

    #[test]
    fn default_config_has_empty_sensitive_fields() {
        let cfg = Config::default();
        assert!(cfg.database.url.is_empty());
        assert!(cfg.jwt_private_key_path.is_empty());
        assert!(cfg.jwt_public_key_path.is_empty());
        assert!(cfg.issuer.is_empty());
        assert!(cfg.user_service_url.is_empty());
        assert_eq!(cfg.server.port, 4000);
        assert_eq!(cfg.default_access_ttl_sec, 3600);
    }

    #[test]
    fn validate_rejects_default_config() {
        let err = validate_all_fields_present(&Config::default()).unwrap_err();
        let msg = err.to_string();
        assert!(msg.contains("database.url"), "err: {msg}");
        assert!(msg.contains("jwt_private_key_path"), "err: {msg}");
        assert!(msg.contains("jwt_public_key_path"), "err: {msg}");
        assert!(msg.contains("issuer"), "err: {msg}");
        assert!(msg.contains("user_service_url"), "err: {msg}");
    }

    #[test]
    fn validate_passes_when_all_required_fields_set() {
        let cfg = Config {
            database: DatabaseCfg {
                db_type: DbType::Mysql,
                url: "mysql://x".into(),
                max_connections: 8,
            },
            jwt_private_key_path: "/keys/priv.pem".into(),
            jwt_public_key_path: "/keys/pub.pem".into(),
            issuer: "superpowers-token-service".into(),
            user_service_url: "http://iam:8081".into(),
            ..Config::default()
        };
        validate_all_fields_present(&cfg).expect("all fields present");
    }

    #[test]
    fn validate_rejects_whitespace_only_fields() {
        let cfg = Config {
            database: DatabaseCfg {
                db_type: DbType::Mysql,
                url: "   ".into(),
                max_connections: 8,
            },
            jwt_private_key_path: "\t".into(),
            jwt_public_key_path: "\n".into(),
            issuer: " ".into(),
            user_service_url: "".into(),
            ..Config::default()
        };
        let err = validate_all_fields_present(&cfg).unwrap_err();
        let msg = err.to_string();
        assert!(msg.contains("database.url"), "err: {msg}");
        assert!(msg.contains("user_service_url"), "err: {msg}");
    }

    /// Regression: `db_type` used to disappear because
    /// `config::Environment::separator("_")` split `TOKEN_DATABASE_DB_TYPE`
    /// into `database.db.type`. Hand-written overlay must set the field
    /// verbatim.
    #[test]
    fn env_overlay_sets_db_type_verbatim() {
        let mut cfg = Config::default();
        cfg.database.url = "mysql://x".into(); // avoid the validator
        cfg.jwt_private_key_path = "p".into();
        cfg.jwt_public_key_path = "p".into();
        cfg.issuer = "i".into();
        cfg.user_service_url = "u".into();

        let env = env_from(&[("TOKEN_DATABASE_DB_TYPE", "mysql")]);
        apply_env_overrides(&mut cfg, &env);
        assert_eq!(cfg.database.db_type, DbType::Mysql);
    }

    #[test]
    fn env_overlay_unknown_db_type_keeps_yaml_value() {
        let mut cfg = Config::default();
        cfg.database.db_type = DbType::Mysql;
        let env = env_from(&[("TOKEN_DATABASE_DB_TYPE", "oracle")]);
        apply_env_overrides(&mut cfg, &env);
        assert_eq!(
            cfg.database.db_type,
            DbType::Mysql,
            "unknown value must be ignored"
        );
    }

    /// postgres/postgresql 是已接受的值（S5b：`DbType::Postgres` 新变体）。
    /// 建池方言仍按 url scheme 判定，`db_type` 只做配置可读性。
    #[test]
    fn env_overlay_accepts_postgres_db_type() {
        for value in ["postgres", "postgresql"] {
            let mut cfg = Config::default();
            let env = env_from(&[("TOKEN_DATABASE_DB_TYPE", value)]);
            apply_env_overrides(&mut cfg, &env);
            assert_eq!(cfg.database.db_type, DbType::Postgres, "value = {value}");
        }
    }

    #[test]
    fn env_overlay_string_fields() {
        let mut cfg = Config::default();
        let env = env_from(&[
            ("TOKEN_SERVER_HOST", "127.0.0.1"),
            ("TOKEN_DATABASE_URL", "mysql://h/db"),
            ("TOKEN_JWT_PRIVATE_KEY_PATH", "/k/p.pem"),
            ("TOKEN_JWT_PUBLIC_KEY_PATH", "/k/pub.pem"),
            ("TOKEN_ISSUER", "acme"),
            ("TOKEN_USER_SERVICE_URL", "http://iam:8081"),
            ("TOKEN_CONSUL_ADDR", "http://consul:8500"),
            ("TOKEN_CONSUL_SERVICE_NAME", "token-x"),
        ]);
        apply_env_overrides(&mut cfg, &env);
        assert_eq!(cfg.server.host, "127.0.0.1");
        assert_eq!(cfg.database.url, "mysql://h/db");
        assert_eq!(cfg.jwt_private_key_path, "/k/p.pem");
        assert_eq!(cfg.jwt_public_key_path, "/k/pub.pem");
        assert_eq!(cfg.issuer, "acme");
        assert_eq!(cfg.user_service_url, "http://iam:8081");
        assert_eq!(cfg.consul.addr, "http://consul:8500");
        assert_eq!(cfg.consul.service_name, "token-x");
    }

    #[test]
    fn env_overlay_numeric_fields() {
        let mut cfg = Config::default();
        let env = env_from(&[
            ("TOKEN_SERVER_PORT", "18082"),
            ("TOKEN_DATABASE_MAX_CONNECTIONS", "64"),
            ("TOKEN_DEFAULT_ACCESS_TTL_SEC", "1800"),
            ("TOKEN_DEFAULT_REFRESH_TTL_SEC", "600000"),
            ("TOKEN_DEFAULT_RESOURCE_TTL_SEC", "60"),
        ]);
        apply_env_overrides(&mut cfg, &env);
        assert_eq!(cfg.server.port, 18082);
        assert_eq!(cfg.database.max_connections, 64);
        assert_eq!(cfg.default_access_ttl_sec, 1800);
        assert_eq!(cfg.default_refresh_ttl_sec, 600000);
        assert_eq!(cfg.default_resource_ttl_sec, 60);
    }

    #[test]
    fn malformed_numeric_env_keeps_yaml_value() {
        let mut cfg = Config::default();
        let yaml_port = cfg.server.port;
        let env = env_from(&[("TOKEN_SERVER_PORT", "not-a-number")]);
        apply_env_overrides(&mut cfg, &env);
        assert_eq!(cfg.server.port, yaml_port);
    }

    #[test]
    fn empty_env_leaves_config_untouched() {
        let mut cfg = Config::default();
        let snapshot = format!("{:?}", cfg);
        apply_env_overrides(&mut cfg, &env_from(&[]));
        assert_eq!(format!("{:?}", cfg), snapshot);
    }

    #[test]
    fn load_config_with_env_end_to_end() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.yaml");
        std::fs::write(
            &path,
            r#"
server: { host: "0.0.0.0", port: 4000 }
database:
  db_type: mysql
  url: ""
  max_connections: 8
"#,
        )
        .unwrap();
        let env = env_from(&[
            ("TOKEN_DATABASE_URL", "mysql://u:p@h/db"),
            ("TOKEN_JWT_PRIVATE_KEY_PATH", "/k/priv.pem"),
            ("TOKEN_JWT_PUBLIC_KEY_PATH", "/k/pub.pem"),
            ("TOKEN_ISSUER", "acme"),
            ("TOKEN_USER_SERVICE_URL", "http://iam:8081"),
            ("TOKEN_SERVER_PORT", "18082"),
        ]);
        let cfg = load_config_with_env(path.to_str().unwrap(), &env).expect("load ok");
        assert_eq!(cfg.database.url, "mysql://u:p@h/db");
        assert_eq!(cfg.server.port, 18082);
        assert_eq!(cfg.database.db_type, DbType::Mysql);
    }

    #[test]
    fn load_config_with_env_fails_when_required_missing() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.yaml");
        std::fs::write(
            &path,
            r#"
server: { host: "0.0.0.0", port: 4000 }
database:
  db_type: mysql
  url: ""
  max_connections: 8
"#,
        )
        .unwrap();
        // No env at all → validation should fail with jwt / issuer / user_service_url absent.
        let err = load_config_with_env(path.to_str().unwrap(), env_from(&[])).unwrap_err();
        let msg = err.to_string();
        assert!(msg.contains("database.url"), "err: {msg}");
        assert!(msg.contains("issuer"), "err: {msg}");
    }

    #[test]
    fn load_config_missing_file_falls_back_to_default() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("does-not-exist.yaml");
        let cfg = load_config(path.to_str().unwrap()).expect("missing file → default");
        assert_eq!(cfg.server.port, 4000);
        assert!(cfg.database.url.is_empty());
    }

    /// WP-LMMS-SERVICE-JWT-AUDIENCE-ADMIN-02 (P1-01)：管理主体清单解析。
    #[test]
    fn default_config_has_empty_grant_admins() {
        let cfg = Config::default();
        assert!(cfg.service_jwt_grant_admins.is_empty());
        // AUTH-FIX1：Bootstrap Token 清单独立且同样默认空（fail-closed）。
        assert!(cfg.service_jwt_bootstrap_token_admins.is_empty());
    }

    #[test]
    fn parse_grant_admins_trims_and_normalizes() {
        let parsed =
            parse_admin_subjects(" iam-service , ops-service#old , , token-service,,iam-service ");
        // `#old` 宽限期后缀剥成 canonical；空项丢弃；重复去重保序。
        assert_eq!(
            parsed,
            vec![
                "iam-service".to_string(),
                "ops-service".to_string(),
                "token-service".to_string()
            ]
        );
    }

    #[test]
    fn parse_grant_admins_empty_input_is_fail_closed() {
        for raw in ["", "   ", ",", ", ,"] {
            assert!(
                parse_admin_subjects(raw).is_empty(),
                "input {raw:?} must parse to an empty allow-list"
            );
        }
    }

    /// AUTH-FIX1：配置里出现空项（如尾逗号 / 纯空白项）不得产生空串主体、
    /// 不得因此放行任何主体。
    #[test]
    fn parse_admin_subjects_drops_empty_items() {
        let parsed = parse_admin_subjects("ops-service,,   ,payment-service,");
        assert_eq!(
            parsed,
            vec!["ops-service".to_string(), "payment-service".to_string()]
        );
    }

    #[test]
    fn env_overlay_sets_grant_admins() {
        let mut cfg = Config::default();
        let env = env_from(&[
            (
                "TOKEN_SERVICE_JWT_GRANT_ADMINS",
                "iam-service, token-service",
            ),
            // AUTH-FIX1：Bootstrap Token 清单是独立的 env，互不串扰。
            ("TOKEN_SERVICE_BOOTSTRAP_TOKEN_ADMINS", "ops-service"),
        ]);
        apply_env_overrides(&mut cfg, &env);
        assert_eq!(
            cfg.service_jwt_grant_admins,
            vec!["iam-service".to_string(), "token-service".to_string()]
        );
        assert_eq!(
            cfg.service_jwt_bootstrap_token_admins,
            vec!["ops-service".to_string()]
        );
        // 未设置 env 时保持 yaml / 默认值（空 = fail-closed）。
        let mut untouched = Config::default();
        apply_env_overrides(&mut untouched, &env_from(&[]));
        assert!(untouched.service_jwt_grant_admins.is_empty());
        assert!(untouched.service_jwt_bootstrap_token_admins.is_empty());
    }

    /// AUTH-FIX1：只设置其中一个清单时，另一个保持默认空（互为独立配置）。
    #[test]
    fn env_overlay_bootstrap_admins_do_not_leak_into_grant_admins() {
        let mut cfg = Config::default();
        let env = env_from(&[(
            "TOKEN_SERVICE_BOOTSTRAP_TOKEN_ADMINS",
            "ops-service#old, payment-service",
        )]);
        apply_env_overrides(&mut cfg, &env);
        assert_eq!(
            cfg.service_jwt_bootstrap_token_admins,
            vec!["ops-service".to_string(), "payment-service".to_string()]
        );
        assert!(cfg.service_jwt_grant_admins.is_empty());
    }

    #[test]
    fn yaml_config_accepts_grant_admins_list() {
        let yaml = r#"
server: { host: "0.0.0.0", port: 4000 }
database:
  db_type: mysql
  url: "mysql://u:p@localhost:3306/db"
  max_connections: 8
service_jwt_grant_admins: ["iam-service", "ops-service"]
service_jwt_bootstrap_token_admins: ["ops-service"]
"#;
        let cfg: Config = serde_yaml::from_str(yaml).unwrap();
        assert_eq!(
            cfg.service_jwt_grant_admins,
            vec!["iam-service".to_string(), "ops-service".to_string()]
        );
        assert_eq!(
            cfg.service_jwt_bootstrap_token_admins,
            vec!["ops-service".to_string()]
        );
    }
}
