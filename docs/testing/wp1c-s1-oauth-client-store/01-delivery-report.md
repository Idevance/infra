# WP-1C-S1 OAuthClientStore 交付报告

**日期：** 2026-12-02
**分支：** `feat/wp1c-s1-oauth-client-store`（自 github/main `bd5722f8`）
**Spec：** `docs/superpowers/specs/2026-12-02-wp1c-s1-oauth-client-store-design.md`
**范围：** token-service `token_oauth_clients` 单表 CRUD 抽取为 `OAuthClientStore`（SQL + InMemory 双实现）；旧 DB 用例迁 L2

## 1. 交付物

| 类别 | 文件 | 说明 |
|---|---|---|
| Store 契约 | `src/store/mod.rs` | `OAuthClientStore` trait + `OAuthClientStoreError{Database,Backend}` + `into_sqlx_error()`；`ClientPatch`/`ClientView`（含 `From<ClientRow>`）移入 |
| SQL 实现 | `src/store/oauth_client.rs`（新增） | `SqlOAuthClientStore`；SQL 逐字迁自 `oauth_client_svc.rs`（CLIENT_COLUMNS/INSERT/UPDATE 显式 updated_at/DELETE/QueryBuilder list） |
| InMemory | `src/store/in_memory.rs`（扩展） | `InMemoryOAuthClientStore`（Mutex<HashMap>、无 Clock、重复 id=Err、LIKE DP 匹配器复制自 file-service） |
| Service 双入口 | `src/service/oauth_client_svc.rs` | `*_with_store` 泛型（seed/update/reset + find/list/delete 薄转发）；legacy `&DbPool` 签名委托 + `into_sqlx_error`；`ClientPatch`/`ClientView` re-export；patch 合并逻辑留 service |
| Contract 测试 | `tests/oauth_client_store_contract_test.rs`（新增，test-kit） | 两臂（InMemory + MySQL 1 库 1 迁移）；10 步契约 + 并发同 id 单赢家 |
| InMemory 测试 | `tests/oauth_client_store_inmemory_test.rs`（新增，test-kit） | 15 例零 DB：旧 11 DB 用例等价断言（经 service 层）+ forced-error + 重复 id + 2 纯函数 |
| 旧测试收口 | `tests/oauth_client_test.rs` | 删 11 个 DB 用例，保留 2 个纯函数测试 |
| Cargo.toml | `[[test]]` ×2 + `required-features=["test-kit"]` | 与 WP-1C-01/02 范式一致 |

生产入口零改动：`routes/admin.rs` / `routes/api_key.rs` / `routes/access.rs` / `routes/refresh.rs` / `main.rs` 经 svc re-export 与 legacy 委托保持原引用不变。

## 2. 旧 DB 用例逐条映射表（11 迁 L2 + 2 保留）

| 旧用例（oauth_client_test.rs） | 裁决 | 新位置 |
|---|---|---|
| `seed_then_find_by_id` | 迁 | inmemory `seed_then_find_by_id`（service 层 seed 幂等逻辑）；contract 步骤 2/3（两臂 SQL 臂覆盖 seed 依赖的 count/insert/find） |
| `seed_is_idempotent` | 迁 | inmemory `seed_is_idempotent`；contract 步骤 3（count） |
| `find_unknown_returns_none` | 迁 | inmemory `find_unknown_returns_none`；contract 步骤 1 |
| `insert_new_client` | 迁 | inmemory `insert_new_client`；contract 步骤 2（insert→find 往返含 JSON 列字段） |
| `list_with_pagination_and_keyword` | 迁 | inmemory `list_with_pagination_and_keyword`（含 name 命中扩展断言）；contract 步骤 5-7（keyword/status/分页，两臂） |
| `update_patches_only_provided_fields` | 迁 | inmemory `update_patches_only_provided_fields`（patch 合并留 service 层覆盖）；contract 步骤 8 |
| `update_unknown_returns_false` | 迁 | inmemory `update_unknown_returns_false`；contract 步骤 8 |
| `delete_removes_client` | 迁 | inmemory `delete_removes_client`；contract 步骤 10（删除终态 + 幂等） |
| `reset_secret_returns_new_plain_and_changes_hash` | 迁 | inmemory `reset_secret_returns_new_plain_and_changes_hash`（40 字符 secret + hash 变化，service 层逻辑）；contract 步骤 9 |
| `reset_secret_unknown_returns_none` | 迁 | inmemory `reset_secret_unknown_returns_none`；contract 步骤 9 |
| `insert_client_with_user_id_and_expiry` | 迁 | inmemory `insert_client_with_user_id_and_expiry`；contract 步骤 2（user_id/expires_at 往返） |
| `generate_client_secret_has_correct_length` | **保留原位** | 纯函数，无 DB |
| `generate_client_id_slugifies_and_appends_suffix` | **保留原位** | 纯函数，无 DB |

**保留边界（未迁移、零改动）**：
- `pg_roundtrip_test.rs` oauth 用例 — PG JSONB/ON UPDATE 方言保真（spec §3）。
- `api_key_auth_test` / `api_key_test` / access / refresh 相关 HTTP+鉴权+DB 组合用例 — 不等价于 Store 层，保留真库。
- 白名单（survey 04 §5）零触碰：grant/bootstrap 全族、V008 等事务/迁移恢复用例全部原样。

## 3. 方言非等价项处置（contract 排除 + 文档化）

| 项 | 处置 |
|---|---|
| MySQL `*_ai_ci` LIKE/比较大小写不敏感 | contract 排除大写 keyword；inmemory/contract 只用小写 |
| LIKE `\` 默认转义符 | InMemory DP 当字面量；头注释声明缺口，不测 |
| keyword `%`/`_` 通配注入 | 双方言与 DP 一致按通配符处理（一致项，未专项断言） |
| `affected` 语义（MySQL 值未变 affected=0，含同秒 updated_at 未变 → update 返回 false；PG/InMemory 行存在即 true） | 生产行为不修正；contract 排除「同值重复 update」场景；`update_fields`/`update_secret_hash` 的 InMemory 实现选 PG 语义（行存在→true），头注释记录 MySQL 差异 |
| JSON/JSONB 绑定、`ON UPDATE CURRENT_TIMESTAMP` 残余风险 | 不进 InMemory/contract；PG 臂 `pg_roundtrip_test` 保真 + 迁移静态断言已有 |

## 4. 复测结果（同口径：默认臂逐 target pass2，测试体 harness 时间）

| target | 用例 | 建库/遍 | 基线 pass2（2026-12-02 调查） | 切片后 pass2 |
|---|---:|---:|---:|---:|
| `oauth_client_test` | 13 → 2 | 13 → **0** | 9,997 ms（WP-0: 8,850） | **0.0 s**（纯函数） |
| `oauth_client_store_inmemory_test`（新增） | 15 | **0** | — | **0.50 s** |
| `oauth_client_store_contract_test`（新增） | 2 | **1**（1 库 1 迁移） | — | **1.87 s**（干净环境净复测；切片当日初测 6.81s 含共享实例清理后台负载） |
| **小计** | 13 → 19 | 13 → **1** | ~10.0 s | **~2.4 s**（净环境：0.00 + 0.47 + 1.87） |

- 建库次数：oauth_client 域每遍 13 次 → 1 次（contract MySQL 臂）。
- 默认臂其余 target 与全量 `cargo test -p token_service`（15 targets）切片后全绿，无回归。
- test-kit 双 target 编译增量 ~50s（一次性，与 WP-1C-01 同量级）。
- 注：切片实施当日共享实例正在执行残留库清理（~2000 次 DROP 后台运行），contract 初测 6.81s 受其负载污染；上表「切片后」以清理完成后的净环境复测为准。

## 5. 门禁（全过）

`cargo fmt --all`；`cargo clippy -p token_service --all-targets --features test-kit -- -D warnings`；`cargo check -p token_service --features postgres --tests`；`check-service-standard.js`；`check-spec.js`；`contracts-gen.js --check`；`check-db-naming.js`；`dump-openapi-specs.js && git diff --exit-code -- 'services/*/openapi.yaml'`（Store 抽取不改路由，无漂移）。

## 6. 遗留风险

1. MySQL `affected=0` 分歧在真库快速重复 update（同秒）时 update 返回 false → 路由 404。生产行为保持原样未修正（红线）；后续如需修正属业务变更，应单独立项。
2. `seed_default_clients` 保持无事务（count→循环 insert）；并发双实例首启理论可触发 insert 冲突报错——原实现即如此，未改变。
3. contract MySQL 臂 6.7s 中 ~6s 为建库+全迁移（token 迁移含 argon2 rust_step）；全仓多个 contract target 建后此成本不可再摊薄（每方言 1 库已是最小）。

## 7. 第二轮（同日）：HTTP 层切内存 store

用户裁决：HTTP 测试不必模拟到真落库——HTTP → handler → service 走注入的内存 store，store 单独由 contract 验证。首版把 store 做成 service 内联 `SqlXxx::new(pool)`，HTTP 层拿不到内存 store，本轮补注入点。

### 7.1 交付物
| 类别 | 文件 | 说明 |
|---|---|---|
| 可注入状态 | `src/lib.rs` | `TokenServerState` 新增 `token_store` / `oauth_client_store`（`Arc<dyn …Store>`） |
| 生产装配 | `src/main.rs` | 填 `SqlTokenStore` / `SqlOAuthClientStore` |
| handler | `routes/{access,refresh,revoke,api_key,admin}.rs` | 14 处调用改走 state 的 store（`*_with_store`）；错误映射不变（原本即固定 HTTP 响应） |
| svc | `service/oauth_client_svc.rs` | 补 `insert_with_store`（与其余入口对称） |
| Fixture | `tests/common/mod.rs` | `build_state_with_stores` / `build_state_inmemory` / `inert_pool`（绊线池） |
| HTTP 测试 | `api_key_test` / `api_key_auth_test` / `client_credentials_test` | 15 例：14 例零 DB，1 例真库冒烟 |

### 7.2 用例映射
| target | 用例 | 现在怎么跑 |
|---|---:|---|
| `api_key_test` | 3 | 内存 store |
| `api_key_auth_test` | 5 | 内存 store（3 例 401 拒绝 + 2 例成功路径） |
| `client_credentials_test` | 6 | 内存 store；seed 经 `state.oauth_client_store`，auth code 经 `save_with_store` |
| `client_credentials_test` | 1（`client_credentials_issues_token_for_bound_user`） | **保留真库**：经默认 SQL 装配走 `/tokens/access`（token 最核心端点） |

### 7.3 突变验证
| 故意弄坏 | 实测 |
|---|---|
| service 不再校验 client secret | `client_credentials_rejects_wrong_secret` 红 |
| 内存 store 插入时丢弃 user_id / expires_at | api_key_test 2/3 红、client_credentials_test 2/7 红 |
| handler 丢掉 `keyword` 过滤 | 补强前 **0/3 红（既有断言缺口）**；补强后 1/3 红 |

第三行是既有缺口，与本次切换无关：`create_api_key_with_user_and_expiry` 只建了一个名为 `mcp` 的 key，再用 `find(name == "mcp")` 断言——丢掉过滤返回全部（也只有这一条），仍然通过。已补强：再建一个名字不匹配的 key 并断言 `total == 1`。

### 7.4 复测（同口径 pass2，harness 时间）
| target | 用例 | 建库/遍 | 基线 pass2 | 切换后 pass2 |
|---|---:|---:|---:|---:|
| `api_key_test` | 3 | 3 → **0** | 4,001 ms | **430 ms** |
| `api_key_auth_test` | 5 | 5 → **0** | 7,238 ms | **260 ms** |
| `client_credentials_test` | 7 | 7 → **1** | 7,456 ms | **~2,900 ms** |
| 小计 | 15 | 15 → **1** | **18.7 s** | **~3.6 s** |

基线取自调查 retest（`artifacts-ref/execution-retest-20261202.csv` pass2）。

### 7.5 对既有约定的修改（需评审知悉）
内存实现进默认编译（同 S2 §5）：CI 从未带 `--features test-kit`，WP-1C-01 的 `token_store_contract_test` 与本轮 contract/inmemory 此前在 CI 上均未运行。

### 7.6 遗留
`auth_code_test` / `refresh_marker_test` / `revoke_test` / `refresh_tenant_binding_test` 等同样只依赖这两个 store，注入点已具备，可按同法切换（未做）。
