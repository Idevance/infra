# WP-1C-03 Stage A — 推荐架构：OAuthClientStore

**推荐候选：C — token-service OAuth Client**  
**基线：** bd5722f8ea0b9c0132f376bd15af72ba0802487f

## 1. 设计目标

把 OAuth Client 持久化从 oauth_client_svc.rs 中隔离，使业务行为可由 InMemory 测试承载；SQL Store 继续执行现有 MySQL/PostgreSQL 查询。只抽取 OAuth Client 域，不扩张 WP-1C-01 的 TokenStore。

不改变 HTTP 路由、DTO/响应、客户端凭据验证、secret 算法、token_oauth_clients schema、migration、现有 SQL 谓词/排序/分页/affected rows、默认客户端 seed 的非事务顺序、update 的 read-modify-write 流程、reset_secret 返回明文的既有行为。

## 2. 模块建议

新增独立模块：
- src/store/oauth_client.rs：trait、query/page 类型、错误类型。
- src/store/mysql_oauth_client.rs：现有 SQL 原样迁入的 SQL 实现。
- src/store/in_memory_oauth_client.rs：仅 test/test-kit 编译的 InMemory 实现。
- src/store/mod.rs：注册模块和导出。

TokenStore 与 OAuthClientStore 保持两个独立接口；不得合并成万能 TokenStore。

## 3. 建议的数据类型和 trait 签名

以下是实施建议签名，不代表本阶段已创建代码。类型可在实现前由独立复审微调，但不得扩大职责。

    use async_trait::async_trait;
    use chrono::{DateTime, Utc};
    use crate::models::oauth_client::{Client, ClientView};

    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct OAuthClientListQuery {
        pub keyword: Option<String>,
        pub status: Option<String>,
        pub page: u32,
        pub size: u32,
    }

    #[derive(Debug, Clone)]
    pub struct OAuthClientListPage {
        pub items: Vec<ClientView>,
        pub total: i64,
    }

    #[derive(Debug, thiserror::Error)]
    pub enum OAuthClientStoreError {
        #[error("database error: {0}")]
        Database(#[from] sqlx::Error),
        #[error("store backend error: {0}")]
        Backend(String),
    }

    #[async_trait]
    pub trait OAuthClientStore: Send + Sync {
        async fn count_clients(&self) -> Result<i64, OAuthClientStoreError>;
        async fn find_by_id(&self, client_id: &str)
            -> Result<Option<Client>, OAuthClientStoreError>;
        async fn insert(&self, client: &Client)
            -> Result<(), OAuthClientStoreError>;
        async fn list(&self, query: &OAuthClientListQuery)
            -> Result<OAuthClientListPage, OAuthClientStoreError>;
        async fn replace(
            &self, client_id: &str, client: &Client, updated_at: DateTime<Utc>
        ) -> Result<bool, OAuthClientStoreError>;
        async fn delete(&self, client_id: &str)
            -> Result<bool, OAuthClientStoreError>;
        async fn update_secret_hash(
            &self, client_id: &str, secret_hash: &str, updated_at: DateTime<Utc>
        ) -> Result<bool, OAuthClientStoreError>;
    }

### 接口边界说明

- count_clients 对应当前 SELECT COUNT(*)；不把 seed 的四次 insert 合并为事务。
- replace 对应当前 update 的完整字段写回，不能擅自改成动态 patch SQL 或乐观锁。
- update_secret_hash 只接收哈希；随机 secret 生成和 hash 算法仍属于 service。
- ClientView 应从 service 模块移至 models::oauth_client（或由 store 模块定义独立的 list item），避免 Store 反向依赖 service 层；它不含 secret hash，避免列表接口扩大敏感字段暴露。
- Store 不负责 HTTP、JWT、授权判断、secret 生成、默认客户端配置定义或审计。
- 不增加批量写、事务句柄、通用查询 builder、跨域 Store 或 Repository Manager。

## 4. SQL 实现迁移边界

SqlOAuthClientStore 只搬迁当前 SQL，不重新设计 SQL：

| 方法 | 当前 SQL 行为必须保留 |
|---|---|
| count_clients | SELECT COUNT(*) FROM token_oauth_clients |
| find_by_id | 现有 CLIENT_COLUMNS 和 client_id 等值条件 |
| insert | 原字段列表、sqlx Json 参数、数据库默认 created_at/updated_at |
| list | status 可选；keyword 包装为 %...%；client_id/name LIKE；ORDER BY created_at DESC；LIMIT/OFFSET；独立 COUNT |
| replace | 当前完整字段 UPDATE；显式 updated_at；按 client_id 更新；返回 affected > 0 |
| delete | 原 DELETE；返回 affected > 0 |
| update_secret_hash | 原 hash + updated_at UPDATE；返回 affected > 0 |

错误映射必须保留原始 sqlx::Error，与 WP-1C-01/02 的 StoreError 方式一致。

### SQL 不变量

1. MySQL 与 PostgreSQL 都使用原生 sqlx::types::Json 参数；MySQL 列为 JSON，PG 列为 JSONB。
2. PG JSONB 类型映射不允许退化成字符串列或额外 CAST 逻辑，除非现有 SQL 已要求。
3. 不修改 MySQL/PG migration。
4. 不给 seed 增加事务；不把 update 变成原子 patch；不增加锁或版本列。
5. updated_at 在两个方言都由当前显式 UPDATE 参数维护；MySQL 的 ON UPDATE 与显式值并存是现状。

## 5. InMemory 结构与语义

建议使用：
- HashMap<String, StoredClient>，key 为 client_id。
- StoredClient 保存 Client 业务字段及 created_at/updated_at 元数据，以支持 list 排序和 ClientView。
- Arc<RwLock<...>> 或单个 Mutex；不引入复杂并发结构。
- 可注入 Clock（复用 token-service 已有 Clock 契约或使用专用测试时钟）；测试不使用 sleep。
- 可选 forced-error 注入，验证 service 的错误映射/传播。

必须模拟：
- client_id 唯一；重复插入返回与 SQL 一致的错误语义，不得静默覆盖。
- count/find/insert/delete 的缺失与存在结果。
- update 的完整字段替换与 unknown=false。
- reset hash 更新 unknown=None/false 的映射。
- seed guard：只要 count 非零就不插入默认客户端。
- list 的 status、普通 keyword 命中 client_id/name、page/size clamp、total 与 items 一致、created_at 降序。

### LIKE 的明确边界

当前 SQL 使用 LIKE '%keyword%'，keyword 没有转义处理，因此输入中的 % 和 _ 保留 SQL wildcard 语义。InMemory 不得用简单 contains 假装完全一致。

建议按 WP-1C-02 的做法实现 O(n×m) 动态规划 matcher，覆盖 % 和 _。同时明确以下非等价边界：
- 反斜杠 escape 行为受 SQL mode/方言影响。
- MySQL collation 可能大小写/重音不敏感；PG LIKE 与 InMemory 比较行为不一定相同。
- 不把 InMemory 字符串匹配结果当作 MySQL/PG collation 正确性证明。

Contract 测试应将纯 ASCII、大小写敏感/不敏感、wildcard 与反斜杠用例分开标注；方言相关用例必须在真实 SQL target 中执行，并使用各自明确预期。

## 6. Service 层接入

建议在 oauth_client_svc.rs 保留当前对外函数签名作为兼容入口：
- 现有 find_by_id(&DbPool, ...) 等入口内部构造 SqlOAuthClientStore 并委托给 store-aware 实现。
- 新增内部/测试可调用的 *_with_store(&dyn OAuthClientStore, ...) 逻辑入口。
- 默认客户端定义、patch 合并、随机 secret 生成/hash、返回类型转换仍在 service 层。
- production routes 不需要更改调用签名；若确需调整，必须证明无 API/行为变化并控制文件范围。

这样可避免将数据库实现与业务逻辑混在同一个 service 函数，同时不改变当前调用方接口。

## 7. 不属于本纵切

- OAuth client 认证中间件或 token 签发路径。
- Service JWT Grant / grant audit。
- TokenStore 的 revoke/refresh/auth-code。
- migration/schema/索引调整。
- 事务、锁、乐观并发、seed 原子化。
- IAM / Notification。
- CI 全局矩阵重构。
