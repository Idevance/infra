//! 公告管理权限码契约冒烟：验证 contracts-gen 生成的常量可从 crate 正确导出
//! （注意生成文件的 module_inception 结构：`idevance_authz::perms::perms`）。

#[test]
fn announcement_perm_consts_exist() {
    assert_eq!(
        idevance_authz::perms::perms::NTF_ANNOUNCEMENT_CREATE,
        "NTF_ANNOUNCEMENT_CREATE"
    );
    assert_eq!(
        idevance_authz::perms::perms::NTF_ANNOUNCEMENT_PUBLISH,
        "NTF_ANNOUNCEMENT_PUBLISH"
    );
    assert_eq!(
        idevance_authz::perms::perms::NTF_ANNOUNCEMENT_REVOKE,
        "NTF_ANNOUNCEMENT_REVOKE"
    );
    assert_eq!(
        idevance_authz::perms::perms::NTF_ANNOUNCEMENT_MANAGE_READ,
        "NTF_ANNOUNCEMENT_MANAGE_READ"
    );
    assert!(idevance_authz::perms::is_valid("NTF_ANNOUNCEMENT_CREATE"));
}
