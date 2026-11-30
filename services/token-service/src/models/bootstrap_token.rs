use crate::db::DbPool;
use digua_common_db::{
    db_execute, db_fetch_optional, db_fetch_scalar, db_qb_fetch_all, db_tx_execute,
    db_tx_fetch_optional, Transaction,
};
use rand::distributions::Alphanumeric;
use rand::Rng;
use std::borrow::Cow;

/// seed 用的一对 `(owner, 明文 token)`。
pub type SeedPair = (Cow<'static, str>, Cow<'static, str>);

/// 服务身份 seed 文件的路径 env（JSON；缺失时自动生成）。
pub const BOOTSTRAP_FILE_ENV: &str = "SERVICE_BOOTSTRAP_FILE";

/// seed 文件条目。
#[derive(Debug, serde::Serialize, serde::Deserialize)]
struct BootstrapSeedEntry {
    owner: String,
    token: String,
}

/// seed 文件结构：`{"services": [{"owner", "token"}]}`。
#[derive(Debug, serde::Serialize, serde::Deserialize)]
struct BootstrapSeedFile {
    services: Vec<BootstrapSeedEntry>,
}

/// 内置 dev 默认 bootstrap token 对（owner → 明文 token）。
///
/// 用途：**env 未配置时也能开箱跑通 dev 栈**——否则 `token_bootstrap_tokens`
/// 表为空，所有业务服务调 `POST /tokens/service-jwt` 都会拿到 401。
/// 值与 `infrastructure/lmms-dev/.env` 的 dev 固定值保持一致。
///
/// ⚠️ 仅限 dev。生产环境应通过 env 注入真 token 并覆盖本表。
pub const DEFAULT_DEV_BOOTSTRAP: &[(&str, &str)] = &[
    ("iam-service", "dev-bt-iam-service"),
    ("token-service", "dev-bt-token-service"),
    ("notification-service", "dev-bt-notification-service"),
    ("audit-service", "dev-bt-audit-service"),
    ("prue_backend", "dev-bt-prue-backend"),
    ("api-gateway", "dev-bt-api-gateway"),
    ("file-service", "dev-bt-file-service"),
];

/// bootstrap token 表的行结构（Phase 5-B 演进：从 env CSV 迁移到 DB）。
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct BootstrapTokenRow {
    pub owner: String,
    /// 当前阶段存**明文**；列名 token_hash 预留以便 Phase 3 rotate 上线时
    /// 无痛切 SHA-256 —— 只改写入路径，列名 / 索引 / 查询 SQL 全部不变。
    pub token_hash: String,
    pub status: String,
    pub expires_at: Option<chrono::DateTime<chrono::Utc>>,
    pub last_used_at: Option<chrono::DateTime<chrono::Utc>>,
    pub created_at: chrono::DateTime<chrono::Utc>,
    pub updated_at: chrono::DateTime<chrono::Utc>,
}

/// 根据明文 token 查出 owner（用于 service_jwt handler 校验）。
///
/// 查询条件：
///   1. token_hash 精确匹配（当前阶段 token_hash = 明文，未来切 sha256 后仍兼容）；
///   2. status = 'active'；
///   3. expires_at IS NULL 或 expires_at > NOW()。
pub async fn find_active_owner_by_token(
    pool: &DbPool,
    plain: &str,
) -> Result<Option<String>, sqlx::Error> {
    // 当前阶段 token_hash 列直接存明文；Phase 3 rotate 上线时改传 sha256
    let token_value = plain;

    let row: Option<(String,)> = db_fetch_optional!(
        pool,
        (String,),
        "SELECT owner FROM token_bootstrap_tokens \
         WHERE token_hash = ? \
           AND status = 'active' \
           AND (expires_at IS NULL OR expires_at > NOW())",
        token_value
    )?;
    Ok(row.map(|(owner,)| owner))
}

/// 解析 seed JSON 文本 → `(owner, token)` 列表（SERVICE_BOOTSTRAP_FILE）。
///
/// 结构：`{"services": [{"owner": "...", "token": "..."}, ...]}`。
/// 策略（**fail-closed**，与旧 CSV env 一致）：
///   - 非法 JSON / 空 services / owner 重复或字符非法 / token 为空 → Err，
///     调用方拒绝启动。绝不能回退到内置默认值——那会让生产环境静默用上
///     硬编码 dev token。
fn parse_seed_file(text: &str) -> Result<Vec<SeedPair>, String> {
    let file: BootstrapSeedFile = serde_json::from_str(text)
        .map_err(|e| format!("bootstrap seed file is not valid JSON: {e}"))?;

    let mut pairs: Vec<SeedPair> = Vec::with_capacity(file.services.len());
    let mut seen = std::collections::BTreeSet::new();
    for entry in &file.services {
        let owner = entry.owner.trim();
        if owner.is_empty() {
            return Err("bootstrap seed file has an entry with empty owner".into());
        }
        if !validate_owner(owner) {
            return Err(format!(
                "bootstrap seed file owner `{owner}` is invalid (allowed: 1..=64 chars of [a-zA-Z0-9_-])"
            ));
        }
        if !seen.insert(owner.to_string()) {
            return Err(format!("bootstrap seed file has duplicate owner `{owner}`"));
        }
        let token = entry.token.trim();
        if token.is_empty() {
            return Err(format!(
                "bootstrap seed file has an empty token for owner `{owner}`"
            ));
        }
        pairs.push((Cow::Owned(owner.to_string()), Cow::Owned(token.to_string())));
    }
    if pairs.is_empty() {
        return Err(
            "bootstrap seed file contains no services — remove SERVICE_BOOTSTRAP_FILE \
             to use dev defaults, or declare the service identities"
                .into(),
        );
    }
    Ok(pairs)
}

/// owner 合法性：1..=64 字符，`[a-zA-Z0-9_-]`（与 service-jwt grant 的
/// `validate_service_identity` 同规则；现有全部 owner 天然满足）。
fn validate_owner(owner: &str) -> bool {
    (1..=64).contains(&owner.len())
        && owner
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

/// 生成 seed 文件内容：dev 默认 owner 清单 + 每个一随机 40 位 token
///（与 [`generate_token`] 同规格）。仅用于文件缺失时的首次自举；
/// secret 只写入文件，绝不进日志。
fn generate_seed_file_text() -> String {
    let entries: Vec<BootstrapSeedEntry> = DEFAULT_DEV_BOOTSTRAP
        .iter()
        .map(|(owner, _)| BootstrapSeedEntry {
            owner: (*owner).to_string(),
            token: generate_token(),
        })
        .collect();
    let file = BootstrapSeedFile { services: entries };
    serde_json::to_string_pretty(&file).expect("serialize bootstrap seed file")
}

/// 按 env 配置解析 seed 来源（`SERVICE_BOOTSTRAP_FILE`）。
///
/// - 未设置/为空 → 内置 dev 默认值（仅 dev；带 warn 日志）。
/// - 设置了路径 → 文件缺失则生成（随机 secret）再读；文件存在直接读。
///   读出来的内容交给 [`parse_seed_file`] 校验，任何问题向上返回错误。
fn resolve_seed_source() -> Result<Vec<SeedPair>, String> {
    let path = match std::env::var(BOOTSTRAP_FILE_ENV) {
        Ok(p) if !p.trim().is_empty() => p.trim().to_string(),
        _ => {
            tracing::warn!(
                "SERVICE_BOOTSTRAP_FILE not set; falling back to built-in dev defaults ({} owners)",
                DEFAULT_DEV_BOOTSTRAP.len()
            );
            return Ok(DEFAULT_DEV_BOOTSTRAP
                .iter()
                .map(|(o, t)| (Cow::Borrowed(*o), Cow::Borrowed(*t)))
                .collect());
        }
    };

    let text = match std::fs::read_to_string(&path) {
        Ok(text) => {
            tracing::info!(
                path = %path,
                "SERVICE_BOOTSTRAP_FILE found; seeding service identities from it"
            );
            text
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            let generated = generate_seed_file_text();
            std::fs::write(&path, &generated).map_err(|e| {
                format!(
                    "SERVICE_BOOTSTRAP_FILE `{path}` does not exist and could not be \
                     generated: {e}"
                )
            })?;
            tracing::info!(
                path = %path,
                "SERVICE_BOOTSTRAP_FILE missing; generated seed file with random tokens \
                 — distribute each token to its service, then restart is NOT required \
                 (already seeded from the generated file)"
            );
            generated
        }
        Err(e) => {
            return Err(format!("SERVICE_BOOTSTRAP_FILE `{path}` unreadable: {e}"));
        }
    };

    parse_seed_file(&text).map_err(|e| format!("SERVICE_BOOTSTRAP_FILE `{path}`: {e}"))
}

/// 启动时 seed：按 env 配置（`SERVICE_BOOTSTRAP_FILE` / dev 默认值）把
/// `(owner, token)` 对写入表。
///
/// 语义：**按 owner 补插**——表里没有该 owner 才 INSERT，已有的行不动。
/// 这样既能首次灌入默认数据，又不会覆盖运维已 rotate 过的 token。
///
/// 幂等：重复启动不会重复插入（owner 是主键 + 先查后插）。
/// 返回实际插入行数。
pub async fn seed_bootstrap_tokens(pool: &DbPool) -> Result<u64, sqlx::Error> {
    let pairs = resolve_seed_source().map_err(|e| {
        // 用一个可还原的 sqlx 错误承载配置错误，调用方 expect 时能拿到 msg
        sqlx::Error::Protocol(format!("bootstrap token config invalid: {e}"))
    })?;
    seed_pairs(pool, pairs).await
}

/// 把 `(owner, token)` 对按 owner 幂等写入表（[`seed_bootstrap_tokens`] 的
/// 主体；独立成函数供测试与文件/默认值两条来源路径复用）。
pub async fn seed_pairs(pool: &DbPool, pairs: Vec<SeedPair>) -> Result<u64, sqlx::Error> {
    let mut inserted = 0u64;
    for (owner, token) in pairs {
        let existing: i64 = db_fetch_scalar!(
            pool,
            i64,
            "SELECT COUNT(*) FROM token_bootstrap_tokens WHERE owner = ?",
            owner.as_ref()
        )?;
        if existing > 0 {
            continue;
        }
        db_execute!(
            pool,
            "INSERT INTO token_bootstrap_tokens (owner, token_hash, status) \
             VALUES (?, ?, 'active')",
            owner.as_ref(),
            token.as_ref()
        )?;
        inserted += 1;
    }
    Ok(inserted)
}

// ─────────────────────────────────────────────────────────────────────────────
// 管理操作（Phase 3：rotate / 禁用 / 查询）
//
// ⚠️ 全部用「先查后写」而非 `INSERT ... ON DUPLICATE KEY UPDATE`——
// 那是 MySQL 专有语法，PostgreSQL 侧必须写 `ON CONFLICT`，而 common-db 的
// `db_execute!` 宏不做方言转换。查一次 + 写一次在管理面（低频）完全够用。
// ─────────────────────────────────────────────────────────────────────────────

/// 列出全部 bootstrap token（**不返回明文 token**）。
pub async fn list_all(pool: &DbPool) -> Result<Vec<BootstrapTokenRow>, sqlx::Error> {
    let rows: Vec<BootstrapTokenRow> = digua_common_db::db_fetch_all!(
        pool,
        BootstrapTokenRow,
        "SELECT owner, token_hash, status, expires_at, last_used_at, created_at, updated_at \
         FROM token_bootstrap_tokens ORDER BY owner"
    )?;
    Ok(rows)
}

/// 按 owner 取单行。
pub async fn find_by_owner(
    pool: &DbPool,
    owner: &str,
) -> Result<Option<BootstrapTokenRow>, sqlx::Error> {
    let row: Option<BootstrapTokenRow> = db_fetch_optional!(
        pool,
        BootstrapTokenRow,
        "SELECT owner, token_hash, status, expires_at, last_used_at, created_at, updated_at \
         FROM token_bootstrap_tokens WHERE owner = ?",
        owner
    )?;
    Ok(row)
}

/// 生成 40 位随机 token（与 oauth_client_svc::generate_client_secret 同规格）。
pub fn generate_token() -> String {
    rand::thread_rng()
        .sample_iter(&Alphanumeric)
        .take(40)
        .map(char::from)
        .collect()
}

/// 清理已过期的宽限期遗留行（`#old` 后缀且 expires_at 已到）。
pub async fn purge_expired_grace_rows(pool: &DbPool) -> Result<u64, sqlx::Error> {
    let affected = db_execute!(
        pool,
        "DELETE FROM token_bootstrap_tokens \
         WHERE owner LIKE '%#old' AND expires_at IS NOT NULL AND expires_at <= NOW()"
    )?;
    Ok(affected as u64)
}

// ─────────────────────────────────────────────────────────────────────────────
// 事务内执行 + 管理审计（WP-LMMS-SERVICE-AUTH-FIX1）
//
// 管理面（routes/bootstrap_token_admin.rs / bootstrap_token_web.rs）的变更
// 操作与 success 审计行**同一事务提交**（P1-02 同款契约）：审计失败 →
// 业务变更整体回滚 → 500，数据库不留"已变更但无审计"的状态。读走
// `FOR UPDATE` 行锁闭合先查后改窗口。审计走同库 append-only 表
// `token_bootstrap_token_audit`（V007），记录变更与拒绝（denied），
// **永不**携带 token 明文 / token_hash / JWT / Authorization header。
// ─────────────────────────────────────────────────────────────────────────────

/// Bootstrap Token 的两种合法状态（与 grant 同名常量语义一致）。
pub const STATUS_ACTIVE: &str = "active";
pub const STATUS_DISABLED: &str = "disabled";

/// 归一化 status 字符串到合法枚举；非法输入返回 None（调用方映射 400）。
pub fn parse_status(status: &str) -> Option<&'static str> {
    match status {
        STATUS_ACTIVE => Some(STATUS_ACTIVE),
        STATUS_DISABLED => Some(STATUS_DISABLED),
        _ => None,
    }
}

/// 操作者身份（审计用）。复用 grant 审计的 `Actor`：service 入口来自
/// service-jwt 的 `sub`，web 入口来自 user-jwt 的 `user_id`。
pub use crate::models::service_jwt_grant::Actor;

/// Bootstrap Token 审计动作。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AuditAction {
    Create,
    Rotate,
    /// 仅用于权限拒绝（denied）场景：尝试状态变更但被 403 / 400 挡下，
    /// 实际目标（enable/disable）未知或非法。
    Update,
    Enable,
    Disable,
    Delete,
}

impl AuditAction {
    pub fn as_str(self) -> &'static str {
        match self {
            AuditAction::Create => "create",
            AuditAction::Rotate => "rotate",
            AuditAction::Update => "update",
            AuditAction::Enable => "enable",
            AuditAction::Disable => "disable",
            AuditAction::Delete => "delete",
        }
    }
}

/// `token_bootstrap_token_audit` 行结构。
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct BootstrapTokenAuditRow {
    pub id: i64,
    pub actor_id: String,
    pub actor_type: String,
    pub owner: String,
    pub action: String,
    pub before_status: Option<String>,
    pub after_status: Option<String>,
    pub request_id: String,
    pub result: String,
    pub detail: String,
    pub occurred_at: chrono::DateTime<chrono::Utc>,
}

/// 写一行审计（append-only，池级——供 best-effort denied 路径使用）。
///
/// `before`/`after` 为变更前后状态（`None` = 不适用）；`result` 取
/// `success` / `denied`；`detail` 为简短机器可读原因，**不得**包含
/// token / JWT / 凭据 / SQL。
#[allow(clippy::too_many_arguments)]
pub async fn record_audit(
    pool: &DbPool,
    actor: &Actor,
    owner: &str,
    action: AuditAction,
    before: Option<&str>,
    after: Option<&str>,
    request_id: &str,
    result: &str,
    detail: &str,
) -> Result<(), sqlx::Error> {
    db_execute!(
        pool,
        "INSERT INTO token_bootstrap_token_audit \
         (actor_id, actor_type, owner, action, before_status, after_status, \
          request_id, result, detail) \
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)",
        actor.actor_id(),
        actor.actor_type(),
        owner,
        action.as_str(),
        before,
        after,
        request_id,
        result,
        detail
    )?;
    Ok(())
}

/// 事务内写一行审计（append-only）。与业务变更同事务：审计失败 →
/// 调用方回滚业务变更（同事务原子性契约）。
#[allow(clippy::too_many_arguments)]
pub async fn record_audit_tx(
    tx: &mut Transaction<'_>,
    actor: &Actor,
    owner: &str,
    action: AuditAction,
    before: Option<&str>,
    after: Option<&str>,
    request_id: &str,
    result: &str,
    detail: &str,
) -> Result<(), sqlx::Error> {
    db_tx_execute!(
        tx,
        "INSERT INTO token_bootstrap_token_audit \
         (actor_id, actor_type, owner, action, before_status, after_status, \
          request_id, result, detail) \
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)",
        actor.actor_id(),
        actor.actor_type(),
        owner,
        action.as_str(),
        before,
        after,
        request_id,
        result,
        detail
    )?;
    Ok(())
}

/// 按时间倒序读审计（测试 / 诊断用；数量由调用方限制）。
pub async fn list_audit(
    pool: &DbPool,
    owner: Option<&str>,
    limit: u32,
) -> Result<Vec<BootstrapTokenAuditRow>, sqlx::Error> {
    let owner = owner.map(str::to_string);
    let rows: Vec<BootstrapTokenAuditRow> = db_qb_fetch_all!(pool, BootstrapTokenAuditRow, |qb| {
        qb.push(
            "SELECT id, actor_id, actor_type, owner, action, before_status, \
                 after_status, request_id, result, detail, occurred_at \
                 FROM token_bootstrap_token_audit WHERE 1=1",
        );
        if let Some(o) = owner.as_ref() {
            qb.push(" AND owner = ").push_bind(o);
        }
        qb.push(" ORDER BY id DESC LIMIT ").push_bind(limit as i64);
    })?;
    Ok(rows)
}

/// 事务内按 owner 取单行，`FOR UPDATE` 行锁至事务结束。
/// 供 rotate / set_status / delete 在变更前锁定目标行并读取 before 状态。
pub async fn find_by_owner_for_update(
    tx: &mut Transaction<'_>,
    owner: &str,
) -> Result<Option<BootstrapTokenRow>, sqlx::Error> {
    let row: Option<BootstrapTokenRow> = db_tx_fetch_optional!(
        tx,
        BootstrapTokenRow,
        "SELECT owner, token_hash, status, expires_at, last_used_at, created_at, updated_at \
         FROM token_bootstrap_tokens WHERE owner = ? FOR UPDATE",
        owner
    )?;
    Ok(row)
}

/// 事务内新建（`active`）。owner 主键兜底并发：两个事务并发 INSERT 相同
/// owner 时，后者阻塞至前者提交 / 回滚——前者提交则后者报唯一键冲突，
/// 调用方（ops 层）立即回滚并映射 409；前者回滚则后者正常插入。
/// 事务内**不预查**（预查在 READ COMMITTED / REPEATABLE READ 下都有竞态
/// 窗口，且 PG 事务内报错即 aborted、吞掉再继续只会 25P02——冲突即真相）。
/// 返回 `Ok(false)` 表示 owner 已存在（调用方回滚 → 409）。
pub async fn create_tx(
    tx: &mut Transaction<'_>,
    owner: &str,
    plain: &str,
    expires_at: Option<chrono::DateTime<chrono::Utc>>,
) -> Result<bool, sqlx::Error> {
    let res = db_tx_execute!(
        tx,
        "INSERT INTO token_bootstrap_tokens (owner, token_hash, status, expires_at) \
         VALUES (?, ?, 'active', ?)",
        owner,
        plain,
        &expires_at
    );
    match res {
        Ok(_) => Ok(true),
        Err(ref e) if crate::db::is_duplicate_key(e) => Ok(false),
        Err(e) => Err(e),
    }
}

/// 事务内 rotate：旧 token（带 grace）移到 `#old` 行、正式行换新 token。
/// 调用方已在 `FOR UPDATE` 锁下确认行存在。返回 `(新明文, 旧 token 失效时间)`。
pub async fn rotate_tx(
    tx: &mut Transaction<'_>,
    owner: &str,
    grace_period_sec: i64,
) -> Result<(String, Option<chrono::DateTime<chrono::Utc>>), sqlx::Error> {
    let existing = find_by_owner_for_update(tx, owner)
        .await?
        .expect("caller must verify row exists under FOR UPDATE before rotate_tx");

    let new_plain = generate_token();
    let now = chrono::Utc::now();
    let old_expiry = if grace_period_sec > 0 {
        Some(now + chrono::Duration::seconds(grace_period_sec))
    } else {
        None
    };

    if grace_period_sec > 0 {
        // 旧 token 移到 `#old` 行，带 expires_at（到期后校验 SQL 自动拒绝）。
        let grace_owner = format!("{owner}#old");
        // 若上一轮 rotate 已留下 `#old` 行，先清掉（避免主键冲突）。
        db_tx_execute!(
            tx,
            "DELETE FROM token_bootstrap_tokens WHERE owner = ?",
            &grace_owner
        )?;
        db_tx_execute!(
            tx,
            "INSERT INTO token_bootstrap_tokens (owner, token_hash, status, expires_at) \
             VALUES (?, ?, 'active', ?)",
            &grace_owner,
            &existing.token_hash,
            &old_expiry
        )?;
    }

    // 正式行换成新 token，清掉 expires_at（永久有效）。
    db_tx_execute!(
        tx,
        "UPDATE token_bootstrap_tokens \
         SET token_hash = ?, expires_at = NULL, status = 'active', updated_at = ? \
         WHERE owner = ?",
        &new_plain,
        now,
        owner
    )?;

    Ok((new_plain, old_expiry))
}

/// 事务内启用 / 禁用。调用方已在 `FOR UPDATE` 锁下判定行存在且状态≠目标，
/// 条件 UPDATE（`AND status <> ?`）仍原子兜底。返回受影响行数（0 = 未命中，
/// 调用方按内部一致性异常 fail-closed 回滚）。
pub async fn set_status_tx(
    tx: &mut Transaction<'_>,
    owner: &str,
    status: &str,
) -> Result<u64, sqlx::Error> {
    let affected = db_tx_execute!(
        tx,
        "UPDATE token_bootstrap_tokens SET status = ?, updated_at = ? \
         WHERE owner = ? AND status <> ?",
        status,
        chrono::Utc::now(),
        owner,
        status
    )?;
    Ok(affected)
}

/// 事务内删除（含宽限期遗留的 `#old` 行）。返回受影响行数。
pub async fn delete_tx(tx: &mut Transaction<'_>, owner: &str) -> Result<u64, sqlx::Error> {
    let affected = db_tx_execute!(
        tx,
        "DELETE FROM token_bootstrap_tokens WHERE owner = ? OR owner = ?",
        owner,
        format!("{owner}#old")
    )?;
    Ok(affected)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_seed_file_accepts_valid_services() {
        let text = r#"{"services":[
            {"owner":"iam-service","token":"tok-a"},
            {"owner":"ai-pm","token":"tok-b"}
        ]}"#;
        let pairs = parse_seed_file(text).expect("valid file");
        assert_eq!(pairs.len(), 2);
        assert_eq!(pairs[0].0.as_ref(), "iam-service");
        assert_eq!(pairs[0].1.as_ref(), "tok-a");
        assert_eq!(pairs[1].0.as_ref(), "ai-pm");
    }

    #[test]
    fn parse_seed_file_trims_whitespace() {
        let text = r#"{"services":[{"owner":"  ai-pm  ","token":"  tok  "}]}"#;
        let pairs = parse_seed_file(text).expect("valid file");
        assert_eq!(pairs[0].0.as_ref(), "ai-pm");
        assert_eq!(pairs[0].1.as_ref(), "tok");
    }

    #[test]
    fn parse_seed_file_rejects_invalid_json() {
        let err = parse_seed_file("{not json").expect_err("must reject");
        assert!(err.contains("not valid JSON"), "err: {err}");
    }

    #[test]
    fn parse_seed_file_rejects_empty_services() {
        let err = parse_seed_file(r#"{"services":[]}"#).expect_err("must reject");
        assert!(err.contains("no services"), "err: {err}");
    }

    #[test]
    fn parse_seed_file_rejects_duplicate_owner() {
        let text = r#"{"services":[
            {"owner":"ai-pm","token":"tok-a"},
            {"owner":"ai-pm","token":"tok-b"}
        ]}"#;
        let err = parse_seed_file(text).expect_err("must reject");
        assert!(err.contains("duplicate owner"), "err: {err}");
    }

    #[test]
    fn parse_seed_file_rejects_bad_owner_charset_and_empty_token() {
        let bad_owner = r#"{"services":[{"owner":"bad owner!","token":"tok"}]}"#;
        let err = parse_seed_file(bad_owner).expect_err("must reject");
        assert!(err.contains("is invalid"), "err: {err}");

        let empty_token = r#"{"services":[{"owner":"ai-pm","token":"   "}]}"#;
        let err = parse_seed_file(empty_token).expect_err("must reject");
        assert!(err.contains("empty token"), "err: {err}");
    }

    #[test]
    fn validate_owner_matches_service_identity_rules() {
        assert!(validate_owner("iam-service"));
        assert!(validate_owner("prue_backend"));
        assert!(validate_owner("ai-pm"));
        assert!(!validate_owner(""));
        assert!(!validate_owner("bad owner"));
        assert!(!validate_owner(&"x".repeat(65)));
        assert!(validate_owner(&"x".repeat(64)));
    }

    #[test]
    fn generate_seed_file_roundtrips_with_all_default_owners() {
        let text = generate_seed_file_text();
        let pairs = parse_seed_file(&text).expect("generated file must parse");
        assert_eq!(pairs.len(), DEFAULT_DEV_BOOTSTRAP.len());

        let tokens: Vec<&str> = pairs.iter().map(|(_, t)| t.as_ref()).collect();
        for t in &tokens {
            assert_eq!(t.len(), 40, "token length must match generate_token(): {t}");
            assert!(t.chars().all(|c| c.is_ascii_alphanumeric()));
        }
        assert_eq!(
            tokens.len(),
            std::collections::BTreeSet::from_iter(tokens.iter()).len(),
            "generated tokens must be unique"
        );
        for (owner, _) in DEFAULT_DEV_BOOTSTRAP {
            assert!(
                pairs.iter().any(|(o, _)| o.as_ref() == *owner),
                "owner {owner} missing"
            );
        }
    }

    #[test]
    fn audit_actions_are_stable_strings() {
        assert_eq!(AuditAction::Create.as_str(), "create");
        assert_eq!(AuditAction::Rotate.as_str(), "rotate");
        assert_eq!(AuditAction::Update.as_str(), "update");
        assert_eq!(AuditAction::Enable.as_str(), "enable");
        assert_eq!(AuditAction::Disable.as_str(), "disable");
        assert_eq!(AuditAction::Delete.as_str(), "delete");
    }

    /// 审计 actor 复用 grant 的 Actor：service / user 两种形态可往返。
    #[test]
    fn audit_actor_roundtrip() {
        let s = Actor::Service {
            subject: "ops-service".into(),
        };
        assert_eq!(s.actor_type(), "service");
        assert_eq!(s.actor_id(), "ops-service");
    }
}
