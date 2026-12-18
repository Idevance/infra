# Service JWT HTTP 401 一次性恢复（SJA-03）— 设计候选

> 日期：2026-12-18  
> 状态：**Proposed / Owner decisions pending**。本文件是文档设计候选，不授权生产代码、测试或配置变更。  
> 源码基线：`Idevance/infra/main@879a267c781fff4a4c4678f64ff36c8047c5b8f1`（SJA-02 已合并）。  
> 中央 Task：`Idevance/dev-ai-om` DEV-TASK-070；中央协议：`IVP-LMMS-IAM-001`、`IVP-LMMS-TOKEN-001`。  
> 前置：SJA-01（singleflight）与 SJA-02（后台续签接入）均已合并。  
> 非目标：SJA-04 Bootstrap 凭证轮换、SJA-05 Provider 抽象、SJA-06 通用 HTTP Client 集成、SJA-07 外部服务迁移。

---

## 1. 目标与边界

当一个已核实的服务间调用因其携带的 service JWT 被下游认证中间件拒绝而返回 **HTTP 401** 时，调用方最多执行一次凭证恢复并重放原请求一次。第二次响应仍为 401 时直接返回，不得循环。

本设计的恢复动作只作用于**本次请求实际使用的 JWT**，不得因旧请求的迟到 401 清除已经更新的新 JWT。并发请求应复用现有 SJA-01 per-key singleflight，不引入第二套并发协调器。

### 必须保持的不变量

1. 每个原始业务请求最多发送两次：首次请求 + 至多一次 401 恢复重放。
2. 只有 HTTP 状态码恰为 401 才触发；403、其他 4xx、5xx、网络错误和超时均不触发该恢复。
3. 第二次请求无论返回何种状态，都不得再次刷新或重放。
4. 只有服务端认证中间件明确先于业务 handler 执行、并且其 401 语义已由源码核实的调用点，才允许启用恢复。
5. 401 不等于业务授权失败；403 绝不能通过换取新 JWT 绕过。
6. 不记录 JWT、Authorization header、bootstrap token 或响应中的敏感凭据材料。
7. 不改变 Token Service / IAM HTTP wire contract、JWT claims、audience grants、TTL、bootstrap 凭据生命周期或部署配置。

## 2. 基线事实（源码已核实）

### 2.1 JWT cache 与 singleflight

- `ServiceJwtCache::get(target)` 命中仍在 refresh-skew 外的缓存时返回缓存 JWT；缓存未命中或进入窗口时通过 `mint()` 取得 token。
- `ServiceJwtCache::refresh(target)` 是无条件强制 Mint；不能直接用于迟到 401 的恢复，否则即使缓存已经被另一个请求更新，也会再次 Mint。
- `mint()` 已有 SJA-01 per-key singleflight：并发同 key Mint 共享一次签发；不同 key 独立。
- SJA-02 的后台续签循环也通过同一 `mint()` 入口；服务内缓存 key 在两个当前接入服务中分别固定为 `iam-service` / `token-service`。
- `ServiceJwtCache` 同时支持 `get_for_tenant`，但 AI-PM 等外部消费者及 per-tenant 生命周期不在本 Task 的服务迁移范围内。

源码：`libs/common-jwt/src/service_jwt.rs`；SJA-01 设计 `docs/superpowers/specs/2026-12-17-service-jwt-singleflight-design.md`；SJA-02 设计 `docs/superpowers/specs/2026-12-18-service-jwt-background-renewal-design.md`。

### 2.2 服务端 401 / 403 来源

- `libs/authz/src/verify_aud.rs` 的 `verify_aud_principal_middleware` 在进入 handler 前提取 Bearer token 并验证签名、audience、expiry。缺失 / 无效 / audience 不符 / 过期均返回 401，响应体为通用 `unauthorized`。
- IAM 内部路由（membership、users、migration-state）在 router 层挂载该 middleware；业务 handler 的 tenant-scope 越权返回 403，业务缺失返回 404，内部错误返回 500。
- Token Service 的 `POST /tokens/user-jwt` 和 `/internal/bootstrap/*` 路由先挂载同一 JWT 验证 middleware，再进入 caller-allowlist middleware / handler。caller allowlist 拒绝为 403；用户 JWT 签发 handler 的业务失败为 500。
- `POST /tokens/service-jwt` 使用 bootstrap token，不使用 service JWT；它不是本 Task 的 401 恢复目标。Bootstrap token 被拒绝属于 SJA-04，不得把它当作本机制的递归恢复入口。
- `ResilientClient` 当前只按既有策略重试幂等方法的 502/503/429 或传输错误，不重试 401；本设计不得改变这一通用策略。

证据文件：`libs/authz/src/verify_aud.rs`、`services/iam-service/src/routes/mod.rs`、`services/token-service/src/main.rs`、`services/token-service/src/lib.rs`、`services/token-service/src/routes/service_jwt.rs`、`services/token-service/src/routes/user_jwt.rs`、`services/iam-service/src/routes/internal_users.rs`。

### 2.3 当前已识别调用点

| 调用方 / 文件 | 下游与操作 | 方法 | 当前认证失败来源 | 候选恢复 |
|---|---|---:|---|---|
| notification-service `iam_client.rs::fetch_membership_bootstrap` | IAM membership bootstrap | GET | IAM JWT middleware → 401 | 是 |
| notification-service `iam_client.rs::fetch_items` | IAM deprecated by-role / by-dept fallback | GET | IAM JWT middleware → 401 | 是；仅保留的 CrossTenant fallback 调用路径 |
| iam-service `service/bootstrap/token_steps.rs::get` | Token Service internal bootstrap readiness | GET | Token JWT middleware → 401 | 是 |
| iam-service `service/bootstrap/token_steps.rs::post` | Token Service internal bootstrap ensure-grants | POST | Token JWT middleware → 401；middleware 在 handler 前 | 候选是；handler 明确为幂等 ensure，稳定键 owner+audience |
| iam-service `service/token_forward.rs::issue_user_jwt` | Token Service user JWT issuance | POST | Token JWT middleware 在 handler 前 → 401；caller allowlist 拒绝为 403 | 候选是；仅 401 可证明 handler 尚未执行，必须重建同一请求体 |

此表是本次直接源码审计识别的当前 `Idevance/infra` 调用面。实施阶段必须在固定 HEAD 再做 repository-wide `ServiceJwtCache` / `get(` / `get_for_tenant(` 检索，并将所有新增调用点分类；若发现未审计的 consumer，不得默认启用。

## 3. 方案比较

| 方案 | 处理 | 评价 |
|---|---|---|
| A. 收到 401 后直接调用 `refresh(target)` 再重放 | 否决 | 无条件 Mint；迟到 401 会使已更新缓存再次 Mint，401 风暴可能造成不必要签发 |
| B. 只调用 `get(target)` 后重放 | 否决 | 当前缓存可能仍是刚被拒绝的 JWT，`get()` 会原样返回，无法恢复 |
| **C. 按被拒绝 JWT 条件失效，再调用 `get()`（推荐）** | **选中** | 仅当缓存仍等于被拒绝 token 时失效；若已有更新 token 则直接复用；后续 Mint 继续使用 SJA-01 singleflight |
| D. 在 `ResilientClient` 内加入全局 401 重试 | 否决（留待 SJA-06） | 通用 HTTP 层不知道 JWT cache、audience、可重放请求体和各端点的认证边界，容易误重放任意 401 |

## 4. 推荐设计

### 4.1 ServiceJwtCache 条件恢复原语

在 `ServiceJwtCache` 增加一个明确表达语义的公开方法（暂名）：

```rust
pub async fn recover_after_unauthorized(
    &self,
    target: &str,
    rejected_token: &str,
) -> Result<String, ServiceJwtError>
```

行为：

1. 计算与 `get(target)` 相同的固定租户 cache key。
2. 获取现有 cache inner 的写锁，原子比较缓存 token：
   - 若缓存 token **仍等于** `rejected_token`，只移除该 key 的 `tokens` 与 `expires_at`；
   - 若缓存 token 已不同，保留新 token；
   - 若缓存没有该 key，不额外清理。
3. 不删除该 key 的 Mint 参数（`params`），以保持 SJA-02 后台续签能力。
4. 释放写锁后调用现有 `get(target)`。冷缓存通过现有 `mint()` / SJA-01 singleflight 恢复；已更新缓存直接返回。
5. 不持有 cache lock 跨网络 await；不新增锁、依赖、队列、后台任务或退避策略。

并发正确性：

- 两个 401 同时到达：第一个比较并失效旧 token；后续调用看到缓存缺失或已更新，再通过现有 singleflight / cache hit 得到同一个新 token。
- 第二个 401 延迟到第一个 Mint 完成之后：缓存 token 已不同于它携带的 rejected token，因此不清除新 token，也不触发第二次 Mint。
- 旧 token 的迟到 401 不得使新 token 回退或被删除。
- 对 per-tenant key 的恢复 API 不在当前设计范围内；本 Task 只覆盖已审计的固定租户服务身份调用点。

方法名、返回行为与是否公开导出属于 Owner 决策。新增方法本身是 additive API；不改变既有公开类型/变体。crate 当前尚有 SJA-01/02 的 2.0.0 Major 发布门槛，本 Task 不发布、不 bump 版本。

### 4.2 调用方一次性重放

对表 §2.3 中每个批准调用点采用同一流程：

1. 从 cache `get(target)` 取得 token T1。
2. 构造原始请求，Authorization 为 `Bearer T1`，发送一次。
3. 若状态不是 401，按现有逻辑处理响应；不触发恢复。
4. 若状态恰为 401，调用 `recover_after_unauthorized(target, T1)` 取得 T2。
5. 用完全相同的 method、URL、query、headers（仅替换 Authorization）、body、timeout 再发送一次。
6. 第二次响应按现有调用方逻辑处理并返回；即使再次 401，也不刷新、不重放、不递归。

POST 的安全论证不是“POST 可重试”，而是：在本次逐项核实的端点上，401 由先于 handler 的 JWT middleware 产生，handler 尚未执行；`ensure-grants` 另有 owner+audience 幂等语义。若实现阶段发现代理、路由或 middleware 顺序发生变化，或存在 handler 执行后仍可能返回 401 的路径，该 POST 调用点必须退出自动重放范围并停止该项实现，交 Owner 决定。

### 4.3 401 与 403 的严格区分

- 只比较 HTTP status == 401；不解析或匹配响应文本 `unauthorized`，避免把不稳定 body 当契约。
- 403 代表已认证身份的授权/allowlist/tenant-scope 拒绝，不刷新 JWT。
- 404、400、409、422、429、5xx 和网络错误维持当前语义；不触发本恢复。
- 首次 401 后 Mint 失败：返回明确的恢复失败（不发送第二个业务请求）；不得吞掉 Mint 错误后重试旧 token。
- 第二次业务请求仍 401：原样返回第二次响应 / 既有错误映射；不再次恢复。

## 5. 预期改动面（待 Owner 确认）

| 文件 | 候选改动 |
|---|---|
| `libs/common-jwt/src/service_jwt.rs` | 条件失效 + `get()` 的恢复原语；不改 singleflight 与后台循环 |
| `services/notification-service/src/iam_client.rs` | 两个 GET 调用点在 401 时重建 Authorization 并最多重放一次 |
| `services/iam-service/src/service/token_forward.rs` | user-jwt POST 在认证中间件 401 时用相同请求参数最多重放一次 |
| `services/iam-service/src/service/bootstrap/token_steps.rs` | readiness GET、幂等 ensure-grants POST 各自最多重放一次 |
| 上述 crate 对应测试文件 | cache 条件失效/并发与各调用路径的状态矩阵测试 |
| `libs/common-jwt/src/lib.rs` | 仅当新方法需要在 crate root re-export 时修改；目前 `ServiceJwtCache` 已公开，方法直接属于该类型 |

不改 `libs/common-http` 通用 401 策略；不改 token-service / IAM 路由、OpenAPI、协议 schema、JWT claims、audience grants、TTL、bootstrap token、JWKSCache 或 SJA-02 renewal loop。

## 6. 验收矩阵（实现阶段必须逐项验证）

| ID | 场景 | 预期 |
|---|---|---|
| C-01 | 缓存仍是被拒绝 JWT | 条件失效，仅该 key 被清除，`get()` Mint 新 JWT |
| C-02 | 旧 JWT 收到迟到 401，但缓存已是新 JWT | 保留新 JWT；不发生额外 Mint |
| C-03 | 两个同 key 401 并发 | 一次恢复 Mint；两个调用均拿到同一新 JWT |
| C-04 | 多个不同 target | 不互相失效、不串 token；保持 per-key 并发 |
| C-05 | 恢复后后台续签 | `params` 未丢失，SJA-02 loop 后续仍可续签 |
| C-06 | 首次响应 200 / 3xx / 4xx（非 401）/ 5xx | 不执行 401 恢复；既有行为不变 |
| C-07 | 首次 403 | Mint 次数不增加；请求只发送一次 |
| C-08 | 首次 401、恢复 Mint 失败 | 不重放业务请求；明确返回恢复错误 |
| C-09 | 首次 401、第二次 401 | 恰好两次业务请求、一次恢复；无第三次请求或 Mint |
| C-10 | notification IAM GET | 401 → 新 token → 200；非 401 不重放 |
| C-11 | IAM token-service user-jwt POST | 认证 middleware 401 → 相同 JSON 请求体重放一次；403 allowlist 不重放 |
| C-12 | IAM bootstrap readiness GET / ensure-grants POST | 401 仅重放一次；ensure-grants 副作用最多一次 |
| C-13 | 迟到 401 与后台续签 / 手动 refresh 交错 | 不清除更新 token；仍共享现有 singleflight |
| C-14 | 日志与错误 | 不包含 token、Authorization 或 bootstrap secret；保留状态码与安全错误分类 |

测试要求：
- 全部使用 mock HTTP origin / service router，不连接真实 Token Service、IAM 或生产环境。
- 并发测试使用确定性 gate / semaphore / barrier，禁止依赖任意 sleep 猜测竞态窗口。
- 对重放请求断言 method、URI、query、body、除 Authorization 外 headers 一致。
- 断言服务端 handler 执行次数，而不仅是客户端 send 次数；尤其覆盖 POST 401 必须发生在 handler 之前。
- 保留 SJA-01 singleflight 测试与 SJA-02 renewal 测试不变并全部通过。

## 7. 风险与停止条件

- **R-1：401 语义是通用认证拒绝。** 错误 audience、JWKS 不一致或错误配置也可能 401；一次新 Mint 未必修复，但重试上限为 1，最终失败仍暴露。
- **R-2：路由 middleware 顺序变化。** 若 401 不再保证发生于 handler 前，相关 POST 自动重放必须暂停。
- **R-3：未知 ServiceJwtCache 消费者。** 本次识别的 infra 固定租户调用点不代表所有外部消费者；AI-PM / Kellnr consumer 不迁移。
- **R-4：恢复 Mint 失败。** 需要明确错误映射，不得重用已被拒绝 token。
- **R-5：cache key 范围。** 本 API 候选只针对固定租户 `get(target)`；不得将其错误套用于 `get_for_tenant`。
- **R-6：HTTP Client 抽象。** 不把 401 处理塞进通用 ResilientClient；通用集成留待 SJA-06。

立即停止并交 Owner 的情况：需要修改 IAM / Token Service 401/403 wire semantics；需要修改 OpenAPI 或中央协议；需要跨 tenant 恢复 API；需要新生产依赖或第二套并发控制；需要变更 bootstrap token / grants / claims / TTL；无法证明某个 POST 的 401 在 handler 前产生；需要修改外部 AI-PM consumer；或与 SJA-04…SJA-07 发生范围耦合。

## 8. Owner decisions required（本设计尚未接受）

| ID | 待决事项 | 推荐候选 |
|---|---|---|
| OD-1 | 是否采用条件失效后 `get()` 的 cache API | 接受 §4.1 |
| OD-2 | 是否只启用 §2.3 五类调用路径 | 接受；实施时 repository-wide 再检索并审查新增项 |
| OD-3 | 是否允许两类 POST 重放 | 仅在当前 middleware-before-handler 证据和 handler-count 测试保持通过时接受；否则 POST 排除 |
| OD-4 | 401 / 403 区分方式 | 仅 exact status 401；403 永不恢复 |
| OD-5 | Mint 失败与第二次 401 的结果 | Mint 失败不重放；第二次 401 原样终止 |
| OD-6 | 并发策略 | 不新增机制；条件失效后复用 SJA-01 singleflight |
| OD-7 | 外部 / per-tenant consumer | 全部排除，留给 SJA-07 |
| OD-8 | 通用 HTTP client 集成 | 不做，留给 SJA-06；本 Task 只在审计过的调用点接线 |

## 9. 授权边界

本设计仅提出候选方案。即使 Owner 接受本设计，也不自动授权生产代码实现。

- 当前已授权：只读源码审计；在 infra 任务分支提交文档设计候选并打开 Draft PR；在 dev-ai-om 建立 DEV-TASK-070 与审计/设计证据记录。
- 当前未授权：任何 Rust 生产代码、测试、Cargo manifest、OpenAPI / schema / protocol 修改；合并 PR；版本 bump、tag、crate 发布；部署、生产或共享环境操作；bootstrap token / secret / grant 变更；SJA-04…SJA-07。
- 后续实施必须由 Owner 对 DEV-TASK-070 Phase C 作单独明确授权，并在接受 OD-1…OD-8 后启动。
