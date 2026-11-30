# XHTTP 运行手册（v3.0 首版）

适用：VLESS over XHTTP 主传输、WS 人工回退。生产灰度门禁见 `docs/adr/ADR-xhttp-migration.md`。

## 拓扑

```text
客户端 --TLS/H2--> Cloudflare 边缘 --命名 Tunnel(H1 明文回源)--> cloudflared
  --> 127.0.0.1:<xhttp_port> Xray XHTTP inbound（按加密策略拆分）
  --> Xray user:<id> --> 每用户 VLESS outbound（原 UUID + 节点加密）
  --> 127.0.0.1:<bridge_port> Rust VLESS Bridge（唯一鉴权/记账/限流/撤销）
  --> 目标网络
```

- Xray、Bridge、API 只绑定回环；公网只暴露 Cloudflare。
- WS 入口、订阅与能力令牌保持不变；不做自动切换。

## 组件与固定版本

| 组件 | 版本 | 安装 |
|---|---|---|
| Xray-core | 26.11.9 | `install.sh --with-xray`（SHA-256 校验，apt 包不保证） |
| cloudflared | 2026.11.2 | `install.sh --with-cloudflared`（SHA-256 校验） |
| v2node-rust | 当前发布版 | 原有安装流程 |

独立 unit：`xray-xhttp.service`、`cloudflared-xhttp.service`，不覆盖生产 `cloudflared.service`。三者均 `LimitCORE=0`。

安装示例：

```bash
bash install.sh --api-host https://panel.example/ --node-id 10 --api-key <key> \
  --with-xray --with-cloudflared
```

unit 只有在对应配置存在且 Xray `run -test` 通过时才自动启动；否则只安装并告警。

Xray 回环配置可用脚本生成（decryption 从文件读取，输出 0600，并在本机通过 `xray run -test`）：

```bash
sudo bash script/render-xray-config.sh \
  --xhttp-port 10002 --api-port 10085 --path /xhttp \
  --decryption-file /etc/xray/decryption.txt \
  --out /etc/xray/config.json
```

- 脚本只生成单个加密策略的 inbound；加密/非加密用户必须分别生成不同端口/path 的配置。
- `decryption.txt` 是服务端密钥，权限必须是 0600，不能进日志/工单。
- 脚本禁止非 `packet-up` 模式，并强制 XHTTP/API 仅监听 `127.0.0.1`。

## 面板节点配置

```json
{
  "network": "xhttp",
  "network_settings": {
    "path": "/xhttp",
    "bridge": {"port": 22010},
    "xray": {"api_endpoint": "http://127.0.0.1:22100", "inbound_tag": "xhttp-in"}
  },
  "encryption": "mlkem768x25519plus",
  "encryption_settings": {"mode": "native", "rtt": "1rtt", "password": "<public key>"}
}
```

- `bridge.port` 必须非零且只监听回环。
- XHTTP 节点不启用能力令牌；能力令牌继续只用于 WS。
- 加密/非加密用户必须落在不同 XHTTP inbound/path；`decryption: none` 不是兼容开关。
- 同一 Xray inbound 内不要配置 Rust 不管理的静态用户；重启/对账以面板用户集为准。

## Xray sidecar 配置要点

```json
{
  "api": {"tag": "api", "services": ["HandlerService", "RoutingService"]},
  "inbounds": [
    {"tag": "api", "listen": "127.0.0.1", "port": 22100, "protocol": "tunnel",
     "settings": {"rewriteAddress": "127.0.0.1"}},
    {"tag": "xhttp-in", "listen": "127.0.0.1", "port": 22011, "protocol": "vless",
     "settings": {"clients": [], "decryption": "<server decryption>"},
     "streamSettings": {"network": "xhttp", "security": "none",
       "xhttpSettings": {"path": "/xhttp", "mode": "packet-up"}}}
  ],
  "outbounds": [{"tag": "direct", "protocol": "freedom"}],
  "routing": {"rules": [
    {"type": "field", "inboundTag": ["api"], "outboundTag": "api"}
  ]}
}
```

- **必须有显式 API inbound 与 `inboundTag=api → outboundTag=api` 静态路由**；只写 `api.listen` 会让 `AddRule` 返回 `common: not enough information for making a decision`。
- 每用户 outbound/routing/inbound user 由 Rust gRPC 同步；不要手工维护成第二份用户表。
- Xray 重启会清空 API 创建的对象；Rust 在下一轮 poll 以计数不一致检测并全量重放（5,000 用户约 16s）。
- Xray 不配置 Stats/API 上报到面板。

## Cloudflare 配置要点

- 生产四台均为配置文件启动，ingress 为 `http://127.0.0.1:10001`（Node 30 为 `10004`），未设置 `http2Origin`，即 H1 明文回源；`protocol: auto` 只影响隧道传输。
- 现有 ingress 仅匹配 `^/cdn-api$`；XHTTP 需要新增 path 规则，例如：

```yaml
ingress:
  - hostname: hk2.wxmuma.cc.cd
    path: ^/cdn-api$
    service: http://127.0.0.1:10001
  - hostname: hk2.wxmuma.cc.cd
    path: ^/xhttp
    service: http://127.0.0.1:<xhttp_port>
  - service: http_status:404
```

- 不要在 XHTTP 切流时改动 WS ingress；回滚只需撤掉 XHTTP 规则。
- **Quick Tunnel 不能用于验收**：其 Worker 会缓冲流式响应（最小 SSE 8s 0 字节），XHTTP packet-up/stream-up 客户端会超时。必须使用独立测试域名 + 命名 Tunnel。
- Access/WAF/Cache Bypass 需在命名 Tunnel 上单独验证；不得为 stream-up 打开 gRPC 后仍宣称 Access 有效。

## 已知限制

- 设备数：Bridge 只看到 sidecar 回环地址，首版**不执行 IP 设备数限制，也不上报在线 IP**；不得把 `127.0.0.1` 当作真实设备 IP。生产灰度前必须决定“可信真实 IP”或“并发会话数”语义。
- UDP/XUDP、H3、XMUX 高级调优不进入首版；相关用户继续 WS。
- Cloudflare 必须使用命名 Tunnel；Quick Tunnel 会缓冲流式响应，不能用于验收。
- 首版 CF 只下发 packet-up。命名 Tunnel + H1 明文回源实测 packet-up 在 Xray 客户端、Mihomo、MClash 均通过；stream-up 30s 无数据超时。
- **stream-up 的关键变量是回源协议，不是隧道 transport**：同一 QUIC 隧道下，把 XHTTP 回源改为 HTTPS/H2（Xray TLS ALPN h2 + `originRequest.http2Origin: true`）后，stream-up 实测 HTTP 200（约 2.1s），packet-up 也通过（约 1.8s）。
  - 生产若启用 H2 回源：Xray XHTTP inbound 需 TLS + ALPN h2；cloudflared ingress 使用 `https://127.0.0.1:<port>` 且 `http2Origin: true`；必须使用真实证书/受信 CA，不得用 `noTLSVerify`。
  - 不要全局切换：WS 入口保持现有 H1；先按 path/节点独立灰度，并重测 Mihomo/MClash/Shadowrocket、Access/WAF/Cache Bypass、长连接。
- `protocol: auto/quic/http2` 只是 cloudflared↔Cloudflare 隧道传输，不改变回源 HTTP 版本；H1 回源下切换 transport 不能解决 stream-up 的请求体流式问题。
- HK/CF 全链路 packet-up vs stream-up 基准（Mihomo、H2 回源、Rust Bridge 记账）见 `docs/benchmark-results/2026-12-01-xhttp-cf-mode-comparison.md`。
- MClash XHTTP 已实现 packet-up/TLS/h2，但未发布、未跑 Flutter 门禁；XHTTP+ECH 首版失败关闭。

## 验证

```bash
# Xray 配置
xray run -test -config /etc/xray/config.json

# Rust/服务
systemctl status v2node-rust xray-xhttp cloudflared-xhttp
journalctl -u v2node-rust -u xray-xhttp --since '10 min ago'

# 回环双用户（构建机）
MODE=packet-up bash tests/xhttp_two_user.sh
MODE=stream-up bash tests/xhttp_two_user.sh

# 规模
LEVELS="100 1000 5000" bash tests/xhttp_scale.sh
LEVELS=5000 RESTART=1 bash tests/xhttp_scale.sh
```

客户端验证至少覆盖：正确 encryption 成功、错误 encryption 失败、TCP 上下行、撤销后新连接失败、已建立连接被关闭、WS 节点仍可用。

## 排障

| 现象 | 检查 |
|---|---|
| `mlkem: invalid encapsulation key length` | gRPC outbound Account 必须发送解析后的 key + XorMode/Seconds/Padding；不要发完整 `mlkem...` 串 |
| `not enough information for making a decision` | 缺少显式 API inbound 或静态 API 路由 |
| Xray 重启后全部用户失效 | 查 Rust 日志 `xray inbound user set differs; rebuilding`；计数检测应在 2s 内触发 |
| 用户撤销后旧连接不断 | 确认面板 etag 已更新、Rust 收到用户列表删除；实测活动会话约 2.7s 关闭 |
| 客户端经 CF 超时 | 先确认是命名 Tunnel；Quick Tunnel 会缓冲 SSE/XHTTP 流式响应，不是协议问题 |
| 加密用户被拒 | 检查 inbound `decryption` 与客户端 `encryption` 是否同一入口、同一参数；不得改 `none` 绕过 |

## 回滚

1. 停止 XHTTP 下发或 `xray-xhttp`/`cloudflared-xhttp`；WS 服务不受影响。
2. 面板/订阅继续保留 WS 条目；用户手动切回 WS。
3. 不删除 WS、不改 UUID/密钥/账本。
4. 保留 Xray/cloudflared 配置与日志摘要，记录失败现象与时间线。

## 安全

- 不把 Xray/Bridge/API 绑定到非回环；Bridge 只接受回环。
- 不记录 UUID 列表、订阅 URL、加密密钥或完整配置到日志/工单。
- 固定版本 + SHA-256；禁止追随 `main`。
- `LimitCORE=0`；不要重新开启 core dump。
- 生产配置修改需单独授权；本手册不授权灰度。
