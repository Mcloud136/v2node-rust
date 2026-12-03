# ADR：XHTTP 可信真实 IP 传递（Xray fallback + H2 网关 + PROXY v2）

- 状态：Accepted（2026-12-01 采用本地 H2 网关读取 CF-Connecting-IP；本地/真实 CF 测试通过；生产灰度未启用）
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

生产可信真实 IP 模式采用 **Xray transport-only fallback + 本地 H2 元数据网关 + Rust PROXY v2**：

```text
客户端 --TLS/H2 stream-up--> Cloudflare Edge
  --命名 Tunnel(QUIC)--> cloudflared --TLS/H2--> 127.0.0.1 xhttp_gateway
    读取 CF-Connecting-IP；删除客户端 XFF；设置可信 XFF + marker
  --H2C--> Xray XHTTP inbound
    clients: []
    decryption: none
    fallbacks: [{dest: 127.0.0.1:<bridge_port>, xver: 2}]
    sockopt.trustedXForwardedFor: ["X-Wxmuma-Edge-Trusted"]
  --PROXY v2 + 原始 VLESS（含加密）--> Rust Bridge
    PROXY 源地址 = 真实客户端 IP
    Rust 解密、鉴权、配额、设备数、限速、记账、撤销
```

约束：

1. **Rust 仍是唯一认证/计费权威**。该模式下 Xray 不配置用户、不接 API、不向面板上报；Rust 不启动 Xray 用户同步（节点 `bridge.fallback=true`）。
2. Xray `decryption` 必须为 `none`，由 Rust 按节点加密配置解密；否则 fallback 会收到已解密的明文而 Rust 仍按密文处理。
3. Rust Bridge 只在 `bridge.fallback=true` 时解析 PROXY v2；缺失/非法/回环/私网/CGNAT/链路本地/IPv4 映射回环的源地址一律拒绝，不回退到 peer IP。
4. 网关只接受回环连接；启动时强制 `--upstream` 为回环字面量，marker 必须是专用非转发头；读取 `CF-Connecting-IP`，删除客户端自带的 XFF/CF-Connecting-IP/Forwarded/X-Real-IP/True-Client-IP/X-Client-IP，重新写入可信 XFF 与 marker；缺失/非法/非公网/回环 IP 失败关闭。marker 支持从 0600 文件读取，不写入日志或进程参数。
5. Xray 只监听回环，且只信任网关写入的 marker；网关与 Xray 之间的 H2C 链路不暴露公网。
6. UDP 仍不进入首版；fallback 的 UDP `command=2` 由 Rust 拒绝。
7. 每用户 outbound/routing 模式保留为默认兼容模式（`bridge.fallback=false`）；可信真实 IP 节点使用 fallback 模式。

## 信任根：CF-Connecting-IP + 网关

Cloudflare 边缘始终覆盖 `CF-Connecting-IP` 为真实客户端地址，且该头不能由客户端伪造。`xhttp_gateway` 在回环终止 cloudflared 的 TLS/H2 回源：

- 读取并校验 `CF-Connecting-IP`（必须是公网/非回环 IP）。
- 删除客户端提交的 `X-Forwarded-For` 和 `CF-Connecting-IP`（防止透传伪造值）。
- 写入 `X-Forwarded-For: <CF-Connecting-IP>`，并设置 Xray 信任的 marker。
- 通过 H2C 转发到 Xray XHTTP；Xray `trustedXForwardedFor` 只信任该 marker。

**Cloudflare 官方能力限制（实测）**：

- Transform Rules 禁止对 `X-Forwarded-For` 执行 `set`/`add`（`20087`）。
- 仅 `remove` XFF 也不产生真实 IP；客户端伪造值仍可能被 Xray 读取。
- Worker 可设置自定义头，但 XFF 在 Worker 子请求中被 Cloudflare 剥离；不能作为 XFF 注入点。
- 因此不再依赖 Transform Rule；`script/cloudflare_transform_rule.py` 仅保留为实验工具。

安全边界：

- 网关只监听 `127.0.0.1`，仅 cloudflared 可达；公网客户端无法直接访问。
- 客户端伪造 `X-Forwarded-For` 被网关删除；`CF-Connecting-IP` 由 Cloudflare 覆盖。
- 网关缺失/非法 IP 时返回 502，失败关闭，不静默绕过设备限制。
- 本地 root 进程仍可信；本方案不防御已失陷的本机进程。

## 不采用

- **不信任客户端自带的 X-Forwarded-For**：Cloudflare 会保留/追加客户端值，无法防伪造。
- **不使用 Transform Rule 写 XFF**：Cloudflare API 明确禁止 set/add，remove 无效。
- **不使用 Worker 写 XFF**：Worker 子请求中的 XFF 被 Cloudflare 剥离。
- **不修改 Xray 源码**：使用官方 fallback/xver 能力，固定版本安装。
- **不实现 HMAC 元数据网关**：当前只需本地头清理；若未来需要跨主机身份断言，再回到 identity ADR 的方案 B。

## 证据

- stream-up 回环 E2E：Xray 26.11.9 fallback + `xver: 2` + Rust Bridge，VLESS Encryption 1-RTT；真实 IP `203.0.113.10` 到达 Rust 并上报；`203.0.113.11` 被设备限制拒绝；同 IP 新连接放行；无标记请求源地址为 `127.0.0.1` 被 Rust 拒绝；删除用户后新连接失败、已建立长连接在 2.5–2.6s 内关闭；Xray 重启与 Rust 崩溃重启后新连接均直接恢复；记账非零；TLS/H2 变体同样通过。
- fallback 规模：100/1,000/5,000 用户启动 679/136/245ms，Rust RSS 23/24/28MB，Xray RSS 约 33MB，FD 15/13；首尾用户经 stream-up 取回完整响应。
- release 构建（12MB）复跑：stream-up 普通/TLS-H2 E2E 全绿；5,000 用户 fallback 启动 134ms、Rust RSS 15MB、FD 15。
- Node-10（node-2，旧 glibc）使用 `x86_64-unknown-linux-musl` 静态 release 复跑 TLS-H2 fallback E2E 全绿；撤销活动连接 2.3s。gnu release 在 Node-10 会因 `GLIBC_2.32/2.33/2.34 not found` 无法启动。
- Mihomo 1.19.33（Clash Verge 内核）经真实 CF 临时 Tunnel + stream-up + VLESS Encryption 连接 fallback：HTTP 200、200003B；Rust 上报真实公网 IP，未上报回环地址。该测试用客户端头模拟边缘注入，生产仍以 Cloudflare 规则为准。
- 同一 Mihomo 测试在本地回环 fallback 也通过（HTTP 200、200003B）。
- 本地回环网关 E2E：客户端同时发送伪造 `X-Forwarded-For: 198.51.100.9` 与 `CF-Connecting-IP: 203.0.113.10`；网关剥离伪造 XFF、写入可信 XFF 后，Rust 只上报 `203.0.113.10`。
- 真实 Cloudflare 网关 E2E：临时命名 Tunnel + H2 回源 + stream-up + 网关 + Xray h2c + Rust；客户端伪造 XFF 被网关剥离，Rust 上报真实公网 IP，无回环地址。普通客户端（不带任何 XFF/marker）同样通过；Mihomo 1.19.33 使用无 XFF/marker 的普通配置也返回 HTTP 200/200003B，带伪造 XFF 时仍报告真实 IP。临时 Tunnel/CNAME 与 Token 副本均已清理。
- Clash Verge 2.5.10 GUI 导入（2026-12-01，内核 alpha-69c1631）：通过本地测试订阅 URL（节点字段与面板下发一致）在 GUI 导入标准 XHTTP stream-up + Encryption 节点，客户端不配置网关/XFF/marker；经真实 CF 临时命名 Tunnel → node-2 网关 → Xray H2C → Rust fallback，公网出口为 node-2/REGION，200KB 私有回环请求 HTTP 200/200003B；Rust 上报客户端真实 IPv4/IPv6，无回环地址；推送记账非零。测试栈回源为自签证书 + noTLSVerify，生产仍须受信证书。测试后已删除测试订阅、临时 Tunnel/CNAME、临时 DNS Token 与节点临时目录。
- 真实 CF 大流量：50MiB 下载/上传 12s/9s；95MiB（约 100MB 十进制）下载/上传 24s/19s，均成功。100MiB（104,857,600B）下载被截断，说明实际边界接近 100MB；生产大请求体需按此限制设计并继续做 30 分钟长稳。
- Xray 配置 `xray run -test` 通过；`clients: []`、`decryption: none`、`fallbacks`、`sockopt.trustedXForwardedFor`、stream-up + H2C 均正确生成。
- 单测覆盖 PROXY v2 IPv4/IPv6 解析、非法签名/命令拒绝、回环源地址拒绝、同 IP 活跃连接放行。
- 网关加固（2026-12-01）：单测覆盖私网/CGNAT/链路本地/IPv4 映射回环拒绝、转发头剥离、marker 文件与保留头拒绝、upstream 回环校验；node-2 回环 E2E 通过，marker 未写日志，TCP 探活不再产生 WARN。

## 已知限制：Cloudflare 空闲长连接

- 在 Rust/Xray `connIdle` 均提高到 1900s 的测试栈上，经真实 CF Tunnel 的 stream-up 连接空闲 300s 失败：约 126s 时连接被上游取消（Xray 报 `INTERNAL_ERROR`/context canceled），客户端第二次收发失败。
- **2026-12-01 用户决定：接受长空闲断线后自动重连。** XHTTP stream-up 定位为浏览/短连接主传输；SSH、长连 WebSocket 等不能自动恢复的会话继续走 WS。该限制不再作为生产灰度的独立阻断项，但必须在用户文档中明示。
- 生产网络仍建议观察断线重连率；若后续需要 30 分钟完全空闲保活，再评估受控心跳。
- 本地回环 300s 空闲对照尚未单独执行；当前结论仅针对真实 Cloudflare 链路。

## 未决

- 网关的发布/安装 unit 与生产节点切换尚未执行；当前仅在测试栈验证。
- 生产四台仍为 H1 回源与默认每用户 outbound 模式；切换需按 path/节点灰度。
- Shadowrocket、UDP、H3、30 分钟连续长稳不在本 ADR 范围。
- `script/cloudflare_transform_rule.py` 与 Cloudflare Token 不再作为生产必需项；实验 Token 可撤销。
