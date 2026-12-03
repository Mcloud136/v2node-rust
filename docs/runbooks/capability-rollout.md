# 能力令牌灰度发布 Runbook

## 前置条件

- 服务端、客户端、面板代码均通过质量门禁。
- 节点 API 已切换为每节点独立 token，或明确接受旧全局 token 的迁移风险。
- 自研客户端已支持能力令牌，secret 不进入 profile 明文。
- 通用 Clash/Xray 客户端继续使用 optional/off 入口。

## 发布顺序

1. **代码合并**
   - 服务端 capability 默认 `off`。
   - 客户端未收到 capability 配置时行为不变。
   - 面板通用订阅不包含 secret。

2. **面板准备**
   - 为 Node-1 生成 current/previous 秘密。
   - 确认私有订阅通道返回 secret，通用订阅不返回。
   - 确认管理列表掩码。

3. **节点部署**
   - 备份二进制与配置。
   - 部署支持 capability 的二进制，模式保持 `off`。
   - 验证服务、监听、现有 WS 客户端无回归。

4. **客户端发布**
   - 发布支持 capability 的 MClash。
   - 采集有效令牌请求比例。

5. **optional 灰度**
   - Node-1 切 `optional`。
   - 旧客户端无令牌正常；新客户端有效令牌正常；无效令牌拒绝。

6. **required 灰度**
   - Node-1 切 `required`。
   - 验证无令牌、错令牌、过期、重放、跨 Host/path、改 WebSocket Key 均无 101。
   - 观察 24 小时。

7. **逐台推广**
   - Node-3 → Node-10 → Node-30。
   - 每台重复备份、部署、负向测试、观察。

## 2026-11-30 实际状态

- 面板热补丁与 `node_api_credentials` 迁移已完成；四节点控制面 token 已逐台安装，跨节点拒绝验证通过。
- 面板已支持 MClash 私有订阅识别：`User-Agent: Mclash/...` 或 `X-Mclash-Client: MClash` 会收到 per-proxy capability、`alpn=[\"http/1.1\"]` 与 `require-alpn=true`；通用客户端仍不含 secret。私有 MClash 订阅固定按 ClashMeta 返回，不要求 URL 携带 `flag=meta`。MClash 应显式发送 `X-Mclash-Client: MClash`，避免自定义 UA 失去私有通道。
- McloudClient `0.3.1` 仅作为参考实现完成双渠道发布与签名/哈希验证；用户已确认生产客户端目标迁移为 MClash，适配工作已转交 MClash 会话。
- Node-1/3/10/30 均为 `optional`：无令牌与有效令牌均到达 WS Upgrade，错误令牌统一 404。
- 参考 `client-core 0.3.1` 经 IPC 注入 secret 后已通过 WS Upgrade；测试使用无效 UUID，后续按预期得到 `vless_failed`，证明不是 capability 拒绝。MClash 需完成同等联调。
- Node-1 隔离端口已运行完整 `required` E2E：有效令牌 + VLESS Encryption + UUID 成功，缺失/畸形/过期/错误 Host/path/Key/重放/early data 均无 101。
- Node-1 生产 Cloudflare 入口已完成短时 `required` 全链路验收：临时测试 UUID + 有效令牌转发成功，无令牌与错误令牌均 404；验收后已恢复 `optional`，临时用户与回显服务已删除。
- 当前生产访问日志仍只观察到旧 `McloudClient/0.2.0`，MClash 新版本尚未发布；因此**不得**持续切 `required`。
- 2026-11-30 四台节点已部署能力观测制品 `f158758ca750ef1a58efe2dc2462d71c2bebcec3bb55ad1318fe52136d25601c`，并将 `Log.Level` 设为 `info`；每 60 秒输出 `token_present_total/token_valid_total/requests_total` 固定标签快照。当前四台快照均为 `Optional`、令牌覆盖 0、拒绝 0。备份目录：Node-1 `20261130-174243`、Node-3 `20261130-174715`、Node-10 `20261130-174937`、Node-30 `20261130-175139`（均位于 `/var/backups/v2node-rust/`）。
- 2026-11-30 四台节点已部署 canonical owner 身份修复制品 `63946f9d3b290e2449f77bef8f169945382bfcd6d5727c98c64e5375bdcf9032`；面板节点配置返回 `network_settings.capability.node_id`，优选子节点使用父节点 identity。备份目录：Node-1 `20261130-185241`、Node-3 `20261130-185559`、Node-10 `20261130-190535`、Node-30 `20261130-191350`。
- 面板已禁止 v2node 原始模型进入共享文件缓存，并热补丁 `SERVER_API_ALLOW_LEGACY_TOKEN_V2NODE=false` 语义；生产实测 legacy token 对 v2node 被拒绝，四台节点的独立 credential 仍返回 200。其他协议的全局 legacy 兼容未改动。

### required 切换门禁

在 Node-1 切 `required` 前必须同时满足：

1. 连续 24 小时访问日志中目标 MClash 新版本占活跃客户端比例 ≥95%，且无旧版残留；同时 `optional` 周期快照中的 `token_valid_total / requests_total` ≥95%，作为实际握手覆盖率的独立门禁；
2. optional 阶段无 capability 拒绝率异常、无合法连接失败率上升；
3. 使用有效测试 UUID 完成 required + VLESS Encryption 的生产链路验收；
4. 完成无令牌、错令牌、过期、重放、跨 Host/path、改 WebSocket Key 负向矩阵；
5. 确认回滚到 optional 的配置与负责人可用；
6. `SERVER_API_ALLOW_LEGACY_TOKEN_V2NODE=false`，且所有实际 v2node 节点均有 active 独立 credential；全局 `SERVER_API_ALLOW_LEGACY_TOKEN` 仅可在其他协议迁移期间保持开启，不得再覆盖 v2node。

未满足任一项时保持 optional，不因发布完成而自动升级为 required。

### required 切换步骤

对 Node-1 → Node-3 → Node-10 → Node-30 逐台执行，不得批量切换：

1. 记录切换前时间、运行二进制 SHA-256、`optional` 周期快照、当前 capability version 与备份路径。
2. 使用管理员已认证会话调用 `POST /api/v1/<adminPrefix>/server/v2node/capability`，请求体为 `{"server_id": <node_id>, "action": "update", "mode": "required"}`；不得使用节点 API token 或 legacy token 代替管理员认证。
3. `GET /api/v1/<adminPrefix>/server/v2node/capability?server_id=<node_id>` 确认返回 `mode=required`，secret 仍为 `********`。
4. 执行无令牌、错令牌、过期、重放、跨 Host/path、改 WebSocket Key 负向矩阵，全部不得 101；使用有效测试 UUID 完成 TCP/UDP + VLESS Encryption 正向验收。
5. 连续观察 24 小时：`token_valid_total / requests_total`、拒绝率、合法连接失败率、分段指标与错误日志均不得异常。
6. 任一门禁失败，立即按下方回滚切回 `optional`，记录失败原因后再决定是否重试。

## 私有订阅 UA/Origin 策略

面板对自研客户端私有订阅统一注入 `http-headers`，仅在私有 MClash 通道输出：

- 默认：`user_agent=MClash`，不发送 Origin/Accept-Language；固定产品标识并去掉版本指纹。
- 覆盖：在面板配置 `v2board.mclash_http_headers` 设置数组，键为 `user_agent`、`origin`、`accept_language`。
- 回滚：将 `v2board.mclash_http_headers` 置为 `[]` 并刷新订阅，客户端回到自身默认 UA，无需改客户端。
- 安全守卫：含 CR/LF 的值直接丢弃；通用 ClashMeta/Singbox 订阅不携带该字段。
- 发布顺序：先部署包含该策略的面板版本，再发布客户端；未部署面板时客户端使用自身默认 UA。

## 回滚

- 使用同一管理员 capability 接口提交 `{"server_id": <node_id>, "action": "update", "mode": "optional"}`；确认节点配置拉取到 `optional` 且旧客户端无令牌握手恢复。
- 节点切回 `optional` 或 `off`。
- 恢复 previous 密钥。
- 客户端切回上一版本。
- 已建立连接不受配置切换影响，等待自然结束或按维护窗口排空。

## 记录

每台节点必须记录：

- 二进制 SHA-256；
- 配置快照与版本；
- 面板 capability 版本；
- 服务状态；
- 负向测试结果；
- 拒绝率与合法连接失败率；
- 回滚命令与备份路径。

## XHTTP 迁移期

- 能力令牌继续只覆盖 WS；XHTTP 节点不使用能力令牌，也不要对 XHTTP 客户端启用 `required` 门槛。
- 私有 MClash 通道暂不接收 XHTTP 节点；XHTTP 订阅只下发给显式支持该传输的客户端。
- 迁移/回退期间 WS 节点、订阅与能力头保持不变；详见 `docs/runbooks/xhttp.md`。
