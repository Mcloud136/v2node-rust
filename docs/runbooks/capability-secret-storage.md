# 能力令牌秘密存储 Runbook

## 客户端边界

- HMAC secret 是节点级对称凭据，不是 VLESS UUID，也不是 V2Board API key。
- secret 不得写入 `managed-profile.json`、普通日志、崩溃转储或第三方通用订阅配置。
- GUI 用户态使用现有 DPAPI/Credential Manager 保护 secret。
- 内核运行在 session 0，不能直接解密当前用户态 DPAPI blob；secret 通过受控命名管道 IPC 临时注入，仅驻留内存能力配置快照。
- 命名管道 ACL 维持 `SYSTEM + INTERACTIVE + 当前用户` 的最小授权边界；不得额外允许 `BA`、`Authenticated Users` 或 `Everyone`。若 Windows 提权场景需要扩大边界，必须先取得明确批准并记录实测证据。

## 服务端边界

- 2026-11-30 实测 Node-1/3/10/30 的 `v2node-rust.service` 均为 `LimitCORE=0`，禁止生成核心转储；部署或恢复 unit 后必须重新核对。
- secret 仅驻留内存能力配置快照，不写入 spool、配置快照、日志或指标标签。

## 面板边界

- 节点配置 API 返回完整 secret，仅用于节点验证。
- 自研客户端私有订阅通道返回 secret。
- 通用 ClashMeta/Singbox 订阅不得携带 secret。
- 管理端只显示 `kid`、状态、创建/轮换时间与掩码。
- 订阅响应设置 `Cache-Control: no-store`。

## 泄露处置

1. 节点切 `optional/off`，先恢复业务。
2. 删除泄露 secret。
3. 生成新 secret 与 kid。
4. 刷新节点配置与客户端订阅。
5. 观察旧 secret 请求被拒绝。
6. 必要时切回 `required`。

## 禁止事项

- 不得把 secret 放入 URL query。
- 不得打印到 stdout/stderr。
- 不得写入指标标签。
- 不得使用 V2Board API key 代替 HMAC secret。
- 不得在未确认客户端覆盖率前切 `required`。
