# ADR：VLESS WS → XHTTP 主传输迁移（v3.0）

- 状态：Accepted（2026-12-01 选定 stream-up 主路线；服务端/客户端验证完成；hk2/HK-* 单节点灰度已执行；完整生产灰度仍为 No-Go）
- 日期：2026-12-01
- 关联：`ADR-xhttp-poc.md`、`ADR-xhttp-identity-propagation.md`、`ADR-xhttp-real-ip.md`、`docs/runbooks/xhttp.md`、`docs/benchmark-results/2026-12-01-xhttp-cf-mode-comparison.md`、计划 `lucid-sea-carp.md`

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
- **XHTTP 主模式为 stream-up**：单个长连接上行 POST + 下行 GET，配合 TLS/H2 回源；理由见第 7 节。
- `packet-up` 保留为实验/兼容模式，不作为新节点默认值。

### 1.1 服务端架构选型（2026-12-01）

生产 XHTTP 采用 **Xray transport-only fallback + 本机 xhttp_gateway**，不采用“Xray per-user outbound/routing + Xray API”方案：

- Xray 使用 `clients: []`、`decryption: none`、fallback `xver=2`；Rust 保持唯一解密、认证、配额、设备数、撤销和计费权威。
- 网关按**物理节点**部署，读取 Cloudflare 覆盖的 `CF-Connecting-IP`，剥离客户端 XFF/CF 头，写入可信 XFF + marker；Xray 只信任该 marker，fallback PROXY v2 把真实 IP 交给 Rust。
- v2board 只负责控制面/订阅；网关、marker、证书和 Xray 都在节点本地，不进入面板或订阅。
- 选择理由：保留设备数/在线 IP 语义；Xray 无用户同步/API 状态；per-user outbound 不会把真实源 IP 自动传给 Rust Bridge。
- 外部“per-user Xray + Xray API”实施文档与审计表中的 A2/A3 等场景不适用于本模式；审计需按 fallback 重写，A4 采用网关证据。当前 HK 组为受控试运行，P0 缺口（Cloudflare 上传/空闲、Access/WAF、MClash stream-up 门禁、回滚演练）关闭前仍非 Production Ready。

### 2. 身份与记账

- 每用户保留原 UUID；Xray inbound 使用稳定内部 email `user:<id>`。
- 每用户独立 outbound（原 UUID）连接到回环 `127.0.0.1:<bridge_port>` 的 Rust VLESS Bridge；RoutingService 按 email 路由。
- 可信真实 IP 节点改用 Xray transport-only fallback 模式（`bridge.fallback=true`）：cloudflared 先到本地 `xhttp_gateway`（TLS/H2），网关读取 `CF-Connecting-IP`、剥离客户端 XFF 后写入可信 XFF；Xray 以 H2C 接网关，`clients: []` + `fallback xver=2` 把完整 VLESS 流和 PROXY v2 源地址交给 Rust；详见 `ADR-xhttp-real-ip.md`。默认每用户 outbound 模式保留用于无真实 IP 要求的节点。
- Rust 再次校验原 UUID/加密，并唯一执行配额、到期、禁用、撤销、限速与流量记账。
- Xray 不配置 Stats/API 上报，不接面板 token；删除用户不得只依赖 `RemoveUser`。fallback 模式下 Xray 不同步用户，撤销只需 Rust 原子生效。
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
- 面板能力门：`mihomo/<version>` ≥ 1.19.23、`clash-verge/v<version>` ≥ 2.5.10（内置 Mihomo 1.19.33，已实测）或显式 `X-Mclash-Transport: xhttp` 的客户端才下发 XHTTP；旧版/未知客户端继续拿 WS。
- 私有 MClash 通道目前只实现 `packet-up`：面板只向其下发 `mode=packet-up` 的 XHTTP 节点，stream-up 节点不下发；其 ALPN/能力头与 WS 不混用。
- MClash 未发布，不作为本轮迁移验收门禁；在其支持 stream-up 前继续走 WS。

### 5. 首版范围

- TCP-first；UDP/XUDP、H3、`stream-one`、XMUX 高级调优、真实 IP 断言不进入首版默认范围。
- UDP 未验证前 XHTTP 节点视为 TCP-only；依赖 UDP 的用户继续 WS。
- Cloudflare 生产目标是客户端 H2 + stream-up，且回源必须为 TLS/H2；packet-up 仅保留为实验/兼容模式。
- stream-up 的硬前提：Xray XHTTP inbound 启用 TLS + ALPN h2（真实证书/受信 CA），cloudflared ingress 使用 `https://127.0.0.1:<port>` 并设置 `originRequest.http2Origin: true` 与 `originRequest.originServerName: <证书域名>`。H1 明文回源下 stream-up 会 30s 无数据超时，切换隧道 transport（QUIC/HTTP2）无效。
- 设备数语义：默认每用户 outbound 模式下 Bridge 只看到 `127.0.0.1`，**不执行 IP 设备数限制且不上报在线 IP**，不得把回环地址伪装成设备 IP。可信真实 IP 节点使用本地 H2 网关读取 `CF-Connecting-IP`，剥离客户端 XFF 后写入可信 XFF + marker；Rust 解析 PROXY v2 后恢复设备限制与在线 IP。网关缺失/非法 IP 时失败关闭，不静默绕过设备限制。Cloudflare Transform Rule 不能写 XFF（20087），Worker 子请求中的 XFF 也被剥离，均不采用。

### 6. 部署

- Xray 只监听回环；网关只监听回环；API 只本机；Bridge 不对公网暴露。
- 固定版本与 SHA-256 安装 Xray/cloudflared；独立 unit（`xray-xhttp.service`、`cloudflared-xhttp.service`），不覆盖生产 `cloudflared.service`。
- `LimitCORE=0`；日志不得包含密钥、UUID 列表或订阅 URL。
- Cloudflare 命名 Tunnel ingress 只新增 XHTTP path；现有生产路径 `^/cdn-api$` 保持不变。

### 7. XHTTP 模式路线：stream-up（2026-12-01 决策）

用户拍板选择 stream-up 作为主路线，依据与边界：

- 回源协议是决定变量：同一 QUIC 命名 Tunnel 下，H1 明文回源 stream-up 30s 无数据超时；改为 TLS/H2 回源后 stream-up 通过（HTTP 200、约 2.1s），packet-up 同时通过（约 1.8s）。
- HK/CF 全链路（Clash Verge/Mihomo 1.19.33 + 命名 Tunnel + H2 回源 + Rust Bridge + mock 记账）五项对比：
  - TTFB P50/P95：stream 1.819/2.077s，packet 1.923/2.159s；
  - 10MB 下载：stream 0.718 MB/s，packet 0.738 MB/s（约 -2.7%）；
  - 5MB 上传：stream 0.558 MB/s，packet 0.303 MB/s（+84%）；
  - 10×100KB 并发：均 10/10；stream P50 2.271s/max 2.584s，packet 2.739s/5.043s；
  - 下载期资源：Xray 10.0%/9.6% CPU、38.8/37.7MB RSS；Rust 4.5%/3.6%；cloudflared 13.4%/12.5%。
- 结论：stream-up 在完整用户链路（加密、Rust 鉴权/记账）可用，上传与并发优势明显，下载与资源基本持平，作为主路线。
- `packet-up` 保留：回环实验、只实现 packet-up 的客户端、H1 回源应急预案；不作为新节点默认。
- 现有生产 cloudflared 仍为 H1 回源；启用 stream-up 必须按 path/节点独立切 H2，不改 WS ingress，并重测 Access/WAF/Cache Bypass。
- 完整方法与限制见 `docs/benchmark-results/2026-12-01-xhttp-cf-mode-comparison.md`。

## 证据

- 双用户回环 E2E：加密 + XHTTP + 双用户隔离 + 唯一记账 + 撤销关闭活动连接（2.67/2.75s）+ Xray 重启重建；packet-up/stream-up 均通过。
- 规模：100/1,000/5,000 用户启动同步 1.0/4.6/21.9s，RSS 29/59MB（5,000）；首尾用户流量通过；5,000 用户重启重建 15.6s。
- Mihomo v1.19.33：VLESS Encryption + XHTTP + TLS + packet-up 访问公网 HTTP 200；错误 encryption 失败关闭。
- Clash Verge 2.5.10（本机安装）内置 Mihomo 1.19.33，订阅 UA 为 `clash-verge/v2.5.10`；面板能力门已放行该 UA，旧版继续 WS。
- 可信真实 IP（stream-up 回环 + 真实 CF E2E）：本地 H2 网关读取 CF-Connecting-IP、剥离伪造 XFF；fallback + `xver=2` 把 PROXY v2 源地址和完整 VLESS 流交给 Rust；真实 IP 上报、设备限制、同 IP 放行、失败关闭、加密与记账全部通过；临时 CF 资源已清理。
- Cloudflare：四台生产 cloudflared 均为配置文件的 H1 明文回源；Quick Tunnel 会缓冲流式响应（SSE 8s 0 字节），不能用于 XHTTP 验收。
- 命名 Tunnel + H2 回源：stream-up 经完整 CF 链路 HTTP 200/577B/约 2.1s；packet-up 约 1.8s；HK/CF 全链路 Mihomo stream-up 含加密、Rust 鉴权/记账可用。
- 2026-12-01 hk2/HK-* 生产灰度：Node10/HK-1 及子节点 HK-2..HK-10 切到 XHTTP stream-up（hk1 的香港-1..10 保留 WS）；Clash Verge 2.5.10 GUI 实测 HK-1 出口 hk2/HKG、记账增长，2.4.3 UA 不下发 XHTTP。临时使用本机 CA + cloudflared `caPool`，headers 白名单补丁与完整面板发布尚未部署；详见 `docs/runbooks/xhttp.md`。

## 后果与未决

- 每用户 outbound/routing 为 O(N)：5,000 对象可用，但同步/重建是秒级操作，需在灰度观察。
- 不保留真实设备 IP 的默认模式仍存在；设备数/在线 IP 只在 `bridge.fallback=true` + 本地网关生效时恢复。
- Cloudflare 命名 Tunnel 的 Access/WAF/Cache Bypass 未验收；Quick Tunnel 的负结果不代表命名 Tunnel。
- Shadowrocket 兼容性未验证，按“暂缓/未验证”处理；MClash 仅实现 packet-up，stream-up 未实现，且未发布、非本轮门禁。
- UDP 未支持，不能宣称 XHTTP 已完全替代 WS。
- 真实 CF 链路空闲 300s 测试在约 126s 被上游取消（Rust/Xray connIdle 已设 1900s）；**2026-12-01 用户接受自动重连**：stream-up 定位浏览/短连接，SSH/长连 WebSocket 等不能自动恢复的会话继续 WS。用户文档必须明示该边界。

## 生产灰度门禁

以下全部满足前保持 No-Go：

1. 独立测试域名 + 命名 Tunnel 的 stream-up（TLS/H2 回源）与 packet-up 对照通过；
2. 计划迁移的客户端（Clash Verge/Mihomo 必须；Shadowrocket 暂缓）通过 Encryption + XHTTP + TLS + stream-up 组合；MClash 不作为门禁；
3. 设备数/IP 语义：本地 H2 网关 + CF-Connecting-IP 的回环/真实 CF E2E 通过（伪造 XFF 被剥离，设备限制/在线 IP/撤销生效）；网关安装 unit 与生产部署待执行；
4. 5,000 用户故障恢复、批量禁用与账单对账通过；
5. WS 回退演练不改 UUID/密钥/账本。
