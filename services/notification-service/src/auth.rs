pub use idevance_jwt_ctx::Principal;

pub type Identity = Principal;

pub trait AdminCheck {
    fn is_admin(&self) -> bool;

    /// 公告管理操作的统一授权入口：显式权限码优先
    /// （`contracts/permissions.yaml` → `idevance_authz::perms`），内置管理角色
    /// 作为存量兼容通道 —— `iam_permissions` 表的 seed 尚未覆盖全部权限码，
    /// 存量 tenant_admin JWT 的 permissions 可能不含新码；角色→权限码映射
    /// 收敛完成后可移除角色回退，只留权限码判断。
    fn can_manage(&self, perm: &str) -> bool;
}

impl AdminCheck for Principal {
    fn is_admin(&self) -> bool {
        self.has_role("admin")
            || self.has_role("tenant_admin")
            || self.has_role("notification.admin")
    }

    fn can_manage(&self, perm: &str) -> bool {
        self.has_permission(perm) || self.is_admin()
    }
}
