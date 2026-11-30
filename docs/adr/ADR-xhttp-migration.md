# ADR：VLESS WS → XHTTP 主传输迁移（v3.0）

- 状态：Accepted（服务端实现与回环/客户端验证完成；生产灰度仍为 No-Go）
- 日期：2026-12-01
- 关联：`ADR-xhttp-poc.md`、`ADR-xhttp-identity-propagation.md`、`docs/runbooks/xhttp.md`、计划 `lucid-sea-carp.md`

## 背景

现网客户端只使用 VLESS。目标是在不改变 UUID、账号、计费与 VLESS Encryption 的前提下，新增 VLESS over XHTTP 作为主传输，WS 保留为人工可选的独立回退。首版还必须满足：

- Rust 是唯一计费权威，Xray 不向面板重复上报；
- 已启用 VLESS Encryption 的用户不得降级为 `none`；
- 不做自动跨传输切换，不删除 WS；
- Cloudflare CDN/Tunnel 必须真实验收后才能灰度。

## 决策

### 1. 传输与回退

- 只新增 VLESS + XHTTP；不新增其他协议。
- XHTTP 与 WS 是独立入口/独立节点；WS 数据面、订阅、能力令牌在迁移期保持。
- 客户端手动选择回退，不做运行时自动切换；XHTTP 失败不依赖 Xray 回滚。

### 2. 身份与记账

- 每用户保留原 UUID；Xray inbound 使用稳定内部 email `user:<id>`。
- 每用户独立 outbound（原 UUID）连接到回环 `127.0.0.1:<bridge_port>` 的 Rust VLESS Bridge；RoutingService 按 email 路由。
- Rust 再次校验原 UUID/加密，并唯一执行配额、到期、禁用、撤销、限速与流量记账。
- Xray 不配置 Stats/API 上报，不接面板 token；删除用户不得只依赖 `RemoveUser`。
- sidecar 状态机：`Absent → Preparing → Active → Disabling → Disabled`，异常 `Error → Reconciling`；tag 确定性生成。
- 新增顺序 outbound → routing → inbound user；禁用顺序 inbound user → routing → outbound。
- 每轮 poll 对比 Xray inbound 用户数；Xray 重启（计数归零）或部分状态不一致时全量重放；新增为 upsert。

### 3. VLESS Encryption

- Xray `decryption` 是 **inbound 级**；加密与非加密用户必须拆分 XHTTP inbound/path。
- 已加密用户只进入匹配的加密入口；客户端不支持该组合时继续 WS，不得自动改为 `none`。
- Rust → Bridge 的第二跳仍使用节点加密配置，不因 XHTTP 关闭。
- 客户端 `encryption` 与服务端 `decryption` 严格配对；订阅/日志不得输出密钥。

### 4. 能力令牌

- XHTTP 不使用 `X-Wxmuma-Capability`；能力令牌继续只服务 WS。
- 私有 MClash 通道在支持 XHTTP 前不接收 XHTTP 节点；其 ALPN/能力头与 WS 不混用。

### 5. 首版范围

- TCP-first；UDP/XUDP、H3、`stream-one`、XMUX 高级调优、真实 IP 断言不进入首版默认范围。
- UDP 未验证前 XHTTP 节点视为 TCP-only；依赖 UDP 的用户继续 WS。
- Cloudflare 首版目标是客户端 H2 + packet-up；stream-up 作为候选单独验证。
- 设备数语义未恢复：Bridge 侧源 IP 为 `127.0.0.1`，不得把它伪装成真实设备 IP；首版 Bridge **不执行 IP 设备数限制且不上报在线 IP**，速度限制仍生效。若业务必须保留“按 IP 设备数”，真实 IP/身份断言是独立 P0，未完成则 XHTTP 生产灰度为 No-Go；若接受新语义，需改为并发会话数并同步修改面板描述与验收。

### 6. 部署

- Xray 只监听回环；API 只本机；Bridge 不对公网暴露。
- 固定版本与 SHA-256 安装 Xray/cloudflared；独立 unit（`xray-xhttp.service`、`cloudflared-xhttp.service`），不覆盖生产 `cloudflared.service`。
- `LimitCORE=0`；日志不得包含密钥、UUID 列表或订阅 URL。
- Cloudflare 命名 Tunnel ingress 只新增 XHTTP path；现有生产路径 `^/cdn-api$` 保持不变。

## 证据

- 双用户回环 E2E：加密 + XHTTP + 双用户隔离 + 唯一记账 + 撤销关闭活动连接（2.67/2.75s）+ Xray 重启重建；packet-up/stream-up 均通过。
- 规模：100/1,000/5,000 用户启动同步 1.0/4.6/21.9s，RSS 29/59MB（5,000）；首尾用户流量通过；5,000 用户重启重建 15.6s。
- Mihomo v1.19.33：VLESS Encryption + XHTTP + TLS + packet-up 访问公网 HTTP 200；错误 encryption 失败关闭。
- Cloudflare：四台生产 cloudflared 均为配置文件的 H1 明文回源；Quick Tunnel 会缓冲流式响应（SSE 8s 0 字节），不能用于 XHTTP 验收。

## 后果与未决

- 每用户 outbound/routing 为 O(N)：5,000 对象可用，但同步/重建是秒级操作，需在灰度观察。
- 不保留真实设备 IP；设备数/在线 IP 语义待产品决定。
- Cloudflare 命名 Tunnel、Access/WAF/Cache Bypass 未验收；Quick Tunnel 的负结果不代表命名 Tunnel。
- Shadowrocket 兼容性未验证；MClash XHTTP 尚未实现。
- UDP 未支持，不能宣称 XHTTP 已完全替代 WS。

## 生产灰度门禁

以下全部满足前保持 No-Go：

1. 独立测试域名 + 命名 Tunnel 的 packet-up/stream-up 真实链路通过；
2. 计划迁移的客户端（MClash/Clash Verge/Shadowrocket）通过 Encryption + XHTTP + TLS 组合；
3. 设备数/IP 语义有明确结论；
4. 5,000 用户故障恢复、批量禁用与账单对账通过；
5. WS 回退演练不改 UUID/密钥/账本。
