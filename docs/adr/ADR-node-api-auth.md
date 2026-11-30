# ADR: 节点控制面每节点独立 Token

- 状态：Accepted
- 日期：2026-11-30
- 范围：v2node-rust 节点 ↔ V2Board 控制面（配置拉取、用户列表、流量上报）
- 决策：每节点独立 bearer token；面板只存 SHA-256 哈希；按 `(node_type, node_id, status)` 校验；v2node 旧全局 token 独立关闭

## 背景

V2Board 控制面原先使用全局 `server_token`。任一节点持有该 token 后，可以读取其他节点的配置与用户列表，并伪造流量上报；撤销或轮换必须同时改动全部节点。

该问题与 WebSocket 能力令牌是两层独立的安全边界：

- 能力令牌保护“客户端 → 节点”入口，回答请求是否持有该节点入口秘密。
- 本 ADR 保护“节点 → 面板”控制面，回答节点是否有权读取自己的配置并上报自己的流量。

v2node 节点配置还可能包含 capability secret 与 TLS/加密私钥，横向读取的影响高于普通节点。

## 决策

### 数据模型

表 `node_api_credentials`：

| 列 | 类型 | 说明 |
|---|---|---|
| `id` | bigint PK | |
| `node_type` | string(24) | 逻辑节点类型，如 `v2node` |
| `node_id` | unsigned bigint | 节点 ID |
| `token_hash` | char(64) | `sha256(token)` 十六进制 |
| `status` | string(16) | `active` / `revoked` |
| `created_at` | unsigned bigint | Unix 秒 |
| `rotated_at` | unsigned bigint nullable | |
| `revoked_at` | unsigned bigint nullable | |

索引：`(node_type, node_id, status)` 与 `token_hash`。

### 签发与轮换

- token 为 32 字节 CSPRNG，base64url 无填充；只在创建/轮换响应中返回一次。
- 数据库只保存 SHA-256 哈希；模型隐藏 `token_hash`。
- 管理端 create/rotate/revoke 端点按节点操作；安装命令与列表只展示占位符或状态，不展示 token。
- 轮换先把旧凭据置 `revoked`，再创建新凭据；撤销即时生效。

### 认证流程

1. 节点请求携带 `node_id` 与 `token`；Rust 侧复用 `NodeConfig.ApiKey` 作为 token 来源（`src/panel.rs` 组装 `node_id` + `token`）。
2. 面板 `NodeApiAuth` 中间件调用 `NodeApiAuthentication::authenticate`。
3. 校验顺序：token 非空 → `node_id` 为正整数 → 按 `(node_type, node_id, token_hash, active)` 查找凭据。
4. 命中后把 `{node_type, node_id, credential, legacy}` 写入请求属性；未命中走旧 token 兼容分支。
5. 旧全局 token 由两个独立开关控制：
   - `v2board.server_api_allow_legacy_token`：其他协议迁移期使用，默认开启。
   - `v2board.server_api_allow_legacy_token_v2node`：v2node 专用，默认关闭；生产显式设为 `false`。

### 缓存隔离

v2node 原始模型包含 capability secret 与私钥，不能进入共享文件缓存；`ServerService` 对 `v2node` 绕过共享缓存，其他协议保留短 TTL。面板另以 `v2board_v2node_capability_version` 触发相关缓存失效。

### 节点侧配置

- `/etc/v2node-rust/config.json` 由安装脚本以 `chmod 600` 写入。
- 节点配置文件与进程内存中的 token 不得出现在日志、指标或崩溃转储。
- 撤销/轮换后必须重新下发配置并重启或热更新节点；旧 token 立即失效。

## 备选与取舍

| 方案 | 结论 | 原因 |
|---|---|---|
| 继续全局 token + IP 白名单 | 拒绝 | 共享秘密；撤销需全节点轮换；Cloudflare/Tunnel 出口漂移 |
| mTLS | 暂缓 | 需要 CA、证书分发与轮换基础设施；可作为后续叠加层 |
| 每节点 bearer token + 哈希存储 | 采纳 | 最小改动；数据库泄露不暴露明文 token；撤销即时 |
| 短期 JWT/签名 token | 暂缓 | 需额外签发、时钟与密钥治理，收益低于 bearer + 轮换 |

## 安全属性与残余风险

- 跨节点隔离：Node A 的 token 不能读取 Node B 配置、用户列表或伪造流量上报。
- 数据库泄露：攻击者只得到哈希，不能直接重放；但可对低熵 token 做离线猜测，因此 token 必须保持 32 字节 CSPRNG。
- 传输安全依赖面板 HTTPS；token 在节点配置文件静态保存，依赖文件权限与主机安全。
- 已接受的残余风险：管理员可签发/轮换 token；面板应用服务器被攻破可读取或替换凭据。缓解是审计、最小权限与整节点轮换。
- 旧全局 token 对其他协议仍可能在迁移期开启；v2node 已独立关闭，不随全局开关恢复。

## 验收证据

- `tests/Feature/CapabilityAndNodeApiTest.php`：19 项测试 / 116 项断言；全量 PHPUnit 81 项 / 697 项断言通过。
- 生产验证：4 个 active v2node credentials；跨节点读取被拒绝；v2node 旧全局 token 被拒绝。
- 节点侧 `src/panel.rs` 发送 `node_id` + `token`，并有 `node_id=0` 拒绝测试。
- 面板热补丁：canonical owner/cache 修复 `72c65e90`；v2node legacy 默认关闭 `82219073`。
- 迁移：`2026_11_30_000000_create_node_api_credentials_table.php`。

## 参考

- `docs/runbooks/capability-rollout.md`
- `docs/runbooks/capability-secret-storage.md`
- `docs/adr/ADR-capability-token.md`
