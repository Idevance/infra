# ServiceJwtCache 冷启动 Singleflight — 消除并发重复 Mint

> 日期：2026-12-17
> 修订：2026-12-17 P2 错误分类共享轮 + 最终验收整改轮（确定性并发测试、API 兼容性决策，见 §4）
> 关联：SJA-01（service-jwt 审计后续）；范围内仅本项，不含后台续签 / 401 自动恢复 / HTTP Client 重构（SJA-02+）
> 范围：`libs/common-jwt/src/service_jwt.rs`、`libs/common-jwt/tests/service_jwt_test.rs`
> 风险：低（进程内协调，无新依赖；公开 API 变化仅一处新增枚举变体，见 §4.1）

---

## 1. 现状

### 1.1 具体行为

`ServiceJwtCache::get()` / `get_for_tenant()` 在 `try_get_cached()` 未命中（冷启动或临近过期）后，
直接调用 `mint()` 并发 POST `/tokens/service-jwt`，调用之间没有任何协调：

```rust
pub async fn get(&self, target: &str) -> Result<String, ServiceJwtError> {
    let key = self.tenant_key(target, self.config.caller_tenant, false);
    if let Some(tok) = self.try_get_cached(&key).await { return Ok(tok); }
    self.mint(&key, target, self.config.caller_tenant, false).await   // 并发请求各自 POST
}
```

服务启动瞬间（iam-service 的 `token_forward` / bootstrap、notification-service 的 `IamMemberClient`
都在请求路径上调用）N 个并发请求会对同一 Cache Key 发起 N 次签发请求。

### 1.2 根因

缓存未命中路径是"检查-然后-签发"（check-then-act），没有任何 per-key 飞行中（in-flight）协调。

### 1.3 影响

同一服务身份 + 相同 (aud, tid, ct) 的重复签发请求：浪费 token-service 资源、放大审计日志、
冷启动高峰产生多余的 RS256 签名与 token 轮换。

---

## 2. 设计

### 2.1 方案选择

| 候选 | 结论 |
|------|------|
| 全局 `tokio::sync::Mutex` 包住 mint | 否决：串行化所有 Key，网络请求期间持全局锁 |
| 第三方 singleflight / dashmap | 否决：不必要依赖；tokio `sync` 能力足够 |
| **per-key 飞行中注册表 + `watch` 共享结果（选中）** | 仅在注册/注销时持有同步 `Mutex`（微秒级、不跨 `await`），等待者用 `watch` 频道共享结果；与仓库"低并发优先、实现简单"原则一致，且为 SJA-01 要求的最小机制 |

### 2.2 机制

- `ServiceJwtCache` 新增 `inflight: std::sync::Mutex<HashMap<String, FlightHandle>>`：
  Cache Key → 当前飞行中签发。**只在 map 查找/插入/删除的同步代码段持锁，绝不跨 `.await`、
  绝不在 HTTP 请求期间持有**——不串行化网络流量，不同 Key 天然并行。
- 首个到达者成为 Leader：插入注册项，执行 `mint_http()`（原 HTTP+解析逻辑抽出，无缓存写入），
  成功后先写缓存再发布结果；等待者通过 `watch::Receiver<Option<Arc<Result<String, String>>>>`
  获得同一份结果（成功共享同一 JWT 字符串）。
- Leader 持有 `InflightLeader` guard：**`Drop` 时移除注册项**——无论正常完成、future 被取消
  还是 panic 展开，Key 都不会永久残留；下一个请求自动成为新 Leader（Mint 失败后可重试）。
- 等待者取消：只是丢弃自己的 receiver clone，不影响 Leader 与其他等待者。
- Leader 在发布前被取消：`watch` 关闭，等待者 `changed()` 立即返回错误
  （`Internal("... cancelled ...")`），不永久等待。
- 错误共享（P2 修订）：`reqwest::Error` 不可 Clone，等待者无法拿到 Leader 的原始错误变体。
  Leader 把自身错误分类为内部可 Clone 的 `MintFailure`（Transport / ParseFailed / AuthFailed /
  Internal，携带原始诊断消息）并发布；等待者重建**同一分类**的错误——Transport 类重建为新增的
  `ServiceJwtError::TokenServiceUnavailableMessage(原始消息)`（Display 与 Leader 完全一致），
  其余变体精确还原。Leader 自身返回原始错误；等待者不再降级为 `Internal`。
- `refresh()` 语义保持"强制走真实签发"：若同 Key 已有飞行中 mint 则加入（结果同样是刚签发的
  token，且仍会覆盖缓存），否则作为 Leader 发起新 POST。永不返回过期缓存。
- `prime_cache()` / `sign_local()` / `spawn_refresh_loop()` / 缓存字段（`tokens` / `expires_at` /
  `params`）与刷新判据（`refresh_skew`）不变。

### 2.3 生命周期

```
get(key) ──► fast path try_get_cached 命中 ──► 返回缓存 token
   │ miss
   ▼
inflight.lock()（同步、微秒级）
   ├─ 已有 entry ──► clone watch rx ──► borrow_and_update / changed().await ──► 共享结果
   └─ 无 entry ──► 插入 (tx, rx)，成为 Leader
                       │
                       ▼
              mint_http()（无锁执行 HTTP POST）
                       │
              成功: cache_put() 先写缓存
                       ▼
              tx.send(Some(结果)) 发布 ──► guard Drop ──► 从 map 移除 entry
```

取消安全：Leader future 被 drop（含 panic）→ guard `Drop` 同步移除 entry 并关闭 tx →
等待者立即得到错误；无死锁、无永久残留、无有界对象外溢（entry 仅存在于飞行期间）。

### 2.4 改动清单

| 文件 | 改动 | 原因 |
|------|------|------|
| `libs/common-jwt/src/service_jwt.rs` | 新增 inflight 注册表 + Leader/Waiter 协调；`mint()` 改造为 singleflight 入口；HTTP 细节抽为 `mint_http()`；缓存写入抽为 `cache_put()`；P2：`MintFailure` 分类共享 + 新增公开变体 `TokenServiceUnavailableMessage` | SJA-01 |
| `libs/common-jwt/src/service_jwt.rs`（`#[cfg(test)]` 部分） | 最终验收轮：`ServiceJwtCache::flight_registered` / `FlightHandle::waiter_joined` 两个测试专用信号量（生产构建完全剔除）+ crate 内确定性失败/取消测试套件 + 测试专用 `GatedTokenServer` | 最终验收条件 2（见 §4.2） |
| `libs/common-jwt/tests/service_jwt_test.rs` | 新增 6 组 wiremock 并发测试；最终验收轮后失败路径测试迁入 crate（见 §4.2），保留成功路径测试 | 验收要求 |

### 2.5 兼容性

- `ServiceJwtConfig` / `ServiceJwtCache` 方法集 / 缓存语义不变；`ServiceJwtError` **新增一个公开变体**
  `TokenServiceUnavailableMessage(String)`（P2 错误分类共享所需，兼容性决策与依据见 §4.1）。
- `/tokens/service-jwt` 协议、JWT Claims、Bootstrap 验证、Grant 授权、audience/tenant 隔离不变。
- 行为变化两处：同一 Key 并发冷启动时 N 次 POST → 1 次 POST + 共享结果（即修复目标）；
  Waiter 失败分类由降级 `Internal` 改为与 Leader 同分类（P2 修复目标）。

---

## 3. 验证

`cargo fmt --check`（全 workspace）、`cargo test -p digua_common_jwt`、
`cargo clippy -p digua_common_jwt --all-targets --all-features -- -D warnings`、
`cargo check -p iam_service`；
测试覆盖：100 并发冷启动（Mint=1）、不同 Audience/Tenant 隔离与并行、失败共享与重试
（确定性同步，见 §4.2）、四种失败场景的分类共享（AuthFailed / ParseFailed / Transport /
Leader 取消）、等待者取消、缓存命中零额外 Mint。并发失败测试连续 20 轮全部通过。

---

## 4. 最终验收整改（2026-12-17 独立复审两条件）

### 4.1 条件一：`TokenServiceUnavailableMessage` 公开 API 兼容性

**决策：保留新增公开变体，但明确将其视为 SemVer Major breaking change；不把它描述为 1.x minor 兼容变更。**

事实依据与影响：

1. **发布状态**：`digua_common_jwt` 在发布清单内（`packages/cli/lib/sdk-publish.js` 的
   `LIBS_ORDER`），v1.8.1 起发布目标为内部 registry kellnr，公开 train 走 crates.io
   （public-release.yml）。它是公开发布 crate，外部 API 面是真实的。局限如实记录：本次
   环境无法连通 kellnr（`192.168.2.12:16444` 超时），无法在线核对已发布版本与完整消费者清单。
2. **已知消费者**：仓库内 `ServiceJwtError` 的 crate 外生产使用为 iam-service
   `token_forward.rs` 的 `#[from]`（非穷举 match）；已知仓库外消费者 ai-pm
   （registry dependency v1.9.0）的两处使用仅做 Display/格式化（`{e}` / `%e`），
   未发现穷举 match。这些检查缩小了已知迁移范围，但不能证明未知消费者不存在。
3. **SemVer 定性**：`ServiceJwtError` 是公开且未标注 `#[non_exhaustive]` 的 enum。
   对这种 enum 增加变体会使下游穷举 `match` 无法编译，属于源码兼容性破坏；
   即使失败在编译期显式暴露，也仍然是 breaking change，不能归类为 1.x minor
   兼容变更。未知 kellnr 消费者的穷举匹配风险仍然存在。
4. **保留变体的技术理由**：`reqwest::Error` 不可 Clone 且没有公开构造器。等待者
   需要可 Clone 的错误表示，才能保留与 Leader 相同的 Transport 分类和诊断信息。
   `TokenServiceUnavailableMessage(String)` 承担这一职责；把 Waiter 降级为
   `Internal` 会重新引入 P2 已修复的分类丢失问题。
5. **替代方案**：本 PR 不给既有 enum 追加 `#[non_exhaustive]`，因为这同样会改变
   外部穷举匹配代码的编译要求，不能消除当前新增变体的必要性，也不能把本次变更变成
   兼容发布。若未来决定采用 `#[non_exhaustive]`，应作为单独审议的 API 迁移处理。
6. **发布门槛**：当前 crate 已发布版本为 1.9.0 的前提下，包含该变体的下一次
   `digua_common_jwt` 发布必须按 **2.0.0（Major）** 版本处理，不得以 1.10.0
   或其他 1.x 版本发布。统一 workspace release train 仍可作为发布载体，但必须
   对该 crate 执行 Major version bump，并在发布 CHANGELOG / migration notes 中
   说明：下游对 `ServiceJwtError` 的穷举 `match` 必须新增该变体分支（或采用
   明确的 wildcard 处理）。本 PR 不修改版本号或 CHANGELOG；这些属于后续发布提交，
   但在该 Major 发布门槛满足前不得发布此 API 变更。

### 4.2 条件二：并发失败测试确定性化（删除 500ms 延迟猜测）

原实现用 Barrier 同时放行调用者，再靠失败响应延迟 500ms 留出 Waiter 加入窗口——这是时序
猜测，不构成注册证明。改为确定性同步，全部机制 `#[cfg(test)]`，生产构建完全剔除
（`cargo check -p iam_service` 以非测试模式编译通过，即证明生产代码零残留）：

1. `ServiceJwtCache::flight_registered: Arc<Semaphore>`（cfg(test) 字段）：Leader 注册
   Flight 时释放 1 个 permit——测试 await 它，代替原 `sleep(100ms)` 等 Leader 注册。
2. `FlightHandle::waiter_joined: Arc<Semaphore>`（cfg(test) 字段）：每个 Waiter 加入该
   Flight 时释放 1 个 permit——测试 `acquire_many(N-1)` 代替原 500ms 窗口，证明全部预期
   Waiter 已注册到**同一个** Flight，之后才允许失败响应到达。
3. wiremock 的 `Respond` trait 是同步的（0.6.5：`fn respond(&self, …) -> ResponseTemplate`），
   无法实现"挂起响应直至测试条件满足"，故新增测试专用 `GatedTokenServer`（crate 内测试
   代码）：接受 Leader 的 POST、读完请求头后挂起不响应，直到测试开闸才写出失败响应；
   后续连接（失败后重试）立即返回成功响应；所有响应带 `Connection: close`，一次 Mint
   恰好一个连接，请求计数即 Mint 计数。
4. Leader 取消测试：在 Waiter 注册证明与 `mint_arrived` 信号（Leader 的 POST 请求头已被
   origin 收到）之后才 `abort()`，删除原 100ms/50ms sleep。此信号同时修正了原实现的一个
   隐藏竞态：若 abort 先于请求字节到达，重试计数断言会失真。
5. 覆盖：AuthFailed（401）、ParseFailed（畸形 200）、Transport（500）、Leader 取消后
   Waiter 收到可恢复 `Internal`；保留 Leader/Waiter 分类断言、Mint 请求计数断言、失败后
   Flight 清理与重新 Mint 成功验证。无任意 sleep；所有等待都是真实同步条件上的 await
   （外加防死锁 timeout，使潜在回归表现为测试失败而非挂起）。
