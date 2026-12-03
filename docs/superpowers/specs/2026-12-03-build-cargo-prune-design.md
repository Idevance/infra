# build-cargo 集成 target/ 精确剪枝：编译后只保留最后一次产物

日期：2026-12-03

## 问题

host 原生编译（`node scripts/build-cargo.js`）下 `target/` 会随代码改动、profile
切换持续堆积历史哈希产物与增量缓存；`cargo clean` 清空全部增量缓存代价太高。

另经实测，Cargo 1.100.0 已启用新的 `target/<profile>/build/<pkg>/<hash>/`
布局（不再生成旧的 `target/<profile>/.fingerprint/`），`cargo-sweep 0.8.0`
在新布局下扫不到指纹、完全空跑。

## 方案

零第三方依赖，在 `scripts/lib/target-prune.js` 中基于 Cargo 官方稳定输出流
`cargo build --message-format=json-render-diagnostics` 做确定性剪枝：

1. 编译每个 service 时实时透传 `stderr`（进度/警告/错误体验不变），从 `stdout`
   收集本次构建所有 `compiler-artifact`（`filenames` / `executable`）与
   `build-script-executed`（`out_dir`）。
2. 全部目标编译成功后（有失败则跳过，保留现场缓存便于增量修复）：
   - **其他 profile 目录**：删除除当前 profile 外的构建 profile 目录（如
     `debug` ↔ `release` 切换时清理另一套）；不碰 `doc/` 等非构建目录。
   - **新布局 `build/<pkg>/<hash>/`**：按收集的活跃集合 + 顶层产物硬链接
     `(dev, ino)` 反查（非硬链接卷兜底匹配 `fingerprint/`）精确保留本次构建
     的全部编译单元，删除其余旧哈希与空包目录。
   - **旧布局兼容（Cargo < 1.98）**：若存在 `.fingerprint/`，按活跃 16 位
     hex hash 清理 `.fingerprint/`、`deps/`、`build/`。
   - **顶层文件**：清理 `target/<profile>/` 下不在本次产物列表中的旧二进制
     / `.pdb` / `.d` / `.rlib`（豁免 `.cargo-*` 锁文件）。
   - **增量目录 `incremental/`**：只保留本次涉及 crate 且按目标数保留最新
     `<crate>-<hash>`，目录内仅留最新 1 个 `s-*` session。
3. **Fail-safe**：若 JSON 未完整捕获或记录数为 0，直接跳过清理，不误删。

## 改动

- `scripts/lib/host-runner.js`：`run()` 透传 `encoding` 与 `maxBuffer`。
- `scripts/lib/target-prune.js`：JSON 解析 + 双布局精确剪枝实现。
- `scripts/build-cargo.js`：默认启用剪枝，`--no-prune`（兼容 `--no-sweep`）跳过。
