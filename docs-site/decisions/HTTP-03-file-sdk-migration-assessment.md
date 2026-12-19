# HTTP-03 Phase 1: File SDK HTTP Transport Migration Assessment

- **Status**: Proposed（评估文档，未授权实施）
- **Phase**: HTTP-03 第一阶段（只做分析、设计与风险识别；不含任何实现代码）
- **Date**: 2026-12-19
- **Scope of evidence**: `main@efb2935885b20095201b4fc6bf40a7d2d12961f9`（HTTP-02 已合并）
- **Audited consumer**: `sdk/rust/file-service-sdk`（Cargo package `digua_file_sdk`, version 1.9.0）
- **Target transport**: `sdk/rust/digua-http-client`（`digua_http_client`, version 1.10.0, HTTP-01 v0.3 契约）
- **Related**: [ADR-009](ADR-009-rust-sdk-http-transport-standard.md) · [HTTP-01 v0.3](HTTP-01-rust-shared-http-transport-api-design.md) · [HTTP-01 Owner Acceptance](HTTP-01-OWNER-ACCEPTANCE-2026-12-18.md)

## 1. 执行摘要

`digua_file_sdk` 的 6 个生产 HTTP 调用点中，4 个（presign/list/info/delete）已经走共享 `KudiWebClient`；仅 2 个（`upload_file`、`download_file`）通过一个私有的 `bytes_http: reqwest::Client`（`client.rs:19,34-39`）绕过共享传输。这两个调用点与 HTTP-02 已交付的 `post_multipart` / `get_bytes` 能力**逐项对得上**：上传为「1 个文本字段 + 1 个带 filename 的字节 part」（无重复名、无 per-part MIME、owned bytes），下载为「全量缓冲 `Vec<u8>` + Content-Disposition 解析」。

**结论：迁移可行，且不需要任何共享 Transport 扩展**——唯一的结构性适配点是超时配置：`bytes_http` 当前 60s 总超时 vs 共享客户端默认 15s（`options.rs:34`），而 HTTP-01 v0.3 §4.1 明确排除请求级超时覆盖，因此迁移必须把 `FileClient` 的 client 级 `read_timeout` 显式配置为 60s（JSON 路径由 15s 放宽到 60s，方向为放宽，风险低）。无「当前 API 不支持」项，无停止条件触发。建议进入 HTTP-03 第二阶段（实施迁移），`download_file` 用 `get_bytes` 保持行为零变化，流式下载作为可选增量 API 另行小步提交。

## 2. File SDK 现状与 HTTP 调用清单

### 2.1 源码清单（全部已逐行阅读）

| 文件 | 行数 | 内容 |
|---|---|---|
| `src/client.rs` | 287 | `FileClient`：6 个公开方法 + 私有 `bytes_http` + 错误/解析辅助 |
| `src/lib.rs` | 16 | 模块声明、re-export（`FileClient`、model 类型、`SdkError`） |
| `src/model.rs` | 139 | 请求/响应模型、`ListFilesQuery::to_query_string`、`DownloadedFile` |
| `tests/client_test.rs` | 689 | 18 个测试（17 async + 1 sync 自验证） |
| `Cargo.toml` | 28 | feature 轴 + 直接 reqwest 依赖 |
| `README.md` | — | **与实现存在漂移**（见 2.5） |

### 2.2 HTTP 调用点清单（生产代码，全部 6 处）

| # | 方法 | HTTP | 实现 | 传输通道 |
|---|---|---|---|---|
| 1 | `create_presign` | POST JSON `/file/presign` | client.rs:52-66 | 共享 `KudiWebClient.post`（client.rs:59-62） |
| 2 | `list_files` | GET `/file/list?{query}` | client.rs:68-74 | 共享 `KudiWebClient.get`（client.rs:70） |
| 3 | `get_file_info` | GET `/file/{id}/info` | client.rs:76-82 | 共享 `KudiWebClient.get`（client.rs:78） |
| 4 | `delete_file` | DELETE `/file/{id}` | client.rs:85-89 | 共享 `KudiWebClient.delete`（client.rs:87） |
| 5 | `upload_file` | POST multipart `/file/upload` | client.rs:94-119 | **私有 `bytes_http`（direct reqwest）** |
| 6 | `download_file` | GET `/file/{id}`（二进制） | client.rs:123-156 | **私有 `bytes_http`（direct reqwest）** |

测试代码不直接使用 reqwest（仅 wiremock 模拟服务端）。

### 2.3 直接 reqwest 使用清单（待移除项）

| 位置 | 内容 |
|---|---|
| `Cargo.toml:19` | 直接依赖 `reqwest 0.12`（`default-features=false, features=["multipart"]`） |
| `Cargo.toml:12-13` | TLS feature 轴向 reqwest 转发（`tls-rustls`/`tls-native`） |
| `client.rs:19` | 字段 `bytes_http: reqwest::Client`（私有） |
| `client.rs:34-39` | 客户端创建：`no_proxy()` + connect 5s + **timeout 60s**、无 user_agent |
| `client.rs:103-106` | `reqwest::multipart::Part::bytes(data).file_name(...)` + `Form::new().text("metadata", json)` |
| `client.rs:107-114` | 上传发送（`bearer_auth` + `.multipart(form)` + `.send()`） |
| `client.rs:115,167-174` | `split_text_response`（消费 `reqwest::Response`，`resp.text()`） |
| `client.rs:125-131` | 下载发送（`bearer_auth` + `.send()`） |
| `client.rs:134-138` | `resp.bytes().await` 全量缓冲 → `.to_vec()` |
| `client.rs:143-150` | `reqwest::header::{CONTENT_TYPE, CONTENT_DISPOSITION}` 读取 |

### 2.4 公开 API 面

`FileClient::new(base_url, bearer_supplier)`、`base_url()`、`create_presign`、`list_files`、`get_file_info`、`delete_file`、`upload_file(&UploadFileMeta, filename, Vec<u8>) -> FileInfo`、`download_file(id) -> DownloadedFile { bytes: Vec<u8>, content_type: Option<String>, filename: Option<String> }`（model.rs:132-139）。错误类型统一为 `digua_http_client::SdkError`（lib.rs:16 re-export）。**公开面无任何 reqwest 类型暴露**（`bytes_http` 为私有字段）。

### 2.5 文档漂移（迁移时应一并修正）

`README.md` 的 "Methods" 表与 "**Not wrapped**: POST /file/upload … GET /file/{id}" 段落声称上传/下载未包装、应走 presign——但 `client.rs:94-156` 早已实现了 `upload_file`/`download_file`。`lib.rs:3-6` 模块注释同样残留 "underlying reqwest via kudi-http-client" 表述。两者均为文档事实错误，迁移 PR 应同步修正（doc-only 变更）。

## 3. HTTP-02 能力映射矩阵

以 main@`efb29358` 的 `digua_http_client 1.10.0` 实际代码为准（facade：`client.rs:237/250/265/280`；默认 `KudiHttpOptions`：`options.rs:29-38` read_timeout=15s、connect=5s、retry_count=1、retry_non_get=false）。

| File SDK 现有需求 | HTTP-02 对应能力 | 结论 | 说明 |
|---|---|---|---|
| 普通 GET（list/info/delete 用） | `get` | **可直接迁移** | 已在共享通道上，无变化 |
| JSON POST（presign） | `post_json`（facade `post`） | **可直接迁移** | 已在共享通道上，无变化 |
| Form POST | `post_form` | **不适用（N/A）** | File SDK 无 form-urlencoded 调用 |
| JSON PUT | `put_json` | **不适用（N/A）** | File SDK 无 PUT 调用 |
| DELETE | `delete` | **可直接迁移** | 已在共享通道上，无变化 |
| 二进制下载（`download_file`） | `get_bytes` | **可直接迁移** | 返回 `HttpBytesResponse { status, headers: HeaderMap, body: Bytes }`；`DownloadedFile.bytes: Vec<u8>` 保持全量缓冲语义（`Bytes → Vec` 一次拷贝）；headers 覆盖 Content-Type/Content-Disposition 读取（client.rs:143-150 的替换） |
| 二进制下载（未来大文件） | `get_stream` | **可选增强** | HTTP-02 已支持（绝对 deadline 覆盖全流生命周期）；作为新增公开 API（如 `download_file_stream`）属 File SDK 自身 API 增量，不需要扩展共享 Transport |
| 二进制上传（presign PUT 场景） | `post_bytes` | **不适用（N/A）** | File SDK 的上传是 multipart 而非裸字节 PUT；presign 按设计由调用方自选 HTTP 客户端（README/模块注释） |
| Multipart 上传（`upload_file`） | `post_multipart` | **可直接迁移** | 现有 wire 形状 1:1：`metadata` 文本字段（无 filename/CT）+ `file` part（`Part::bytes(data).file_name(...)`，client.rs:103——HTTP-02 `to_reqwest_form` 使用同一 reqwest encoder，`transport.rs:648-650`）；无重复字段名；`UploadFileMeta.content_type` 只进 metadata JSON（model.rs:29-30），从不作为 part MIME → `MultipartPart.content_type = None` 精确对应；`Vec<u8>` owned → `Bytes::from(vec)`；boundary 由 encoder 生成（同现状）；§10.2 校验不拒绝本场景（字段名 `metadata`/`file` 均为合法 token，filename 来自调用方——迁移后新增传输层注入防护，见 §5.B） |
| Header | `http::HeaderMap` + `HttpRequestOptions` | **无需使用** | File SDK 当前不发送任何自定义 header（bearer 由参数传入、CT 由方法默认）；迁移后如需透传（如 trace header），`HttpRequestOptions` 已可用——无阻塞 |
| Bearer | 既有 credential / bearer 机制 | **可直接迁移** | `require_bearer()`（client.rs:158-164）产出 `String` → facade bearer 参数（`Option<&str>`）显式传入；`KudiWebClient` 无 credential 配置 → `resolve_bearer` 纯透传（`client.rs:149-171`），wire 形状 `Authorization: Bearer <t>` 与现 `bearer_auth` 一致 |
| 错误处理 | `KudiHttpError`（`SdkError`） | **可直接迁移** | 状态分类已是共享 `classify_status_error`（client.rs:221-226）；迁移仅改变 `Network` 诊断文本（从含完整 URL 的 reqwest Display 变为脱敏 URL + `without_url`，见 §6.D3） |
| Timeout | Deadline / request timeout | **需要适配** | `bytes_http` 60s（client.rs:37）vs 共享默认 15s（options.rs:34）；HTTP-01 v0.3 §4.1 明确排除请求级超时覆盖 → 唯一路径是 client 级 `read_timeout_ms(60_000)`；副作用：JSON 路径 15s→60s（放宽，见 §6.E2） |
| Retry | HTTP-02 GET 重试策略 | **需要适配确认（良性）** | 下载经 `get_bytes` 将获得 GET 重试（`retry_count=1` 默认，仅 headers 返回前）——新增行为，符合 ADR-009；上传为 POST，`retry_non_get` 默认 false → 无自动重试，与现状一致（client.rs:34-39 的 reqwest 客户端从不重试） |

**结论：无「当前 API 不支持」项，无「需要先扩展 HTTP Transport」项。** HTTP-02 现有能力完全覆盖迁移需求，不触发任务书第十一节停止条件。

## 4. 下载与上传分析

### A. 文件下载（client.rs:123-156）

1. **是否存在大文件下载**：SDK 层面无大小限制，`download_file` 对任意大小全量聚合；服务端 file-service 存储真实文件，大文件场景客观存在（`FileInfo.size: i64`）。
2. **当前缓冲行为**：`resp.bytes().await → .to_vec()`（client.rs:134-138）——**双重全量缓冲**（Bytes → Vec 拷贝），内存中峰值约 2× 文件大小。
3. **是否需要流式 API**：建议作为**可选增量**提供 `download_file_stream`（返回 `HttpStreamResponse`，HTTP-02 已交付能力），语义为流式、deadline 覆盖全流生命周期（v0.3 §6.4）。现有 `download_file` 用 `get_bytes` 保持零语义变化；流式 API 属 File SDK 自身公开 API 增量，不需要改共享 Transport。
4. **中途失败报告**：现状——`resp.bytes()` 读取失败 → `Network("file download: read body: …")`（client.rs:134-138）。迁移后（`get_bytes`）——同一语义（body 读取失败 → `Network`，带脱敏 URL 上下文）；若采用流式 API，则为流 item `Err`（HTTP-02 保证非 EOF、恰好一个错误项后终止）。
5. **文件写入失败与 HTTP 错误区分**：SDK 不落盘（返回内存 bytes），写文件是调用方职责——该风险不存在于 SDK 边界内。
6. **非 2xx 处理**：现状先全量读 body 再 `format_error_body` + `ensure_status`（client.rs:139-142）。迁移后保持「先查 status」次序（v0.3 §6.1）；错误 body 用共享 `collect_error_body(stream, limit)` 或 `get_bytes`（body 已缓冲）后走原 `format_error_body`——**建议 `download_file` 用 `get_bytes` 使错误路径行为完全一致**（error body 全量进入 `details`，hex 预览逻辑不变，测试 `binary_download_non_utf8_error_body_preserves_diagnostics` 原样保持）；流式 API 才引入有界收集（此时记录截断语义）。
7. **公开 API 保留**：`download_file` 签名与语义保持不变。

### B. 文件上传（client.rs:94-119）

1. **Multipart**：是——`metadata`（JSON 文本字段）+ `file`（原始字节 + filename）。
2. **重复 field names**：无（两字段名固定且唯一）。
3. **filename / MIME / 自定义 header**：part 带 filename（`Part::file_name`）；**无 per-part Content-Type**（`UploadFileMeta.content_type` 只写入 metadata JSON，从不调用 `mime_str`）；无自定义 header。
4. **大文件上传需求**：调用方以 `Vec<u8>` 传入 → SDK 边界内已是全量内存；HTTP-01 v0.3 §4.4 明确流式 multipart 上传不在 V1 范围 → **若未来出现流式上传需求，将超出 HTTP-02 V1 能力，需另行提案**（当前无此消费者需求，不构成阻塞）。
5. **owned Bytes 安全性**：`upload_file` 签名即 owned `Vec<u8>` → `Bytes::from(vec)` 无额外拷贝；HTTP-02 V1 multipart 仅接受 owned Bytes（§4.4）——完全匹配。
6. **Streaming upload**：不涉及（见 4）。

### C. 认证（client.rs:11,23-46,158-164）

- **Token 来源**：调用方注入的 `BearerSupplier` 闭包（`Arc<dyn Fn() -> Option<String>>`），每次调用时求值。
- **传递路径**：JSON 路径 `(self.bearer)().as_deref()` 传 facade（None → 不带 Authorization → 服务端 401 → `Auth`）；bytes 路径 `require_bearer()?` 先行（None → `Auth{401}` **在零网络请求前**，测试 `upload_file_without_bearer_is_auth_error` L245-261 已断言 mock 零接触）。
- **HTTP-02 机制复用**：是——facade 的显式 bearer 参数优先于 credential 缓存（HTTP-01 v0.3 §5.2），`KudiWebClient` 不配置 credential → 纯透传，**不触碰** OAuth/Token Cache/Service JWT。
- **独立认证 Client**：无。
- **特殊认证 Header**：无（标准 `Authorization: Bearer`，wire 形状不变）。
- **token refresh / 401 重试**：**不存在**（现状无任何 401 恢复逻辑；迁移亦不加——HTTP-01 v0.3 §13 非目标）。

### D. 错误兼容性

1. **当前错误类型**：`SdkError = KudiHttpError`（lib.rs:16 re-export），无自定义错误 enum。
2. **是否暴露 reqwest::Error**：否——`Network(String)` 只携带格式化文本（client.rs:114,131,137,172）；但文本内嵌 reqwest Display（含完整 URL，可能带 query）。
3. **HTTP Status 保留**：是——全部经 `classify_status_error`（共享单表，client.rs:221-226），变体携带 `status` 字段。
4. **调用方是否依赖消息文本**：公开契约是变体匹配（README 错误表），消息为诊断信息；**迁移后 `Network` 文本将变为脱敏格式**（无 query、无 reqwest 原始 URL）——记录为行为差异（改进）。
5. **映射方案**：零改动——继续用 `classify_status_error`；`ensure_success`/`ensure_status`/`format_error_body`/`parse_disposition_filename`/`percent_decode`/`url_encode_path` 全部原样保留（它们不依赖 reqwest 类型，除 `split_text_response` 一个私有函数删除外）。

### E. Timeout / Retry

1. **当前 timeout**：JSON 路径共享默认 15s；bytes 路径 60s（client.rs:37）。
2. **非幂等请求重试**：现状无任何自动重试（bytes_http 是裸 reqwest；JSON POST 未启用 `retry_non_get`）。
3. **旧重试时间包络**：bytes 路径无重试概念；JSON GET 已有 `retry_count=1`（共享默认，现状即如此）。
4. **迁移后的行为变化**：
   - E1：下载（GET）新增 headers 前重试（`retry_count=1`，与 JSON GET 一致）——良性，符合 ADR-009「HTTP SDK 统一走共享传输」；
   - E2：JSON 路径超时 15s→60s（为保住下载 60s 包络的连带放宽）——放宽方向，无收紧；
   - E3：下载获得**绝对 deadline**语义（覆盖连接+发送+headers+全 body），慢速大文件下载不会在 body 中途被"每 attempt 15s"打断，而是在统一 60s deadline 处单次终止（`Network("request timed out")`）。

### F. TLS / 代理 / 连接配置

1. **TLS feature**：file-sdk feature 轴（Cargo.toml:11-13）转发到 `digua_http_client/tls-rustls|tls-native` **以及** reqwest。迁移后删除直接 reqwest 依赖，feature 轴仅转发 `digua_http_client`——由共享 crate 统一转发到 reqwest（`tls-rustls = reqwest/rustls-tls-webpki-roots`），TLS 后端集不变，且消除双份 feature 转发。
2. **代理**：`bytes_http` 有 `.no_proxy()`（client.rs:35）；共享 transport 同样 `no_proxy()`（`transport.rs:142`）——一致，无回归。
3. **自定义证书**：无（webpki-roots / native-tls 同现状）。
4. **独立 Client 配置**：`bytes_http` 的全部配置 = no_proxy + connect 5s + timeout 60s——共享 Builder 已覆盖（`connect_timeout_ms(5_000)` 为默认值，`read_timeout_ms(60_000)` 需显式设置）。
5. **连接池**：两侧均为 reqwest 默认池——迁移后统一为单客户端单池（现状是双客户端双池，池合并为行为简化）。
6. **User-Agent**：现状 `bytes_http` 未设置（无 UA header）；共享 transport 设 `kudi-http-client/<version>`（`options.rs:38`）——迁移后上传/下载请求将携带 User-Agent，服务端无依赖，记录为微小差异。

## 5. 兼容性分析

**仓库内无 `digua_file_sdk` 下游消费者**（全仓 grep 仅命中 SDK 自身）；外部消费者存在（`model.rs:4-5` 注释提及 pm-api 的 `/v1/file/presign` 转发 handler 等业务仓用法），其依赖面以本节公开 API 契约为准。

1. **Source compatibility 风险：无。** 6 个公开方法签名、`DownloadedFile`/`FileInfo` 等模型、`SdkError` re-export 全部保持不变；不新增破坏性变更。`bytes_http` 为私有字段，删除不影响任何下游。
2. **Behavioral compatibility 风险：低，共 5 项需记录**：① 下载新增 GET 重试（headers 前，`retry_count=1`）；② `Network` 诊断文本变为脱敏格式（变体匹配契约不变）；③ JSON 路径超时 15s→60s（放宽）；④ 上传/下载请求新增 `User-Agent` header；⑤ multipart boundary 值每次随机（现亦随机——无差异，仅列出以免误判）。
3. **Semver 风险：无强制风险。** 纯内部实现替换 + 行为良性差异 → minor bump 即可（实施阶段将 `digua_file_sdk 1.9.0 → 1.10.0` 与 `digua_http_client` 版本约束升至 `"1.10"`——**本评估阶段不动任何版本号**）。若同期追加 `download_file_stream` 新 API，同样落在 minor 内。
4. **兼容包装 API**：不需要。
5. **是否分两次迁移**：不需要——两个 direct-reqwest 调用点可一次性替换（改动面 ≈ 60 行生产代码）；`download_file_stream` 若获批准可作为同 PR 的独立增量 commit 或紧随其后的小 PR。

## 6. 迁移方案（最小改动，供第二阶段实施参考）

原则：复用 `digua-http-client 1.10.0`、不新建 crate、不留双份 Transport、公开 API 不变、不重做认证、不改 HTTP-02 契约、不为单一消费者扩展共享 Transport（本方案无需任何共享层扩展）。

### 迁移前（现状）

```mermaid
flowchart LR
    subgraph FileSDK["digua_file_sdk (FileClient)"]
        JSON["create_presign / list_files / get_file_info / delete_file"] -->|KudiWebClient| SHARED
        UP["upload_file<br/>multipart: metadata + file"] -->|"bytes_http (direct reqwest)<br/>no_proxy, 5s/60s, no UA"| REQ1["reqwest::Client #2"]
        DL["download_file<br/>bytes() -> Vec<u8>"] -->|"bytes_http (direct reqwest)"| REQ1
    end
    SHARED["digua_http_client 1.9.0→1.10.0<br/>ReqwestTransport #1<br/>no_proxy, 5s/15s, retry GET=1"] --> REQ2["reqwest::Client #1"]
    REQ1 --> SVC["file-service"]
    REQ2 --> SVC
```

两份 reqwest Client、两套超时（15s/60s）、两套 feature 转发、错误文本两套格式（共享侧已脱敏、私有侧未脱敏）。

### 迁移后（目标）

```mermaid
flowchart LR
    subgraph FileSDK2["digua_file_sdk (FileClient)"]
        JSON2["create_presign / list_files /<br/>get_file_info / delete_file"] -->|facade| KW
        UP2["upload_file -> post_multipart<br/>(metadata text + file part)"] -->|facade| KW
        DL2["download_file -> get_bytes<br/>(可选新增: download_file_stream -> get_stream)"] -->|facade| KW
    end
    KW["KudiWebClient<br/>builder: read_timeout_ms(60_000)<br/>resolve_bearer 透传"] --> T["digua_http_client 1.10.0<br/>ReqwestTransport（唯一）<br/>no_proxy, 5s/60s, GET retry=1,<br/>绝对 deadline + URL 脱敏"] --> REQ["reqwest::Client（唯一）"] --> SVC["file-service"]
```

单一 reqwest Client、单一 60s 包络、单一 feature 转发链、单一脱敏错误格式。

### 具体改动点（第二阶段实施清单，本阶段不执行）

1. `client.rs`：删除 `bytes_http` 字段与构建（L19,34-39）；`upload_file` 改走 `self.http.post_multipart(url, bearer, MultipartForm{ metadata + file }, &HttpRequestOptions::default())`；`download_file` 改走 `self.http.get_bytes(url, bearer, &options)`（headers 读取从 `reqwest::header::*` 改为 `resp.headers.get(CONTENT_TYPE/CONTENT_DISPOSITION)`，`http` 类型经 crate re-export 可用）；删除 `split_text_response`；`require_bearer`/`ensure_*`/`format_error_body`/`parse_disposition_filename`/`percent_decode`/`url_encode_path` 原样保留；`KudiWebClient::builder()` 增加 `.read_timeout_ms(60_000)`。
2. `Cargo.toml`：删除直接 `reqwest` 依赖（L18-19）；feature 轴仅转发 `digua_http_client`；版本升级决策留待实施 PR（本阶段禁止改动）。
3. `lib.rs`/`README.md`：修正 §2.5 所述文档漂移。
4. 可选增量（需 Owner 批准后另行小步）：`download_file_stream` 新公开 API。

## 7. 测试计划（第二阶段实施时的回归矩阵）

现有 18 个测试是迁移正确性的主防线（状态分类矩阵 + 三路径一致性 + bearer 零接触断言 + 非 UTF-8 诊断），必须**原样保持全绿**（仅 `transport_failure_is_network_on_all_paths` 若断言消息文本需放宽——现仅断言变体，无需改）：

| 测试项 | 现有测试 | 拟新增 |
|---|---|---|
| 原有 File SDK 回归 | 全部 18 个保持绿（client_test.rs） | — |
| GET/POST/PUT/DELETE + JSON/Form | L12/36/73/98/131/352（PUT/Form File SDK 无调用，由共享层 transport_test 覆盖） | — |
| Multipart 上传 | L155（wire 断言 content-type boundary + 字段内容）、L376（状态矩阵） | 迁移后 boundary 匹配断言不变（HTTP-02 encoder 同源） |
| 二进制上传 | N/A（presign PUT 由调用方自理） | — |
| 二进制下载 | L208/398/413/608/667（字节精确性、disposition、非 2xx 不当内容、非 UTF-8 诊断） | — |
| 大文件/流式下载 | 无 | **新增**：raw-TCP chunk 服务器（复用 digua-http-client tests/common 模式）多 chunk 顺序 + `get_bytes` 聚合正确性；若批准流式 API：chunk 顺序/中途失败/drop 释放/caller-pause deadline |
| HTTP Status 错误 | L274 起的三路径 ×11 状态矩阵 | — |
| 网络错误 | L426（三路径连接失败 → Network） | 迁移后消息含脱敏 URL——如需断言"不含 query"则新增 |
| 超时 | 无 | **新增**：延迟服务器 + read_timeout 到期 → `Network("request timed out")`（deadline 覆盖下载全程） |
| 中途断流 | 无（现 `bytes()` 路径等同 read 失败） | **新增**（若流式 API 获批）：chunked 中途 close → 流 item Err 非 EOF |
| Token 认证 | L131/229/245（401 分类 + 零接触） | 新增：`post_multipart`/`get_bytes` 路径 bearer 透传断言（迁移后经 facade） |
| Header 合并 | N/A（File SDK 无自定义 header） | 共享层已测（headers_options_test）；File SDK 层记录 N/A |
| TLS feature | 无 | **新增**（CI/本地）：`cargo test -p digua_file_sdk --no-default-features --features tls-native` 与默认 rustls 双轴 |
| 下游公开 API 兼容性 | —（外部仓） | **新增**编译期守护：现有签名/类型断言（或直接依赖既有测试即隐含验证） |

## 8. 风险与未决问题

| # | 级别 | 内容 | 处置建议 |
|---|---|---|---|
| R1 | 低 | JSON 路径超时 15s→60s（E2） | 行为放宽，随迁移记录即可 |
| R2 | 低 | 下载新增 GET 重试（E1） | 符合 ADR-009；如需旧行为可 `retry_count(0)`（不推荐） |
| R3 | 低 | 错误诊断文本格式变化（D4） | 变体契约不变；README 已按变体表文档化 |
| R4 | 低 | `User-Agent` header 新增（F6） | 服务端无依赖 |
| R5 | 中 | 大文件下载仍为全量内存（`get_bytes` 保持现状语义） | 如需流式，批准 `download_file_stream` 增量 API（HTTP-02 `get_stream` 已就绪，无需共享层扩展） |
| R6 | 信息 | 外部消费者（pm-api 等）不在本仓可见范围 | 公开 API 不变 + 行为差异记录已足；发版说明中列 E1/E2/D4/F6 |
| R7 | 信息 | `fetcher.rs`（共享层）将 token 响应体写入 `Auth.details` | 既有问题，与 File SDK 迁移无关，归 HTTP-04 审计（独立审查已标记） |

**未触发停止条件**：HTTP-02 无能力缺口；公开 API 完全可保持；认证行为与 v0.3 契约一致；无需改共享 Transport API；无需新增依赖（反而移除一个直接依赖）；未发现新的 Token 泄露问题（R7 为共享层既有问题，已在此前独立审查中记录并归 HTTP-04）。

## 9. 迁移验收标准（供第二阶段实施时逐条验收）

1. `sdk/rust/file-service-sdk` 内 **零** `reqwest` 引用（源码、Cargo.toml、feature 转发全清除；`cargo tree -p digua_file_sdk -i reqwest` 仅经 `digua_http_client` 出现）。
2. 既有 18 个测试**原样全绿**（不允许为迁就新行为修改状态矩阵/字节精确性断言）。
3. §7 新增测试（超时、大文件、bearer 透传、双 TLS）全绿；若含流式 API：chunk 顺序/中途失败/drop 释放专项绿。
4. Debug + Release、`cargo clippy --all-targets -- -D warnings`、`cargo fmt --check`、`tls-rustls`/`tls-native` 双轴全绿。
5. `cargo check --workspace` 零错误（下游无破坏）。
6. 公开 API 签名与 `DownloadedFile`/模型逐字节不变（diff 审查确认）。
7. README/lib.rs 文档漂移（§2.5）已修正。
8. 行为差异清单（E1/E2/D4/F6）写入 PR 描述与发版说明。
9. CI 全绿（含 `Validate release candidate`）。

## 10. 第二阶段是否就绪的建议

**建议批准进入 HTTP-03 第二阶段（实施迁移）。** 依据：能力映射零缺口、改动面小（≈60 行生产代码 + 测试增量）、兼容性风险全部为低级别可记录项、无停止条件触发。唯一需要 Owner 事先拍板的项：是否同批批准可选的 `download_file_stream` 新公开 API（R5 的正解）。
