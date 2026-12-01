use crate::db::DbPool;
use digua_common_db::{
    db_execute, db_fetch_optional, db_fetch_scalar, db_qb_fetch_all, db_tx_execute,
    db_tx_fetch_optional, Transaction,
};
use rand::distributions::Alphanumeric;
use rand::Rng;
use sha2::{Digest, Sha256};
use std::borrow::Cow;

/// seed 用的一对 `(owner, 明文 token)`。
pub type SeedPair = (Cow<'static, str>, Cow<'static, str>);

/// 服务身份 seed 文件的路径 env（JSON；缺失时自动生成）。
pub const BOOTSTRAP_FILE_ENV: &str = "SERVICE_BOOTSTRAP_FILE";

/// dev 回退开关 env（WP-LMMS-CONSUMER-BOOTSTRAP-FIX1）。
///
/// `SERVICE_BOOTSTRAP_FILE` 未设置时，token-service 默认**拒绝启动**
///（fail-closed：绝不静默落到硬编码 dev 凭证）。仅 dev 栈可显式设
/// `SERVICE_BOOTSTRAP_ALLOW_DEV_DEFAULT=true` 恢复内置默认值行为。
pub const ALLOW_DEV_DEFAULT_ENV: &str = "SERVICE_BOOTSTRAP_ALLOW_DEV_DEFAULT";

/// 旧 CSV 配置 env（PR#30 已下线，仅用于检测并拒绝，见
/// [`SeedConfig::from_lookup`]）。
pub const LEGACY_TOKENS_ENV: &str = "SERVICE_BOOTSTRAP_TOKENS";
/// 同上，owners 侧。
pub const LEGACY_OWNERS_ENV: &str = "SERVICE_BOOTSTRAP_OWNERS";

/// seed 来源配置（从进程 env 解析，或由测试直接构造——避免测试进程
/// 竞争全局环境变量）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SeedConfig {
    /// `SERVICE_BOOTSTRAP_FILE` 的值（trim 后非空才算设置）。
    pub file_path: Option<String>,
    /// `SERVICE_BOOTSTRAP_ALLOW_DEV_DEFAULT=true`（显式允许内置 dev 默认值）。
    pub allow_dev_default: bool,
    /// 旧 CSV env（`SERVICE_BOOTSTRAP_TOKENS` / `SERVICE_BOOTSTRAP_OWNERS`）
    /// 是否仍有非空值——设置即报错或告警，绝不再被读取。
    pub legacy_csv_present: bool,
}

impl SeedConfig {
    /// 从 env 取值闭包解析（生产传 `|k| std::env::var(k).ok()`；测试传
    /// HashMap lookup，无进程级竞争）。
    pub fn from_lookup(lookup: impl Fn(&str) -> Result<String, std::env::VarError>) -> Self {
        let non_empty = |name: &str| {
            lookup(name)
                .ok()
                .map(|v| !v.trim().is_empty())
                .unwrap_or(false)
        };
        let file_path = lookup(BOOTSTRAP_FILE_ENV)
            .ok()
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty());
        let allow_dev_default = lookup(ALLOW_DEV_DEFAULT_ENV)
            .map(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes"))
            .unwrap_or(false);
        Self {
            file_path,
            allow_dev_default,
            legacy_csv_present: non_empty(LEGACY_TOKENS_ENV) || non_empty(LEGACY_OWNERS_ENV),
        }
    }

    /// 测试辅助：内置 dev 默认值来源（等价 `ALLOW_DEV_DEFAULT=true` 且无文件）。
    pub fn dev_default() -> Self {
        Self {
            file_path: None,
            allow_dev_default: true,
            legacy_csv_present: false,
        }
    }

    /// 测试辅助：文件来源。
    pub fn from_file(path: impl Into<String>) -> Self {
        Self {
            file_path: Some(path.into()),
            allow_dev_default: false,
            legacy_csv_present: false,
        }
    }
}

/// 明文 bootstrap token → 带版本标识的 SHA-256 摘要（`sha256:<hex>`）。
///
/// WP-LMMS-CONSUMER-BOOTSTRAP-FIX1：`token_hash` 列自 V008 起只存该摘要，
/// 明文仅在 create / rotate / seed 的瞬间存在于内存（响应里返回一次）。
/// 认证时对输入做同样的摘要再与列值等值比较——SHA-256 输出不可预测，
/// SQL 索引等值匹配不泄漏可用于伪造凭据的信息（时序侧信道评估见
/// 交付报告；无摘要前无法构造有意义的探测输入）。
pub fn digest_token(plain: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(plain.as_bytes());
    format!("sha256:{}", hex::encode(hasher.finalize()))
}

/// 判断列值是否为带版本标识的 SHA-256 摘要。明文 token 即使恰好是 64 位 hex，
/// 也不会与摘要格式冲突。
pub fn is_sha256_digest(value: &str) -> bool {
    value
        .strip_prefix("sha256:")
        .is_some_and(|hex| hex.len() == 64 && hex.chars().all(|c| c.is_ascii_hexdigit()))
}

/// seed token 的**未替换占位值**检测（WP-LMMS-CONSUMER-BOOTSTRAP-FIX2 P1-01）。
///
/// 集中化真相源：规则只在本函数维护一份，Bash / PowerShell 启动脚本
/// **不重复实现**（脚本只做文件存在性预检 + 首次部署指引，内容校验由
/// token-service 启动时 fail-closed 兜底）。
///
/// 覆盖仓库实际使用的两类模板占位约定：
/// - `CHANGE_ME` 前缀（大小写不敏感）——`service-bootstrap.json.example`
///   用的 `CHANGE_ME_strong_random_40chars` 及部署人员可能写出的其他变体；
/// - `__SET_BY_OPS__`（精确、大小写不敏感）——`.env.example` 的占位约定。
///
/// ⚠️ 刻意**不**匹配 `dev-bt-*`：那是 `ALLOW_DEV_DEFAULT=true` 路径的合法
/// dev token，不是占位值（不得误判）。
pub fn is_placeholder_token(token: &str) -> bool {
    let lower = token.trim().to_ascii_lowercase();
    lower.starts_with("change_me") || lower == "__set_by_ops__"
}

/// seed token 的格式要求（FIX2 P1-01；错误原因供上层拼 owner 前缀）。
///
/// - 禁止空白 / 控制字符；
/// - 长度 6..=256 个字符；
/// - 允许任意非空白字符串外观，包括 64 位 hex，因为摘要使用独立前缀。
fn validate_seed_token_format(token: &str) -> Result<(), &'static str> {
    if token.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err("token contains whitespace or control characters");
    }
    let length = token.chars().count();
    if !(6..=256).contains(&length) {
        return Err("token length must be between 6 and 256 characters");
    }
    if is_sha256_digest(token) {
        return Err("token uses the reserved sha256: digest prefix");
    }
    Ok(())
}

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
/// 用途：**仅当 `SERVICE_BOOTSTRAP_ALLOW_DEV_DEFAULT=true` 显式启用时**，
/// 供 dev 栈开箱跑通（否则 `SERVICE_BOOTSTRAP_FILE` 未设置即拒绝启动）。
/// 值与 `infrastructure/lmms-dev/.env` 的 dev 固定值保持一致。
///
/// ⚠️ 仅限 dev。生产环境必须提供 `SERVICE_BOOTSTRAP_FILE`（fail-closed：
/// 缺配置拒绝启动，绝不静默落到这里的硬编码 dev token）。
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
    /// 带 `sha256:` 版本标识的 SHA-256 摘要（V008 起；历史明文行由 V008 迁移转换，迁移前的
    /// 旧行靠认证路径的明文兜底读保持可用）。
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
///   1. token_hash 精确匹配（V008 起列值 = `sha256:` + SHA-256(明文)，先按摘要查）；
///   2. status = 'active'；
///   3. expires_at IS NULL 或 expires_at > NOW()。
///
/// 兼容兜底：摘要未命中时再按原始输入查一次——覆盖「V008 迁移未跑 /
/// `MIGRATIONS_REQUIRED=false`」的存量明文行，保证迁移失败不会留下无法
/// 认证的状态。命中明文行打 warn 提示运维尽快完成迁移；两条路径都不得
/// 在错误信息 / 日志中回显输入。
pub async fn find_active_owner_by_token(
    pool: &DbPool,
    plain: &str,
) -> Result<Option<String>, sqlx::Error> {
    let row: Option<(String,)> = db_fetch_optional!(
        pool,
        (String,),
        "SELECT owner FROM token_bootstrap_tokens \
         WHERE token_hash = ? \
           AND status = 'active' \
           AND (expires_at IS NULL OR expires_at > NOW())",
        digest_token(plain)
    )?;
    if let Some((owner,)) = row {
        return Ok(Some(owner));
    }

    // Legacy 兜底：pre-V008 明文行。
    let legacy: Option<(String,)> = db_fetch_optional!(
        pool,
        (String,),
        "SELECT owner FROM token_bootstrap_tokens \
         WHERE token_hash = ? \
           AND status = 'active' \
           AND (expires_at IS NULL OR expires_at > NOW())",
        plain
    )?;
    if legacy.is_some() {
        tracing::warn!(
            "bootstrap token matched a pre-V008 plaintext row; \
             run migrations (V008) to convert token_hash to SHA-256 digests"
        );
    }
    Ok(legacy.map(|(owner,)| owner))
}

/// 解析 seed JSON 文本 → `(owner, token)` 列表（SERVICE_BOOTSTRAP_FILE）。
///
/// 结构：`{"services": [{"owner": "...", "token": "..."}, ...]}`。
/// 策略（**fail-closed**，与旧 CSV env 一致）：
///   - 非法 JSON / 空 services / owner 重复或字符非法 → Err；
///   - token：空 / 全空白 / 未替换占位值（[`is_placeholder_token`]）/
///     格式不合法（[`validate_seed_token_format`]）/
///     **多个 owner 复用同一 token**（按实际 token 值判重，FIX2 P1-01）
///     → Err，调用方拒绝启动；
///   - 错误信息只指出涉及 owner 与错误类型，**绝不回显 token 值 / 摘要**。
///   - 绝不能回退到内置默认值——那会让生产环境静默用上硬编码 dev token。
pub fn parse_seed_file(text: &str) -> Result<Vec<SeedPair>, String> {
    let file: BootstrapSeedFile = serde_json::from_str(text)
        .map_err(|e| format!("bootstrap seed file is not valid JSON: {e}"))?;

    let mut pairs: Vec<SeedPair> = Vec::with_capacity(file.services.len());
    let mut seen = std::collections::BTreeSet::new();
    // FIX2 P1-01：按实际 token 值判重（不是只比 owner）——两个 owner 共用
    // 一个 token 时，任一处泄漏即两个身份同时沦陷，且审计无法区分调用方。
    // token 值 → 首个 owner（错误信息只点名 owner，绝不回显 token）。
    let mut seen_tokens = std::collections::HashMap::new();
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
        if is_placeholder_token(token) {
            return Err(format!(
                "bootstrap seed file owner `{owner}` uses an unreplaced placeholder \
                 token — replace every template/example value with an independently \
                 generated strong random secret before deploying"
            ));
        }
        if let Err(reason) = validate_seed_token_format(token) {
            return Err(format!(
                "bootstrap seed file owner `{owner}` has an invalid token: {reason}"
            ));
        }
        if let Some(first_owner) = seen_tokens.get(token) {
            return Err(format!(
                "bootstrap seed file has a duplicate token shared by owners \
                 `{first_owner}` and `{owner}` — every owner must use its own \
                 independently generated secret"
            ));
        }
        seen_tokens.insert(token.to_string(), owner.to_string());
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

/// WP-LMMS-CONSUMER-BOOTSTRAP-FIX2 P2-01：**独占**创建 seed 文件。
///
/// - 权限于创建时生效（Unix `create_new + mode(0o600)`；umask 只会收紧，
///   组/other 位从未被请求——不依赖 umask 恰好安全，也不"先宽松创建再
///   chmod"）；Windows 不编译 mode（ACL 继承目录默认，不引入 Unix 专用
///   失败路径）。
/// - **绝不覆盖现有凭证文件**：`create_new` 独占语义；文件已存在返回
///   `Ok(false)`，调用方必须改读现有文件（并发创建的败者采纳胜者）。
/// - 返回：`Ok(true)` = 本进程创建成功；`Ok(false)` = 已存在（并发或
///   TOCTOU 竞态，语义明确）；`Err` = 其他 IO 失败（fail-closed 上抛）。
fn create_seed_file_exclusive(path: &str, text: &str) -> std::io::Result<bool> {
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    match opts.open(path) {
        Ok(mut file) => {
            use std::io::Write;
            file.write_all(text.as_bytes())?;
            Ok(true)
        }
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => Ok(false),
        Err(e) => Err(e),
    }
}

/// 按 [`SeedConfig`] 解析 seed 来源。
///
/// 策略（WP-LMMS-CONSUMER-BOOTSTRAP-FIX1，fail-closed）：
///   1. 旧 CSV env 仍有值且 `SERVICE_BOOTSTRAP_FILE` 未设置 → **Err 拒绝
///      启动**（CSV 已不被读取，静默忽略会让存量部署无提示失效——必须给
///      出迁移指引）；CSV 与 FILE 并存时以 FILE 为准并 warn 提示清理。
///   2. `SERVICE_BOOTSTRAP_FILE` 设置 → 文件缺失则生成（随机 secret）再读；
///      文件存在直接读。内容交 [`parse_seed_file`] 校验，问题向上返回。
///   3. 未设置 FILE：
///      - `SERVICE_BOOTSTRAP_ALLOW_DEV_DEFAULT=true` → 内置 dev 默认值（warn）；
///      - 否则 **Err 拒绝启动**——绝不静默使用硬编码 dev 凭证。
fn resolve_seed_source(cfg: &SeedConfig) -> Result<Vec<SeedPair>, String> {
    if cfg.legacy_csv_present && cfg.file_path.is_none() {
        return Err(format!(
            "{LEGACY_TOKENS_ENV} / {LEGACY_OWNERS_ENV} are no longer read since PR #30 \
             (JSON seed file instead). Set {BOOTSTRAP_FILE_ENV} to a JSON file \
             `{{\"services\":[{{\"owner\":\"...\",\"token\":\"...\"}}]}}` — migrate the \
             existing CSV pairs 1:1 into that file, then remove both CSV envs. \
             Refusing to start so the change is visible instead of silently ignored."
        ));
    }
    if cfg.legacy_csv_present {
        tracing::warn!(
            "{LEGACY_TOKENS_ENV}/{LEGACY_OWNERS_ENV} are set but no longer read \
             (superseded by {BOOTSTRAP_FILE_ENV}); remove them from the deploy config"
        );
    }

    let Some(path) = cfg.file_path.as_deref() else {
        if !cfg.allow_dev_default {
            return Err(format!(
                "{BOOTSTRAP_FILE_ENV} is not set; refusing to fall back to built-in dev \
                 credentials. Provide a JSON seed file via {BOOTSTRAP_FILE_ENV}, or set \
                 {ALLOW_DEV_DEFAULT_ENV}=true explicitly in a dev deployment."
            ));
        }
        tracing::warn!(
            "{BOOTSTRAP_FILE_ENV} not set; {ALLOW_DEV_DEFAULT_ENV}=true explicitly allows \
             built-in dev defaults ({} owners) — dev only, never for production",
            DEFAULT_DEV_BOOTSTRAP.len()
        );
        return Ok(DEFAULT_DEV_BOOTSTRAP
            .iter()
            .map(|(o, t)| (Cow::Borrowed(*o), Cow::Borrowed(*t)))
            .collect());
    };

    let text = match std::fs::read_to_string(path) {
        Ok(text) => {
            tracing::info!(
                path,
                "{BOOTSTRAP_FILE_ENV} found; seeding service identities from it"
            );
            text
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            let generated = generate_seed_file_text();
            match create_seed_file_exclusive(path, &generated) {
                Ok(true) => {
                    tracing::info!(
                        path,
                        "{BOOTSTRAP_FILE_ENV} missing; generated seed file with random \
                         tokens (mode 0600 on unix, created exclusively — existing files \
                         are never overwritten) — distribute each token to its service, \
                         restart NOT required (already seeded from the generated file)"
                    );
                    generated
                }
                // 并发创建 / 竞态：另一进程已抢先创建同一文件。**采纳现有
                // 文件**（胜者已按其内容 seed），绝不覆盖——读取失败则明确
                // 报错（fail-closed），不让任何一方静默跑在对方不知道的
                // 凭证上。
                Ok(false) => {
                    let text = std::fs::read_to_string(path).map_err(|e| {
                        format!(
                            "{BOOTSTRAP_FILE_ENV} `{path}` was created concurrently \
                             but is unreadable: {e}"
                        )
                    })?;
                    tracing::info!(
                        path,
                        "{BOOTSTRAP_FILE_ENV} missing but created concurrently by \
                         another process; adopting the existing file"
                    );
                    text
                }
                Err(e) => {
                    return Err(format!(
                        "{BOOTSTRAP_FILE_ENV} `{path}` does not exist and could not \
                         be generated: {e}"
                    ));
                }
            }
        }
        Err(e) => {
            return Err(format!("{BOOTSTRAP_FILE_ENV} `{path}` unreadable: {e}"));
        }
    };

    parse_seed_file(&text).map_err(|e| format!("{BOOTSTRAP_FILE_ENV} `{path}`: {e}"))
}

/// 启动时 seed：按进程 env（[`SeedConfig::from_lookup`]）解析来源并把
/// `(owner, token)` 对写入表。
///
/// 语义：**按 owner 补插**——表里没有该 owner 才 INSERT，已有的行不动。
/// 这样既能首次灌入默认数据，又不会覆盖运维已 rotate 过的 token。
///
/// 幂等：重复启动不会重复插入（owner 是主键 + 先查后插）。
/// 返回实际插入行数。配置错误（含 fail-closed 拒绝）以 `sqlx::Error::Protocol`
/// 上抛，调用方 expect 即拒绝启动，错误信息可读。
pub async fn seed_bootstrap_tokens(pool: &DbPool) -> Result<u64, sqlx::Error> {
    let cfg = SeedConfig::from_lookup(|k| std::env::var(k));
    seed_bootstrap_tokens_with(pool, &cfg).await
}

/// 测试 / 工具入口：显式传入 [`SeedConfig`]（避免测试竞争进程 env）。
pub async fn seed_bootstrap_tokens_with(
    pool: &DbPool,
    cfg: &SeedConfig,
) -> Result<u64, sqlx::Error> {
    let pairs = resolve_seed_source(cfg).map_err(|e| {
        // 用一个可还原的 sqlx 错误承载配置错误，调用方 expect 时能拿到 msg
        sqlx::Error::Protocol(format!("bootstrap token config invalid: {e}"))
    })?;
    seed_pairs(pool, pairs).await
}

/// 把 `(owner, token)` 对按 owner 幂等写入表（[`seed_bootstrap_tokens`] 的
/// 主体；独立成函数供测试与文件/默认值两条来源路径复用）。
///
/// ⚠️ 本函数是**纯写入器**，不做 seed 配置校验（唯一性 / 占位值 / 格式
/// 都在 [`parse_seed_file`]）。生产入口唯一：
/// `main.rs → seed_bootstrap_tokens(_with) → resolve_seed_source → 这里`，
/// 全程经过校验；直接调用本函数（绕过校验）仅限测试。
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
            digest_token(token.as_ref())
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
        digest_token(plain),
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
    } else {
        // grace=0 = 立即失效：正式行旧摘要下面的 UPDATE 直接覆盖，同时必须
        // 清掉上一轮 grace 遗留的 `#old` 行——否则"立即失效"的旧 token 仍可
        // 通过遗留行认证到它自己的过期时刻（语义缝隙，FIX1 修复）。
        let grace_owner = format!("{owner}#old");
        db_tx_execute!(
            tx,
            "DELETE FROM token_bootstrap_tokens WHERE owner = ?",
            &grace_owner
        )?;
    }

    // 正式行换成新 token（存摘要），清掉 expires_at（永久有效）。
    // 旧摘要已在宽限分支原样搬去 `#old` 行（本函数生成的摘要/迁移后的
    // 摘要都是 SHA-256 hex；pre-V008 明文行搬的也是原值，认证兜底可读）。
    db_tx_execute!(
        tx,
        "UPDATE token_bootstrap_tokens \
         SET token_hash = ?, expires_at = NULL, status = 'active', updated_at = ? \
         WHERE owner = ?",
        digest_token(&new_plain),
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
            {"owner":"iam-service","token":"token-a"},
            {"owner":"ai-pm","token":"token-b"}
        ]}"#;
        let pairs = parse_seed_file(text).expect("valid file");
        assert_eq!(pairs.len(), 2);
        assert_eq!(pairs[0].0.as_ref(), "iam-service");
        assert_eq!(pairs[0].1.as_ref(), "token-a");
        assert_eq!(pairs[1].0.as_ref(), "ai-pm");
    }

    #[test]
    fn parse_seed_file_trims_whitespace() {
        let text = r#"{"services":[{"owner":"  ai-pm  ","token":"  token6  "}]}"#;
        let pairs = parse_seed_file(text).expect("valid file");
        assert_eq!(pairs[0].0.as_ref(), "ai-pm");
        assert_eq!(pairs[0].1.as_ref(), "token6");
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
            {"owner":"ai-pm","token":"token-a"},
            {"owner":"ai-pm","token":"token-b"}
        ]}"#;
        let err = parse_seed_file(text).expect_err("must reject");
        assert!(err.contains("duplicate owner"), "err: {err}");
    }

    #[test]
    fn parse_seed_file_rejects_bad_owner_charset_and_empty_token() {
        let bad_owner = r#"{"services":[{"owner":"bad owner!","token":"token6"}]}"#;
        let err = parse_seed_file(bad_owner).expect_err("must reject");
        assert!(err.contains("is invalid"), "err: {err}");

        let empty_token = r#"{"services":[{"owner":"ai-pm","token":"   "}]}"#;
        let err = parse_seed_file(empty_token).expect_err("must reject");
        assert!(err.contains("empty token"), "err: {err}");
    }

    // ── FIX2 P1-01：token 唯一性 / 占位值 / 格式（fail-closed 强化）─────────

    #[test]
    fn parse_seed_file_rejects_duplicate_token_across_owners() {
        // 两个 owner 复用同一 token 值 → 拒绝；错误信息点名双方 owner 但
        // 绝不回显 token 值。
        let text = r#"{"services":[
            {"owner":"ai-pm","token":"same-secret-value"},
            {"owner":"artifact-service","token":"same-secret-value"}
        ]}"#;
        let err = parse_seed_file(text).expect_err("duplicate token must be rejected");
        assert!(err.contains("duplicate token"), "err: {err}");
        assert!(err.contains("ai-pm"), "err must name first owner: {err}");
        assert!(
            err.contains("artifact-service"),
            "err must name second owner: {err}"
        );
        assert!(
            !err.contains("same-secret-value"),
            "error must not echo the token value: {err}"
        );
    }

    #[test]
    fn parse_seed_file_accepts_distinct_tokens_for_every_owner() {
        let text = r#"{"services":[
            {"owner":"ai-pm","token":"token-a"},
            {"owner":"artifact-service","token":"token-b"},
            {"owner":"notification-service","token":"token-c"}
        ]}"#;
        let pairs = parse_seed_file(text).expect("distinct tokens are valid");
        assert_eq!(pairs.len(), 3);
    }

    #[test]
    fn parse_seed_file_rejects_change_me_placeholders() {
        for placeholder in [
            "CHANGE_ME",
            "CHANGE_ME_strong_random_40chars",
            "change_me_fix_me",
            "Change_Me_Please",
            "  CHANGE_ME  ", // trim 后命中
        ] {
            let text = format!(r#"{{"services":[{{"owner":"ai-pm","token":"{placeholder}"}}]}}"#);
            let err = parse_seed_file(&text).expect_err("placeholder must be rejected");
            assert!(
                err.contains("placeholder"),
                "`{placeholder}` must be flagged: {err}"
            );
            assert!(
                !err.contains(placeholder.trim()),
                "error must not echo the token value: {err}"
            );
        }
    }

    #[test]
    fn parse_seed_file_rejects_set_by_ops_placeholder() {
        let text = r#"{"services":[{"owner":"ai-pm","token":"__SET_BY_OPS__"}]}"#;
        let err = parse_seed_file(text).expect_err("placeholder must be rejected");
        assert!(err.contains("placeholder"), "err: {err}");
    }

    #[test]
    fn placeholder_detection_spares_dev_default_tokens() {
        // dev 合法 token 不是占位值（ALLOW_DEV_DEFAULT 路径继续可用）。
        for (owner, token) in DEFAULT_DEV_BOOTSTRAP {
            assert!(
                !is_placeholder_token(token),
                "dev token for {owner} must not be flagged as placeholder"
            );
        }
        assert!(!is_placeholder_token("dev-bt-iam-service"));
        assert!(is_placeholder_token("change_me"));
        assert!(is_placeholder_token("__set_by_ops__"));
    }

    #[test]
    fn parse_seed_file_accepts_64hex_and_rejects_whitespace_or_short_tokens() {
        // 明文即使恰好是 64 位 hex，也不会与 sha256:<hex> 摘要格式冲突。
        let hex_token = "a".repeat(64);
        let text = format!(r#"{{"services":[{{"owner":"ai-pm","token":"{hex_token}"}}]}}"#);
        assert!(parse_seed_file(&text).is_ok(), "64-hex plaintext is valid");

        let reserved = format!(
            r#"{{"services":[{{"owner":"ai-pm","token":"sha256:{}"}}]}}"#,
            "a".repeat(64)
        );
        let err = parse_seed_file(&reserved).expect_err("digest namespace is reserved");
        assert!(err.contains("reserved sha256"), "err: {err}");

        let six = r#"{"services":[{"owner":"ai-pm","token":"123456"}]}"#;
        assert!(parse_seed_file(six).is_ok(), "six-character token is valid");

        let short = r#"{"services":[{"owner":"ai-pm","token":"12345"}]}"#;
        let err = parse_seed_file(short).expect_err("five-character token must be rejected");
        assert!(err.contains("6 and 256"), "err: {err}");

        // 含空白字符的 token → 拒绝。
        let spaced = r#"{"services":[{"owner":"ai-pm","token":"bad token with spaces"}]}"#;
        let err = parse_seed_file(spaced).expect_err("must reject");
        assert!(err.contains("whitespace"), "err: {err}");
    }

    #[test]
    fn placeholder_example_file_is_rejected_as_production_config() {
        // 与 examples/*/config/token-service/service-bootstrap.json.example
        // 同内容的模板文件必须被拒绝（部署人员原样 cp 后不能静默生效）。
        let example = r#"{
  "services": [
    { "owner": "iam-service", "token": "CHANGE_ME_strong_random_40chars" },
    { "owner": "token-service", "token": "CHANGE_ME_strong_random_40chars" }
  ]
}"#;
        let err = parse_seed_file(example).expect_err("template must be rejected");
        assert!(err.contains("placeholder"), "err: {err}");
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

    // ── FIX2 P2-01：seed 文件独占创建 + 权限 ────────────────────────────────

    fn temp_seed_path(tag: &str) -> String {
        let dir = std::env::temp_dir().join(format!("bt-seed-perm-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("mkdir");
        dir.join(format!("{tag}-{}.json", uuid::Uuid::new_v4().simple()))
            .to_string_lossy()
            .to_string()
    }

    #[test]
    fn create_seed_file_exclusive_creates_with_content() {
        let path = temp_seed_path("fresh");
        let text = r#"{"services":[{"owner":"ai-pm","token":"token6"}]}"#;
        assert!(create_seed_file_exclusive(&path, text).expect("create fresh"));
        assert_eq!(std::fs::read_to_string(&path).expect("read back"), text);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn create_seed_file_exclusive_never_overwrites_existing_file() {
        // 已有凭证文件：独占创建必须返回"已存在"，且**原内容一个字节不动**
        //（并发/竞态下绝不覆盖别人的凭证）。
        let path = temp_seed_path("existing");
        std::fs::write(
            &path,
            r#"{"services":[{"owner":"keep","token":"keep-token"}]}"#,
        )
        .expect("pre-create");
        let created =
            create_seed_file_exclusive(&path, r#"{"services":[{"owner":"other","token":"x"}]}"#)
                .expect("must report exists, not error");
        assert!(!created, "must return Ok(false) for an existing file");
        assert_eq!(
            std::fs::read_to_string(&path).expect("read back"),
            r#"{"services":[{"owner":"keep","token":"keep-token"}]}"#,
            "existing credential file must be untouched"
        );
        let _ = std::fs::remove_file(&path);
    }

    #[cfg(unix)]
    #[test]
    fn created_seed_file_has_0600_permissions() {
        use std::os::unix::fs::PermissionsExt;
        let path = temp_seed_path("mode");
        let text = generate_seed_file_text();
        assert!(create_seed_file_exclusive(&path, &text).expect("create"));
        let mode = std::fs::metadata(&path)
            .expect("metadata")
            .permissions()
            .mode();
        assert_eq!(
            mode & 0o777,
            0o600,
            "seed file must be 0600 at creation time (no umask reliance)"
        );
        let _ = std::fs::remove_file(&path);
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

    // ── WP-LMMS-CONSUMER-BOOTSTRAP-FIX1：摘要化 + seed 策略 ────────────────

    #[test]
    fn digest_token_matches_known_sha256_vector() {
        // 已知向量 sha256("abc") =
        assert_eq!(
            digest_token("abc"),
            "sha256:ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(digest_token("token-a"), digest_token("token-a"));
        let d = digest_token("token-a");
        assert_eq!(d.len(), 71);
        assert!(is_sha256_digest(&d));
        assert_ne!(digest_token("dev-bt-iam-service"), "dev-bt-iam-service");
    }

    #[test]
    fn is_sha256_digest_discriminates_versioned_digest_from_plaintext() {
        assert!(is_sha256_digest(&digest_token("whatever")));
        assert!(!is_sha256_digest("dev-bt-iam-service"));
        assert!(!is_sha256_digest(""));
        assert!(!is_sha256_digest(&"a".repeat(64))); // valid 64-hex plaintext
        assert!(!is_sha256_digest("sha256:not-a-digest"));
    }

    fn lookup<'a>(
        pairs: &'a [(&'a str, &'a str)],
    ) -> impl Fn(&str) -> Result<String, std::env::VarError> + 'a {
        move |k| {
            for (name, value) in pairs {
                if *name == k {
                    return Ok((*value).to_string());
                }
            }
            Err(std::env::VarError::NotPresent)
        }
    }

    #[test]
    fn seed_policy_no_config_no_dev_optin_refuses() {
        let cfg = SeedConfig::from_lookup(lookup(&[]));
        let err = resolve_seed_source(&cfg).expect_err("must refuse startup");
        assert!(err.contains(ALLOW_DEV_DEFAULT_ENV), "err: {err}");
    }

    #[test]
    fn seed_policy_dev_optin_yields_builtin_defaults() {
        let cfg = SeedConfig::from_lookup(lookup(&[(ALLOW_DEV_DEFAULT_ENV, "true")]));
        let pairs = resolve_seed_source(&cfg).expect("dev opt-in must resolve");
        assert_eq!(pairs.len(), DEFAULT_DEV_BOOTSTRAP.len());
    }

    #[test]
    fn seed_policy_legacy_csv_without_file_refuses_with_migration_hint() {
        let cfg = SeedConfig::from_lookup(lookup(&[(LEGACY_TOKENS_ENV, "token-a,token-b")]));
        let err = resolve_seed_source(&cfg).expect_err("must refuse startup");
        assert!(err.contains(LEGACY_TOKENS_ENV), "err: {err}");
        assert!(err.contains(BOOTSTRAP_FILE_ENV), "err must guide migration");
    }

    #[test]
    fn seed_policy_legacy_csv_with_file_warns_but_uses_file() {
        let dir = std::env::temp_dir().join(format!("bt-seed-pol-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("mkdir");
        let path = dir.join("csv-with-file.json");
        std::fs::write(
            &path,
            r#"{"services":[{"owner":"ai-pm","token":"token6"}]}"#,
        )
        .expect("write seed");
        let path_str = path.to_string_lossy().to_string();
        let cfg = SeedConfig::from_lookup(lookup(&[
            (LEGACY_TOKENS_ENV, "token-a"),
            (LEGACY_OWNERS_ENV, "old-owner"),
            (BOOTSTRAP_FILE_ENV, &path_str),
        ]));
        let pairs = resolve_seed_source(&cfg).expect("file wins over legacy csv");
        assert_eq!(pairs.len(), 1);
        assert_eq!(pairs[0].0.as_ref(), "ai-pm");
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn seed_policy_file_without_dev_optin_reads_file() {
        let dir = std::env::temp_dir().join(format!("bt-seed-pol2-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("mkdir");
        let path = dir.join("file-only.json");
        std::fs::write(
            &path,
            r#"{"services":[{"owner":"artifact-service","token":"token6"}]}"#,
        )
        .expect("write seed");
        let path_str = path.to_string_lossy().to_string();
        let cfg = SeedConfig::from_lookup(lookup(&[(BOOTSTRAP_FILE_ENV, &path_str)]));
        let pairs = resolve_seed_source(&cfg).expect("file mode needs no dev opt-in");
        assert_eq!(pairs.len(), 1);
        assert_eq!(pairs[0].0.as_ref(), "artifact-service");
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn seed_policy_empty_values_count_as_unset() {
        // 空 / 空白值等价于未设置：不触发 CSV 检测、不触发 dev 回退。
        let cfg = SeedConfig::from_lookup(lookup(&[
            (LEGACY_TOKENS_ENV, "  "),
            (BOOTSTRAP_FILE_ENV, " "),
        ]));
        assert!(!cfg.legacy_csv_present);
        assert_eq!(cfg.file_path, None);
        let err = resolve_seed_source(&cfg).expect_err("must refuse startup");
        assert!(err.contains(ALLOW_DEV_DEFAULT_ENV), "err: {err}");
    }
}
