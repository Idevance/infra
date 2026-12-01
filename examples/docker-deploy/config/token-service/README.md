# service-bootstrap.json —— 服务身份 seed 文件说明

`service-bootstrap.json.example` 是**模板文件**，不是可部署配置。

## 首次部署步骤

```bash
cp config/token-service/service-bootstrap.json.example config/token-service/service-bootstrap.json
# 然后逐个替换 token 为独立、随机生成的高强度值（40 位字母数字量级）：
#   openssl rand -alpha 40   # 或 pwgen -s 40 1 等
```

## 硬性要求（token-service 启动时 fail-closed 校验，违反即拒绝启动）

1. **每个 owner 必须使用独立、随机生成的强随机 token**——不得多个 owner
   共用一个 token（同值即拒绝：任一处泄漏等于全部身份沦陷，审计也无法
   区分调用方）。
2. **不得保留模板占位值**（`CHANGE_ME*`、`__SET_BY_OPS__`）——程序直接
   拒绝，占位值不允许作为生产配置生效。
3. token 不得包含空白 / 控制字符；不得是 64 位纯 hex（与存储的 SHA-256
   摘要格式冲突，无法通过认证）。
4. owner 唯一，`[a-zA-Z0-9_-]`，1..=64 字符。

## 与部署单元其他配置的关系

- `iam-service` / `notification-service` 等内部服务各自通过 env
  （`IAM_DEV_BT` / `NOTIFICATION_DEV_BT` 等）拿到自己的 token 明文——
  它们在 `.env` 里的值必须与本文件中对应 owner 的 token **完全一致**。
- 外部消费者（`ai-pm` / `artifact-service`）的 token 从本文件分发到
  对方部署配置。
- 已 seed 过的 owner 不会被重复启动覆盖；轮换走 token-service 管理面
  `POST /v1/admin/bootstrap-tokens/{owner}/rotate`（返回明文仅一次）。

## 文件安全

首次启动若文件不存在，token-service 会以**独占方式**自动生成
（Unix 权限 0600、随机 secret、绝不覆盖已有文件）。请确保该文件不被
未授权方读取（不要提交进 git、不要放共享目录）。
