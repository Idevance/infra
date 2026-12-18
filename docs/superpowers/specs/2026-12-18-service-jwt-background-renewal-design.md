# ServiceJwtCache 后台续签正式接入（SJA-02）— 设计

**日期**：2026-12-18
**状态**：Proposed（待独立评审与 Owner 验收；评审通过前不构成合并/发布授权）
**关联**：
- 前置：[`2026-12-17-service-jwt-singleflight-design.md`](2026-12-17-service-jwt-singleflight-design.md)（SJA-01，已合并 `e57c3530`）
- 上游设计源：[`2026-07-07-phase5b-jwt-signature-and-service-jwt-design.md`](2026-07-07-phase5b-jwt-signature-and-service-jwt-design.md) §3.4.3（2026-07-07 草案，其"启动 refresh + refresh loop"意图从未接线）
- 审计依据：`Idevance/dev-ai-om` `result/DEV-TASK-069/SJA02-PHASE-A-AUDIT-2026-12-18.md`（Phase A，基线 `main@e57c3530`，9 项可执行证据 A1–A9）
- 中央 Task：`DEV-TASK-069`（授权 Phases B–C；Owner 决议 OD-1…OD-8 于 2026-12-18 记录在中央任务文件）
- 协议：`IVP-LMMS-TOKEN-001`（Token Service）。本设计不改变 `POST /tokens/service-jwt` 请求/响应/claims/TTL——只改变**何时、以何种频率**调用它
- 范围：`libs/common-jwt/src/service_jwt.rs`、`services/iam-service/src/{main.rs,lib.rs}`、`services/notification-service/src/{main.rs,lib.rs}`；各 crate 内测试

---

## 1. 问题与现状

`spawn_refresh_loop()` 已实现但**零生产调用点、零测试覆盖**（Phase A C-2/C-10）。今天两个持有 `ServiceJwtCache` 的服务（iam-service、notification-service）的续签完全惰性：请求路径上缓存进入过期前 60 秒窗口（`refresh_skew`）即同步 Mint，Token Service 短暂不可用时请求直接失败。

Phase A 可执行证据确立的行为基线（A1–A9）：

| 事实 | 证据 |
|---|---|
| 循环只在窗口内续签、窗口外不 Mint、续签成功即更新缓存 | A2/A3 |
| 首次 Mint 惰性（无预热） | A1 |
| 失败按 tick 节奏重试（~30s），不清缓存、无紧密循环、无退避、不区分瞬时/永久失败 | A6 |
| 窗口内未过期 token 在续签失败时不被返回（`get()` 自行 Mint 并传播错误） | A6 |
| 后台续签与请求路径/手动刷新共享 SJA-01 singleflight（同 key 一次 Mint） | A7 |
| 两个 key 失败互不影响、可恢复 | A8 |
| 显式 `send(true)` 停止循环 | A9 |
| **N-1：drop shutdown sender ⇒ 循环既不退出也不再续签、满速空转**（select 饥饿：`changed()` 永远就绪，`sleep` future 每轮重建即被丢弃） | A4 |
| **N-2：`refresh_skew = 0` ⇒ 零 tick 间隔、无守卫、连续 Mint** | A5 |

静态事实：两个服务各持一个固定 audience key（iam-service → `token-service`，notification-service → `iam-service`）；`jwks_shutdown` watch 通道已存在且生命周期覆盖整个进程；token-service 签发 TTL 固定 3600s（`routes/service_jwt.rs:41`）。

负载影响（审计 §4）：范围内 2 服务 × 1 key ⇒ 后台稳态约 **2 次 Mint/小时** + 对应 audit 行，替代此前窗口内同样会发生的请求路径 Mint；调用量不变，只把时点规整化、失败变为可重试。

## 2. 设计

### 2.1 方案选择

| 候选 | 结论 |
|------|------|
| 重写 ServiceJwtCache / 换新依赖 | 否决：Owner 边界"接入，不重写"；infra 低并发优先原则 |
| 新建服务级 shutdown 通道 | 否决：`jwks_shutdown` 已存在且生命周期覆盖进程；`subscribe()` 即可（OD-2） |
| **订阅现有通道 + 最小库修正（选中）** | 接线 = 每个服务 2 行；库修正仅限 OD-4 三点 + OD-3 单次启动守卫 |

### 2.2 库改动（`libs/common-jwt/src/service_jwt.rs`）

全部改动位于现有循环/构造内，总生产代码增量 ≈ 30 行：

1. **N-1 修复（OD-4a）**：`shutdown.changed()` 返回 `Err`（通道关闭）视为退出信号——循环记录 warn 日志并返回。此前的"空转 + 静默停摆"行为消失。显式 `send(true)` 语义不变。
2. **可观测性（OD-4b）**：`spawn_refresh_loop` 返回 `tokio::task::JoinHandle<()>`，调用方可观测/等待循环退出。**公开 API 变化**：签名新增返回类型。该方法此前无任何生产调用者（C-2），无迁移影响；该变化并入 SJA-01 已激活的 **2.0.0 Major 发布 delta**（本 Task 不发布、不改版本号）。
3. **零 skew 守卫（OD-4c）**：`refresh_skew = 0` 时不再产生零间隔 tick——循环将 interval 下限钳到 1 秒并记录 warn。不改构造行为（不 panic），对"构造了 0 skew 但从不启动循环"的现有消费者零影响。
4. **单次启动守卫（OD-3，对 Phase A 建议的记录在案偏离）**：新增 `loop_started: AtomicBool` 字段，`spawn_refresh_loop` 以 swap 仲裁——第二次调用记录 warn 并返回立即完成的 handle。理由：中央验收场景 T-10 要求"不产生重复续签循环"的硬保证，调用点纪律无法提供；改动 ~5 行，不构成重写。副作用（记录在案）：同一 cache 实例停止后不可再次启动，需新实例——与"服务生命周期一对一"模型一致。
5. **日志（OD-7/OD-8）**：续签成功 `debug!`（含 key）；瞬时失败（Transport/ParseFailed/Internal）`warn!`（含 key 与分类 Display）；`AuthFailed`（bootstrap 被拒，永久类）`error!` 并注明轮换属 SJA-04；循环启动（info，含 interval）与停止（warn）均有日志。

`get()` / `get_for_tenant()` / `refresh()` / singleflight / 缓存语义 **全部不变**（OD-1：窗口内失败时不返回未过期 token 的现状语义保持）。

### 2.3 服务接线

每个服务 lib.rs 新增一个 `pub fn start_service_jwt_refresh_loop(service_jwt: Arc<ServiceJwtCache>, shutdown: &watch::Sender<bool>) -> JoinHandle<()>`（内部 `shutdown.subscribe()` 后启动循环）。main.rs 在 `jwks_shutdown` 取得、`service_jwt` 构造后调用一次，handle 以 `_service_jwt_loop` 持有至进程结束。**sender 生命周期关键约束**：`jwks_shutdown` 由 main/shutdown-closure 持有至进程结束，不会中途 drop——库级 N-1 修复是纵深防御，不是日常路径。

- iam-service：`shutdown` future 收到信号时 `jwks_shutdown.send(true)` 同时停止 JWKS 与 service-JWT 两个循环；`main.rs:116-117` 注释与实际时序（信号即停后台刷新 → axum drain → consul 注销）不符，**修正注释**（OD-2，代码时序不变）。
- notification-service：现有 shutdown task 内 `send(true)` → `process::exit(0)`；循环随通道信号停止（进程退出兜底）。在 flight 中最多 5 秒的 Mint 被 `exit(0)` 放弃——无害（audit R-2），设计明示。

### 2.4 不做的事（Non-goals）

- 不改 `POST /tokens/service-jwt` 契约/claims/grants/TTL；不动 token-service、JWKSCache、其他服务。
- 不做启动预热（OD-5）、不做 401 恢复（SJA-03）、不做 bootstrap 轮换（SJA-04）、不做 provider 抽象（SJA-05）、HTTP client 集成（SJA-06）、服务迁移（SJA-07）、per-tenant key 淘汰（SJA-07）。
- 不发布 crate、不改版本号（2.0.0 门槛沿用 SJA-01 §4.1，随发布列车统一处理）。

## 3. 测试计划（对应中央验收 T-1…T-10）

库内 `#[cfg(test)] mod refresh_loop_tests`（`cargo test --workspace --lib` 自动进 CI，无需改 `scripts/test-logic.js` 白名单；复用 Phase A 装置模式：raw-TCP origin + Mint 计数 + 可切换成功/失败模式 + 100ms tick）：

| 测试 | 验收场景 |
|---|---|
| `loop_renews_within_window_and_updates_cache` | T-2 / T-4 |
| `loop_does_not_mint_outside_window` | T-3 |
| `loop_first_mint_stays_lazy` | O-9 回归 |
| `loop_survives_failing_origin_then_recovers` | T-5（含恢复后缓存更新） |
| `loop_and_requests_share_one_flight` | T-8 |
| `loop_stops_on_explicit_shutdown` | T-9 |
| `loop_exits_when_shutdown_sender_dropped` | **N-1 修复证明**（等待 JoinHandle 完成，超时即失败） |
| `duplicate_loop_start_is_ignored` | **T-10**（第二次 spawn 的 handle 立即完成；Mint 保持单循环节奏） |
| `two_keys_fail_independently` | T-6 |
| `zero_skew_uses_minimum_interval` | O-3 守卫（窗口内 Mint 次数有界） |
| `tenant_keys_renew_independently` | T-7（双 tid 独立续签，params 保真） |

服务级 T-1（各服务 lib 内 `#[cfg(test)]` 单测，不经 `main()` 也能证明接线函数行为）：

| 测试 | 验收场景 |
|---|---|
| `iam_service` / `notification_service`：`start_service_jwt_refresh_loop_starts_and_stops_the_loop` | T-1（main 实际调用的同一代码路径：循环真实运行、`send(true)` 后 JoinHandle 在超时内完成） |

验证命令：`cargo fmt --check --all`、`cargo test -p digua_common_jwt`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo test -p iam_service --lib`、`cargo test -p notification_service --lib`、`cargo check -p iam_service -p notification_service`。并发测试不使用任意 sleep 猜测等待（SJA-01 §4.2 教训），断言留裕量并在本地多轮稳定后提交。

## 4. 兼容性

- 公开 API：`spawn_refresh_loop` 返回类型新增（无既有调用者）；`ServiceJwtConfig`、`ServiceJwtError`、其余方法不变。
- 行为变化仅两处：通道关闭时循环退出（原为空转）、重复启动被忽略（原为产生第二个循环）。两者此前均无生产调用者。
- `IVP-LMMS-TOKEN-001` 无变化。
