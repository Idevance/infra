# ServiceJwtCache 冷启动 Singleflight — 消除并发重复 Mint

> 日期：2026-12-17
> 关联：SJA-01（service-jwt 审计后续）；范围内仅本项，不含后台续签 / 401 自动恢复 / HTTP Client 重构（SJA-02+）
> 范围：`libs/common-jwt/src/service_jwt.rs`、`libs/common-jwt/tests/service_jwt_test.rs`
> 风险：低（进程内协调，无新依赖，公开 API 与缓存语义不变）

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
- 错误共享：`reqwest::Error` 不可 Clone，等待者无法拿到 Leader 的原始错误变体；
  发布 `Err(格式化消息)`，等待者收到 `ServiceJwtError::Internal(消息)`。Leader 自身返回原始错误。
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
| `libs/common-jwt/src/service_jwt.rs` | 新增 inflight 注册表 + Leader/Waiter 协调；`mint()` 改造为 singleflight 入口；HTTP 细节抽为 `mint_http()`；缓存写入抽为 `cache_put()` | SJA-01 |
| `libs/common-jwt/tests/service_jwt_test.rs` | 新增 6 组 wiremock 并发测试 | 验收要求 |

### 2.5 兼容性

- 公开 API 签名不变（`ServiceJwtConfig` / `ServiceJwtCache` 方法集 / `ServiceJwtError` 枚举）。
- `/tokens/service-jwt` 协议、JWT Claims、Bootstrap 验证、Grant 授权、audience/tenant 隔离不变。
- 行为变化仅一处：同一 Key 并发冷启动时 N 次 POST → 1 次 POST + 共享结果（即修复目标）。

---

## 3. 验证

`cargo fmt --check`、`cargo test -p digua_common_jwt`、
`cargo clippy -p digua_common_jwt --all-targets --all-features -- -D warnings`；
新增测试覆盖：100 并发冷启动（Mint=1）、不同 Audience/Tenant 隔离与并行、失败共享与重试、
等待者/Leader 取消、缓存命中零额外 Mint。
