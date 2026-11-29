# 测试构建给 num-bigint-dig 单独开优化

> 日期：2026-11-29
> 关联：`docs/superpowers/specs/dialect-matrix.md`、PR #28 `feat/bootstrap-backend`
> 范围：根 `Cargo.toml`（构建配置，无业务代码改动）
> 风险：低（只改一个依赖 crate 在 dev/test 构建下的优化级别；release 构建一直是 opt-level 3，走的是已被发布流程验证过的编译路径）

---

## 1. 现状

### 1.1 现象

- `test-services-postgres` 是 PR CI 的关键路径，本分支近 8 次运行在 8m41s ~ 11m31s 之间。
- 其中 token_service 的 lib 单测（94 个用例）在同一个 job 的连续两次运行里分别占 64s 和 107s。
- 本机 debug 构建逐用例计时：`keystore::tests` 39 个用例单线程合计 102.8s，最慢的单个 9.0s。

### 1.2 根因

- 根 `Cargo.toml` 没有任何 `[profile.*]` 段，dev / test 构建是 opt-level 0。
- `RS256KeyPair::generate(2048)` 的调用链是 jwt-simple（根 `Cargo.toml` 开启了 `pure-rust`）→ superboring → rsa → num-bigint-dig，全部是纯 Rust，没有任何 C 代码参与。
- keystore 每次首启（`KeyStore::init`）和每次 `rotate` 各生成一次 RSA-2048，测试自己的 `fresh_pair()` 也是；39 个用例合计约 50 次。
- 实测单次生成 0.9 ~ 3.1s（8 次样本，均值 2.1s），约 50 次 × 2.1s ≈ 观察到的 100s。
- 排除项：
  - 39 个用例里没有一处 `sleep`。
  - 文件锁无争用时立即获取；唯一有显式锁等待的用例（`lock_contention_fails_fast_and_recovers`）上限是 150ms，其余 6 秒是两次密钥生成。慢与 keystore 的并发设计无关。
  - 与 ring 无关：依赖树里 ring 只被 jsonwebtoken 和 rustls 使用，jwt-simple 不依赖 ring。
- CI 上 64s ↔ 107s 的波动来自 RSA 素数搜索本身耗时的随机性，加上 2 核 runner 的争用。
- `rsa` crate 的 README 对同一现象给出了同一建议（给 `num-bigint-dig` 开优化）。

### 1.3 影响

只影响开发和测试构建的耗时，没有正确性问题。release 构建始终是 opt-level 3。

---

## 2. 设计方案

### 2.1 方案选择

同一组 39 个用例，本机 debug 构建，单线程逐个运行：

| 方案 | 合计 | 最慢用例 | 结论 |
|---|---|---|---|
| 基线（无 profile） | 102.8s | 8.99s | — |
| A：仅 `num-bigint-dig` opt-level 3 | 7.5s | 0.60s | **采用** |
| B：A + `rsa` opt-level 3 | 6.6s | 0.52s | 与 A 的差落在重复测量的噪声内（B 两次测得 6.6s / 5.7s），不采用 |

不采用全局 `dev` opt-level 3：会拖慢所有代码的增量编译。A 只影响一个 crate 的产物，其余代码的增量编译速度不变。

### 2.2 改动清单

- 根 `Cargo.toml`：追加 `[profile.dev.package.num-bigint-dig] opt-level = 3` 及说明注释。

### 2.3 生效范围

- test profile 继承 dev 的包覆盖。实测方式：只写 `[profile.dev.…]` 一段，`cargo test` 下密钥生成就已变快，不需要再写 `[profile.test.…]`。
- 影响所有依赖 `num-bigint-dig` 的构建图：rsa → sqlx-mysql、superboring（jwt-simple）、`digua_common_crypto`。这些下游及其使用方在首次构建时重编一次，之后缓存稳定。
- release 及其它 profile 不受影响。

---

## 3. 测试计划

- 逐用例计时（本机）：见 2.1。
- 单次 RSA-2048 生成：936 ~ 3124ms → 38 ~ 181ms。
- 修复后 token_service lib 单测整体 0.70s（94 个用例）；非 keystore 的 55 个用例合计 1.2s，没有其它慢点。
- `cargo test -p token_service`（MySQL）：29 个 target、256 个用例全绿。
- `cargo check --workspace`：通过，manifest 无 profile 相关警告。
- CI 对照（缓存重建后的第一次运行，run 46230728889，GitHub 2 核 runner）：

  | 项 | 修复前两次运行 | 修复后 |
  |---|---|---|
  | token_service lib 单测 target | 64.10s / 106.93s | 7.44s |
  | token_service 整包（编译 + 全部测试 target） | 232s / 209s | 103s |
  | `test-services-postgres` job 总时长 | 9m14s / 9m25s | 7m14s |
  | 6 个包编译合计 | 152s / 192s | 218s |

  编译多出的 26s 是下游重编的一次性成本。job 总时长 7m14s 是本分支近 9 次运行里最快的（此前最快 8m41s）。

---

## 4. 回滚方案

### 4.1 回滚触发条件

任一服务的测试在新 profile 下失败；或 CI 的编译时间在缓存重建后仍持续高于修改前。

### 4.2 回滚步骤

revert 本提交（删除 profile 段）。

### 4.3 回滚耗时与数据损失面

几分钟，一次重编。没有数据面。

### 4.4 不能回滚的情况

无。

---

## 5. 已知限制 / 后续工作

- 推送后的第一次 CI 运行编译会变长（所有服务的测试目标在新的依赖 hash 下重编），缓存重建后恢复。判断效果要看第二次运行，或直接看 lib 单测 target 的耗时。
- PostgreSQL feature 组合没有在本机验证（避免再触发一轮 feature 切换重编），由 CI 的 `test-services-postgres` 覆盖。
- 未处理项：ring（jsonwebtoken、rustls 的 C 代码）和 aws-lc-sys 在 debug 构建下同样未优化，目前没有证据表明它们是瓶颈。
- `test-services-postgres` 6 个包串行的结构性问题不在本 spec 范围内。

---

## 6. 关联 ADR / spec

- `docs/superpowers/specs/dialect-matrix.md`
- 同一分支上相关的 CI 提速：commit `931c2d45`（`service_jwt_grant_admin_test` 两个用例的 `acquire_timeout`）
