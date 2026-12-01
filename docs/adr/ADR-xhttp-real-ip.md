# ADR：XHTTP 可信真实 IP 传递（Xray fallback + PROXY v2）

- 状态：Accepted（服务端实现与 stream-up 回环 E2E 完成；Cloudflare 规则与生产灰度未启用）
- 日期：2026-12-01
- 关联：`ADR-xhttp-migration.md`、`ADR-xhttp-identity-propagation.md`、`docs/runbooks/xhttp.md`

## 背景

XHTTP 主路线使用 Xray sidecar + Rust Bridge。默认模式下 Xray 完成用户认证后，用每用户 VLESS outbound 连接 Rust Bridge；Rust 只能看到 sidecar 的 `127.0.0.1`，无法执行按真实 IP 的设备数限制或在线 IP 上报。

实测确认 stock Xray 不会把入站 XHTTP 的源地址附加到 VLESS outbound。原 `ADR-xhttp-identity-propagation.md` 的 HMAC 元数据网关方案可以解决，但需要自定义网关。Xray 原生提供了更小的路径：

- XHTTP `sockopt.trustedXForwardedFor` 可在可信头存在时把 `X-Forwarded-For` 写入连接 `RemoteAddr`。
- VLESS inbound 的 fallback `xver: 2` 会在转发原始请求前写入 PROXY v2 头，源地址取上述 `RemoteAddr`。
- fallback 在用户不存在时触发，且不会消费原始 VLESS 请求头，因此 Rust 可以收到完整 VLESS 流（含 VLESS Encryption 密文）并自行解密/鉴权。
- 回环实测：`clients: []` + fallback + `xver: 2` 时，Rust 侧收到 `PROXY v2`（源地址为测试 IP）后紧跟完整 VLESS 请求；stream-up 与 packet-up 均成立。

## 决策

生产可信真实 IP 模式采用 **Xray transport-only fallback + Rust PROXY v2**：

```text
客户端 --TLS/H2 stream-up--> Cloudflare Edge
  --命名 Tunnel(QUIC)--> cloudflared --TLS/H2--> Xray XHTTP inbound
    clients: []
    decryption: none
    fallbacks: [{dest: 127.0.0.1:<bridge_port>, xver: 2}]
    sockopt.trustedXForwardedFor: ["<secret marker>"]
  --PROXY v2 + 原始 VLESS（含加密）--> Rust Bridge
    PROXY 源地址 = 真实客户端 IP
    Rust 解密、鉴权、配额、设备数、限速、记账、撤销
```

约束：

1. **Rust 仍是唯一认证/计费权威**。该模式下 Xray 不配置用户、不接 API、不向面板上报；Rust 不启动 Xray 用户同步（节点 `bridge.fallback=true`）。
2. Xray `decryption` 必须为 `none`，由 Rust 按节点加密配置解密；否则 fallback 会收到已解密的明文而 Rust 仍按密文处理。
3. Rust Bridge 只在 `bridge.fallback=true` 时解析 PROXY v2；缺失/非法/回环源地址一律拒绝，不回退到 peer IP。
4. PROXY v2 源地址必须是公网/非回环地址；回环来源表示边缘信任链缺失，按失败关闭处理。
5. UDP 仍不进入首版；fallback 的 UDP `command=2` 由 Rust 拒绝。
6. 每用户 outbound/routing 模式保留为默认兼容模式（`bridge.fallback=false`）；可信真实 IP 节点使用 fallback 模式。

## 信任根：Cloudflare Transform Rule

Xray 的 `trustedXForwardedFor` 只检查标记头是否存在，然后读取 `X-Forwarded-For`。公网客户端可以自带 XFF，因此不能让该头直接透传。生产规则必须在 Cloudflare 边缘同时执行：

- 将 `X-Forwarded-For` **覆盖**为 `cf.connecting_ip`（不是追加）。
- 设置 per-node 随机 secret 标记头（例如 `X-Wxmuma-Edge-<16 hex>`）= `1`。
- 规则按 XHTTP 主机名/路径过滤；标记头名不写入客户端可见的订阅或日志。
- Xray 的 `trustedXForwardedFor` 只配置该 secret 标记头名。

安全边界：

- 规则存在时，客户端伪造的 XFF 被覆盖；伪造标记头也会被规则覆盖。
- 规则缺失或未匹配时，Xray 看不到标记头，忽略 XFF，PROXY 源地址为 `127.0.0.1`，Rust 拒绝连接。**不会静默绕过设备限制**。
- 标记头名是防止规则缺失时被猜中的 secret；泄露时按节点轮换。
- 该头不是 HMAC 身份断言；它只证明请求经过了配置了该规则的 Cloudflare 边缘。Rust 的第二层 UUID/加密鉴权仍然必须通过。

## 不采用

- **不信任客户端自带的 X-Forwarded-For**：Cloudflare 可能保留客户端值，无法防伪造。
- **不使用 CF-Connecting-IP 直接给 Xray**：stock Xray 只读取 XFF。
- **不实现 HMAC 元数据网关**：当前路径不需要自研网关；若未来需要多租户/节点级身份断言，再回到 identity ADR 的方案 B。
- **不修改 Xray 源码**：使用官方 fallback/xver 能力，固定版本安装。

## 证据

- stream-up 回环 E2E：Xray 26.11.9 fallback + `xver: 2` + Rust Bridge，VLESS Encryption 1-RTT；真实 IP `203.0.113.10` 到达 Rust 并上报；`203.0.113.11` 被设备限制拒绝；同 IP 新连接放行；无标记请求源地址为 `127.0.0.1` 被 Rust 拒绝；删除用户后新连接失败、已建立长连接在 2.5–2.6s 内关闭；Xray 重启与 Rust 崩溃重启后新连接均直接恢复；记账非零；TLS/H2 变体同样通过。
- fallback 规模：100/1,000/5,000 用户启动 679/136/245ms，Rust RSS 23/24/28MB，Xray RSS 约 33MB，FD 15/13；首尾用户经 stream-up 取回完整响应。
- release 构建（12MB）复跑：stream-up 普通/TLS-H2 E2E 全绿；5,000 用户 fallback 启动 134ms、Rust RSS 15MB、FD 15。
- Node10（hk2，旧 glibc）使用 `x86_64-unknown-linux-musl` 静态 release 复跑 TLS-H2 fallback E2E 全绿；撤销活动连接 2.3s。gnu release 在 Node10 会因 `GLIBC_2.32/2.33/2.34 not found` 无法启动。
- Mihomo 1.19.33（Clash Verge 内核）经真实 CF 临时 Tunnel + stream-up + VLESS Encryption 连接 fallback：HTTP 200、200003B；Rust 上报真实公网 IP，未上报回环地址。该测试用客户端头模拟边缘注入，生产仍以 Cloudflare 规则为准。
- 同一 Mihomo 测试在本地回环 fallback 也通过（HTTP 200、200003B）。
- 真实 Cloudflare 边缘（临时命名 Tunnel + H2 回源 + stream-up + 临时 DNS）：Xray 客户端请求成功，Rust 上报真实公网 IP，无回环地址；无 Transform Rule 时，客户端伪造 `X-Forwarded-For: 198.51.100.9` 被 Xray 信任并上报，确认规则是生产必需项。临时 Tunnel、CNAME 与本地 Token 副本均已清理。
- 真实 CF 大流量：50MiB 下载/上传 12s/9s；95MiB（约 100MB 十进制）下载/上传 24s/19s，均成功。100MiB（104,857,600B）下载被截断，说明实际边界接近 100MB；生产大请求体需按此限制设计并继续做 30 分钟长稳。
- Xray 配置 `xray run -test` 通过；`clients: []`、`decryption: none`、`fallbacks`、`sockopt.trustedXForwardedFor`、stream-up + TLS ALPN h2 均正确生成。
- 单测覆盖 PROXY v2 IPv4 解析、非法签名/命令拒绝、回环源地址拒绝、同 IP 活跃连接放行。

## 已知限制：Cloudflare 空闲长连接

- 在 Rust/Xray `connIdle` 均提高到 1900s 的测试栈上，经真实 CF Tunnel 的 stream-up 连接空闲 300s 失败：约 126s 时连接被上游取消（Xray 报 `INTERNAL_ERROR`/context canceled），客户端第二次收发失败。
- **2026-12-01 用户决定：接受长空闲断线后自动重连。** XHTTP stream-up 定位为浏览/短连接主传输；SSH、长连 WebSocket 等不能自动恢复的会话继续走 WS。该限制不再作为生产灰度的独立阻断项，但必须在用户文档中明示。
- 生产网络仍建议观察断线重连率；若后续需要 30 分钟完全空闲保活，再评估受控心跳。
- 本地回环 300s 空闲对照尚未单独执行；当前结论仅针对真实 Cloudflare 链路。

## 未决

- Cloudflare Transform Rule 的临时/生产验证（含伪造 XFF 实测）尚未执行。
- 生产四台仍为 H1 回源与默认每用户 outbound 模式；切换需按 path/节点灰度。
- Shadowrocket、UDP、H3、大请求体与长稳不在本 ADR 范围。
