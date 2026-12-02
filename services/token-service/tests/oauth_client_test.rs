// WP-1C-S1：本文件原 11 个 DB 用例已迁至 store 层测试
// （`oauth_client_store_contract_test.rs` / `oauth_client_store_inmemory_test.rs`，
// 逐条映射见 `docs/testing/wp1c-s1-oauth-client-store/01-delivery-report.md`）。
// 仅保留 2 个纯函数测试（无 DB 交互）。
use token_service::service::oauth_client_svc::{generate_client_id, generate_client_secret};

#[test]
fn generate_client_secret_has_correct_length() {
    let s = generate_client_secret();
    assert_eq!(s.len(), 40);
    assert!(s.chars().all(|c| c.is_ascii_alphanumeric()));
}

#[test]
fn generate_client_id_slugifies_and_appends_suffix() {
    let id = generate_client_id("My Service!");
    let parts: Vec<&str> = id.rsplitn(2, '-').collect();
    assert_eq!(parts.len(), 2);
    assert_eq!(parts[0].len(), 6, "随机后缀必须 6 位");
    assert!(id.starts_with("my-service"));

    // 空名称 fallback 为 "client-"
    let id2 = generate_client_id("");
    assert!(id2.starts_with("client-"));
}
