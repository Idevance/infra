//! WP-LMMS-CONSUMER-BOOTSTRAP-FIX1：服务身份 seed 配置与摘要存储集成测试。
//!
//! 覆盖任务书 §5 的三类断言：
//! 1. Seed 配置：JSON seed 初始化（含首批外部消费者 `ai-pm` /
//!    `artifact-service`）、per-owner 幂等不覆盖、文件缺失自动生成、
//!    fail-closed（无配置且未显式允许 dev 默认 → 拒绝启动）。
//! 2. 凭证安全：DB 不存明文（token_hash = SHA-256(明文)）、正确 token 认证
//!    命中、错误 token miss。
//! 3. V008 迁移：存量明文行 → 摘要（幂等可重试），迁移后原明文仍可认证；
//!    未迁移的明文行走兜底读也可认证（迁移失败不留无法认证状态）。

mod common;

use digua_common_db::db_fetch_optional;
use token_service::db::{run_rust_step, RustMigrationStep};
use token_service::models::bootstrap_token as bt;

/// 首批外部消费者 + 内部链路的 seed 文件内容（与文档示例一致）。
const CONSUMER_SEED: &str = r#"{"services":[
    {"owner":"iam-service","token":"seed-tok-iam"},
    {"owner":"token-service","token":"seed-tok-token"},
    {"owner":"notification-service","token":"seed-tok-ntf"},
    {"owner":"audit-service","token":"seed-tok-audit"},
    {"owner":"prue_backend","token":"seed-tok-prue"},
    {"owner":"api-gateway","token":"seed-tok-gateway"},
    {"owner":"file-service","token":"seed-tok-file"},
    {"owner":"ai-pm","token":"seed-tok-ai-pm"},
    {"owner":"artifact-service","token":"seed-tok-artifact"}
]}"#;

async fn owner_status(pool: &token_service::db::DbPool, owner: &str) -> Option<String> {
    let row: Option<(String,)> = db_fetch_optional!(
        pool,
        (String,),
        "SELECT status FROM token_bootstrap_tokens WHERE owner = ?",
        owner
    )
    .expect("query owner status");
    row.map(|(s,)| s)
}

async fn stored_hash(pool: &token_service::db::DbPool, owner: &str) -> Option<String> {
    let row: Option<(String,)> = db_fetch_optional!(
        pool,
        (String,),
        "SELECT token_hash FROM token_bootstrap_tokens WHERE owner = ?",
        owner
    )
    .expect("query token_hash");
    row.map(|(h,)| h)
}

// ── Seed 配置 ────────────────────────────────────────────────────────────────

#[tokio::test]
async fn consumer_seed_file_initializes_ai_pm_and_artifact_service() {
    let dir = std::env::temp_dir().join(format!("bt-seed-cons-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("mkdir");
    let path = dir.join("consumers.json");
    std::fs::write(&path, CONSUMER_SEED).expect("write seed file");

    let pool = common::spawn_mysql().await;
    let cfg = bt::SeedConfig::from_file(path.to_string_lossy().to_string());
    let inserted = bt::seed_bootstrap_tokens_with(&pool, &cfg)
        .await
        .expect("seed from consumer file");
    assert_eq!(inserted, 9, "all nine owners must be inserted on fresh db");

    for owner in [
        "iam-service",
        "token-service",
        "notification-service",
        "audit-service",
        "prue_backend",
        "api-gateway",
        "file-service",
        "ai-pm",
        "artifact-service",
    ] {
        assert_eq!(
            owner_status(&pool, owner).await.as_deref(),
            Some("active"),
            "owner {owner} must be active"
        );
    }

    // 认证面：两个外部消费者的 token 均可换 owner。
    for (owner, plain) in [
        ("ai-pm", "seed-tok-ai-pm"),
        ("artifact-service", "seed-tok-artifact"),
    ] {
        let resolved = bt::find_active_owner_by_token(&pool, plain)
            .await
            .expect("auth lookup")
            .expect("token must authenticate");
        assert_eq!(resolved, owner);
    }
    let _ = std::fs::remove_file(&path);
}

#[tokio::test]
async fn seed_does_not_overwrite_existing_owner() {
    let pool = common::spawn_mysql().await;
    // 首次 seed：ai-pm = tok-v1（经 seed_pairs，落摘要）。
    let inserted = bt::seed_pairs(
        &pool,
        vec![
            (
                std::borrow::Cow::Borrowed("ai-pm"),
                std::borrow::Cow::Borrowed("tok-v1"),
            ),
            (
                std::borrow::Cow::Borrowed("artifact-service"),
                std::borrow::Cow::Borrowed("tok-a1"),
            ),
        ],
    )
    .await
    .expect("first seed");
    assert_eq!(inserted, 2);

    // 二次 seed 同 owner 换 token 值：必须被忽略（rotate 才能换 secret）。
    let inserted2 = bt::seed_pairs(
        &pool,
        vec![
            (
                std::borrow::Cow::Borrowed("ai-pm"),
                std::borrow::Cow::Borrowed("tok-v2"),
            ),
            (
                std::borrow::Cow::Borrowed("artifact-service"),
                std::borrow::Cow::Borrowed("tok-a2"),
            ),
            (
                std::borrow::Cow::Borrowed("file-service"),
                std::borrow::Cow::Borrowed("tok-f1"),
            ),
        ],
    )
    .await
    .expect("second seed");
    assert_eq!(
        inserted2, 1,
        "only the new owner (file-service) may be inserted"
    );

    // ai-pm 仍只认旧 token；新 token 不命中。
    assert_eq!(
        bt::find_active_owner_by_token(&pool, "tok-v1")
            .await
            .expect("v1")
            .as_deref(),
        Some("ai-pm"),
        "rotated-by-file token must NOT take effect"
    );
    assert_eq!(
        bt::find_active_owner_by_token(&pool, "tok-v2")
            .await
            .expect("v2"),
        None,
        "re-seeded token must not authenticate"
    );
}

#[tokio::test]
async fn missing_file_is_generated_with_random_tokens_and_seeded() {
    let dir = std::env::temp_dir().join(format!("bt-seed-gen-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("mkdir");
    let path = dir.join("generated.json");
    std::fs::remove_file(&path).ok();

    let pool = common::spawn_mysql().await;
    let cfg = bt::SeedConfig::from_file(path.to_string_lossy().to_string());
    let inserted = bt::seed_bootstrap_tokens_with(&pool, &cfg)
        .await
        .expect("generate + seed");
    assert_eq!(inserted as usize, bt::DEFAULT_DEV_BOOTSTRAP.len());

    // 文件已生成且可解析；secret 只在文件里，不进 DB 明文。
    let text = std::fs::read_to_string(&path).expect("generated file must exist");
    let pairs = bt::parse_seed_file(&text).expect("generated file must parse");
    assert_eq!(pairs.len(), bt::DEFAULT_DEV_BOOTSTRAP.len());
    for (owner, plain) in &pairs {
        let stored = stored_hash(&pool, owner).await.expect("row exists");
        assert_ne!(stored, *plain, "DB must not store the plaintext");
        assert_eq!(stored, bt::digest_token(plain), "DB must store the digest");
    }
    // FIX2 P2-01：Unix 上生成文件必须创建时即 0600（不依赖 umask）。
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&path)
            .expect("metadata")
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600, "generated seed file must be 0600");
    }
    let _ = std::fs::remove_file(&path);
}

#[tokio::test]
async fn seeded_db_stores_digest_not_plaintext() {
    let pool = common::spawn_mysql().await;
    bt::seed_pairs(
        &pool,
        vec![(
            std::borrow::Cow::Borrowed("ai-pm"),
            std::borrow::Cow::Borrowed("plain-visible-secret"),
        )],
    )
    .await
    .expect("seed");
    let stored = stored_hash(&pool, "ai-pm").await.expect("row exists");
    assert_ne!(
        stored, "plain-visible-secret",
        "plaintext must not be stored"
    );
    assert_eq!(stored, bt::digest_token("plain-visible-secret"));
    assert!(bt::is_sha256_digest(&stored));
}

// ── V008 迁移 ───────────────────────────────────────────────────────────────

#[tokio::test]
async fn v008_converts_plaintext_rows_to_digests_and_auth_still_works() {
    let pool = common::spawn_mysql().await;
    // 迁移链跑完（V008 对空表 no-op），随后直接驱动 rust_step 验证判别与
    // 转换逻辑：明文行 → 摘要，摘要行 → 跳过（幂等可重试）。
    let seeded = bt::seed_pairs(
        &pool,
        vec![
            (
                std::borrow::Cow::Borrowed("ai-pm"),
                std::borrow::Cow::Borrowed("legacy-plain"),
            ),
            (
                std::borrow::Cow::Borrowed("artifact-service"),
                std::borrow::Cow::Borrowed("legacy-plain-2"),
            ),
        ],
    )
    .await
    .expect("seed");
    assert_eq!(seeded, 2);

    // 行已是摘要（seed 写摘要）→ V008 重跑跳过（幂等）。
    run_rust_step(&pool, RustMigrationStep::V008BootstrapTokenDigest)
        .await
        .expect("V008 pass 1 (all already digests)");
    let stored = stored_hash(&pool, "ai-pm").await.expect("row");
    assert!(bt::is_sha256_digest(&stored));

    // 强制把两行改回明文，再跑 V008：必须转换且认证仍命中原明文。
    digua_common_db::db_execute!(
        &pool,
        "UPDATE token_bootstrap_tokens SET token_hash = 'legacy-plain' WHERE owner = 'ai-pm'"
    )
    .expect("revert to plaintext");
    digua_common_db::db_execute!(
        &pool,
        "UPDATE token_bootstrap_tokens SET token_hash = 'legacy-plain-2' WHERE owner = 'artifact-service'"
    )
    .expect("revert to plaintext");

    run_rust_step(&pool, RustMigrationStep::V008BootstrapTokenDigest)
        .await
        .expect("V008 pass 2 (convert plaintext)");

    let ai_hash = stored_hash(&pool, "ai-pm").await.expect("row");
    let art_hash = stored_hash(&pool, "artifact-service").await.expect("row");
    assert_eq!(ai_hash, bt::digest_token("legacy-plain"));
    assert_eq!(art_hash, bt::digest_token("legacy-plain-2"));

    // 转换后认证仍有效（任务书 §4：验证转换后认证仍然有效）。
    assert_eq!(
        bt::find_active_owner_by_token(&pool, "legacy-plain")
            .await
            .expect("auth")
            .as_deref(),
        Some("ai-pm")
    );
    assert_eq!(
        bt::find_active_owner_by_token(&pool, "legacy-plain-2")
            .await
            .expect("auth")
            .as_deref(),
        Some("artifact-service")
    );

    // 再跑一遍：摘要行跳过，无副作用。
    run_rust_step(&pool, RustMigrationStep::V008BootstrapTokenDigest)
        .await
        .expect("V008 pass 3 idempotent");
    assert_eq!(
        stored_hash(&pool, "ai-pm").await.as_deref(),
        Some(ai_hash.as_str())
    );
}

#[tokio::test]
async fn pre_v008_plaintext_row_still_authenticates_via_fallback() {
    // 迁移失败 / MIGRATIONS_REQUIRED=false 的存量库：明文行必须仍可认证
    //（兜底读），保证升级期间不留无法认证的状态。
    let pool = common::spawn_mysql().await;
    digua_common_db::db_execute!(
        &pool,
        "INSERT INTO token_bootstrap_tokens (owner, token_hash, status) \
         VALUES ('ai-pm', 'plaintext-not-migrated', 'active')"
    )
    .expect("insert legacy plaintext row");
    assert_eq!(
        bt::find_active_owner_by_token(&pool, "plaintext-not-migrated")
            .await
            .expect("auth")
            .as_deref(),
        Some("ai-pm"),
        "fallback read must keep pre-V008 rows authenticatable"
    );
    // 摘要路径不受影响：错 token 仍 miss。
    assert_eq!(
        bt::find_active_owner_by_token(&pool, "wrong-token")
            .await
            .expect("auth"),
        None
    );
}

// ── fail-closed（进程 env 层面由纯单测覆盖；这里验证入口签名路径） ───────────

#[tokio::test]
async fn missing_file_writable_dir_seed_flow_end_to_end() {
    // 端到端：seed（含消费者）→ ensure grants → iam-service 主体校验通过
    //（新部署初始化链不被 fail-closed 改动破坏）。
    let dir = std::env::temp_dir().join(format!("bt-seed-e2e-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("mkdir");
    let path = dir.join("e2e.json");
    std::fs::write(&path, CONSUMER_SEED).expect("write seed");

    let pool = common::spawn_mysql().await;
    let cfg = bt::SeedConfig::from_file(path.to_string_lossy().to_string());
    bt::seed_bootstrap_tokens_with(&pool, &cfg)
        .await
        .expect("seed");
    let grants = token_service::models::service_jwt_grant::ensure_system_grants(&pool)
        .await
        .expect("system grants");
    assert!(grants > 0);
    token_service::models::service_jwt_grant::validate_required_principals(&pool)
        .await
        .expect("iam-service principal must be present");
    let _ = std::fs::remove_file(&path);
}


#[tokio::test]
async fn v008_converts_legacy_64_hex_plaintext_without_format_ambiguity() {
    let pool = common::spawn_mysql().await;
    let plain = "a".repeat(64);
    digua_common_db::db_execute!(
        &pool,
        "INSERT INTO token_bootstrap_tokens (owner, token_hash, status) VALUES (?, ?, 'active')",
        "hex-legacy-owner",
        plain.clone()
    )
    .expect("insert 64-hex plaintext fixture");

    run_rust_step(&pool, RustMigrationStep::V008BootstrapTokenDigest)
        .await
        .expect("V008 must treat 64-hex as plaintext, not as an existing digest");

    let stored = stored_hash(&pool, "hex-legacy-owner")
        .await
        .expect("migrated row exists");
    assert_eq!(stored, bt::digest_token(&plain));
    assert!(bt::is_sha256_digest(&stored));
    assert_eq!(
        bt::find_active_owner_by_token(&pool, &plain)
            .await
            .expect("authentication lookup")
            .as_deref(),
        Some("hex-legacy-owner")
    );
}
