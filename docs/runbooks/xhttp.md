# XHTTP 运行手册（v3.0 首版）

适用：VLESS over XHTTP 主传输、WS 人工回退。生产灰度门禁见 `docs/adr/ADR-xhttp-migration.md`。

## 拓扑

```text
客户端 --TLS/H2--> Cloudflare 边缘 --命名 Tunnel(QUIC)--> cloudflared
  --TLS/H2 回源--> 127.0.0.1:<gateway_port> xhttp_gateway（读取 CF-Connecting-IP，重写 XFF）
  --H2C--> 127.0.0.1:<xhttp_port> Xray XHTTP inbound（stream-up）
  --> Xray user:<id> --> 每用户 VLESS outbound（原 UUID + 节点加密）
  --> 127.0.0.1:<bridge_port> Rust VLESS Bridge（唯一鉴权/记账/限流/撤销）
  --> 目标网络
```

- Xray、网关、Bridge、API 只绑定回环；公网只暴露 Cloudflare。
- WS 入口、订阅与能力令牌保持不变；不做自动切换。

## 组件与固定版本

| 组件 | 版本 | 安装 |
|---|---|---|
| Xray-core | 26.11.9 | `install.sh --with-xray`（SHA-256 校验，apt 包不保证） |
| cloudflared | 2026.11.2 | `install.sh --with-cloudflared`（SHA-256 校验） |
| v2node-rust | 当前发布版 | 原有安装流程 |
| xhttp_gateway | 与 v2node-rust 同版本 | 同一 release 产物，独立 unit（仅 XHTTP 真实 IP 节点） |

独立 unit：`xray-xhttp.service`、`cloudflared-xhttp.service`、`xhttp-gateway.service`，不覆盖生产 `cloudflared.service`。三者均 `LimitCORE=0`。

安装示例：

```bash
bash install.sh --api-host https://panel.example/ --node-id 10 --api-key <key> \
  --with-xray --with-cloudflared --with-gateway
```

unit 只有在对应配置存在且 Xray `run -test` 通过时才自动启动；否则只安装并告警。`--with-gateway` 安装 `xhttp_gateway` 二进制与 `xhttp-gateway.service`；证书、私钥和 marker 存在且 `xray-xhttp` 已运行时才启动，否则只安装并告警。

Xray 回环配置可用脚本生成（默认 **stream-up + TLS/ALPN h2**；decryption 从文件读取，输出 0600，并在本机通过 `xray run -test`）：

```bash
sudo bash script/render-xray-config.sh \
  --xhttp-port 10002 --api-port 10085 --path /xhttp \
  --tls-cert /etc/xray/origin.crt --tls-key /etc/xray/origin.key \
  --decryption-file /etc/xray/decryption.txt \
  --out /etc/xray/config.json

# 可信真实 IP（网关模式：Xray H2C，网关终止 TLS）
sudo bash script/render-xray-config.sh \
  --xhttp-port 10002 --bridge-port 22010 --gateway \
  --trusted-xff-marker X-Wxmuma-Edge-Trusted \
  --out /etc/xray/config.json

# 网关（cloudflared 回源目标）
/usr/local/v2node/xhttp_gateway \
  --listen 127.0.0.1:10003 --upstream 127.0.0.1:10002 \
  --cert /etc/xray/origin.crt --key /etc/xray/origin.key \
  --marker-file /etc/xray/gateway-marker
```

- 脚本默认 `--mode stream-up`；`--mode packet-up` 仅用于回环实验、兼容只实现 packet-up 的客户端或 H1 回源应急预案。
- 网关模式 `--gateway --bridge-port ... --trusted-xff-marker X-Wxmuma-Edge-Trusted`：Xray 只监听 H2C；TLS 由 `xhttp_gateway` 终止，cloudflared 回源 `https://127.0.0.1:<gateway_port>`。
- 示例 marker 为固定测试值；生产按节点随机生成，写入 `/etc/xray/gateway-marker`（0600），并让 Xray `trustedXForwardedFor` 使用同一头名。`--marker` 仅用于测试，避免出现在进程参数中。
- 非网关模式仍可提供 `--tls-cert/--tls-key` 让 Xray 直接终止 TLS；该模式没有可信真实 IP（只看到回环），仅用于兼容/实验。
- 可信真实 IP 模式禁止同时使用 `--decryption-file`（Rust 负责解密）。
- 脚本只生成单个加密策略的 inbound；默认模式的加密/非加密用户必须分别生成不同端口/path 的配置。
- `decryption.txt` 是服务端密钥，权限必须是 0600，不能进日志/工单。
- 脚本强制 XHTTP/API 仅监听 `127.0.0.1`。

## 面板节点配置

```json
{
  "network": "xhttp",
  "network_settings": {
    "path": "/xhttp",
    "mode": "stream-up",
    "bridge": {"port": 22010, "fallback": true},
    "xray": {"api_endpoint": "http://127.0.0.1:22100", "inbound_tag": "xhttp-in"}
  },
  "encryption": "mlkem768x25519plus",
  "encryption_settings": {"mode": "native", "rtt": "1rtt", "password": "<public key>"}
}
```

- `mode` 默认/主路线为 `stream-up`；`packet-up` 仅用于实验、兼容只实现 packet-up 的客户端或 H1 回源应急。
- `bridge.fallback=true` 启用可信真实 IP 模式：Xray 不做用户认证/同步，fallback + PROXY v2 把真实 IP 和完整 VLESS 流交给 Rust；`xray` 段可省略。默认 `false` 保留每用户 outbound 模式。运行中切换 `network` 或 `bridge.fallback` 会被拒绝，必须重启 v2node-rust（启动时决定是否连接 Xray API）。
- 面板按客户端能力下发 XHTTP：`mihomo/<version>` ≥ 1.19.23、`clash-verge/v<version>` ≥ 2.5.10（内置 Mihomo 1.19.33）或显式 `X-Mclash-Transport: xhttp`；旧版/未知客户端继续拿 WS，避免收到无法解析的节点。
- 私有 MClash 通道当前只收 `mode=packet-up` 的 XHTTP；stream-up 节点不下发。
- `bridge.port` 必须非零且只监听回环。
- Node10（hk2）glibc 较旧，必须使用 `x86_64-unknown-linux-musl` 静态 release；gnu 构建会报 `GLIBC_2.32/2.33/2.34 not found`。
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
     "settings": {"clients": [], "decryption": "none",
       "fallbacks": [{"dest": "127.0.0.1:22010", "xver": 2}]},
     "streamSettings": {"network": "xhttp", "security": "none",
       "sockopt": {"trustedXForwardedFor": ["X-Wxmuma-Edge-Trusted"]},
       "xhttpSettings": {"path": "/xhttp", "mode": "stream-up"}}}
  ],
  "outbounds": [{"tag": "direct", "protocol": "freedom"}],
  "routing": {"rules": [
    {"type": "field", "inboundTag": ["api"], "outboundTag": "api"}
  ]}
}
```

- **必须有显式 API inbound 与 `inboundTag=api → outboundTag=api` 静态路由**；只写 `api.listen` 会让 `AddRule` 返回 `common: not enough information for making a decision`。
- fallback 模式不使用 API：`settings` 为 `{"clients": [], "decryption": "none", "fallbacks": [{"dest": "127.0.0.1:<bridge_port>", "xver": 2}]}`，`streamSettings.sockopt.trustedXForwardedFor` 配置网关写入的 marker；Rust 节点 `bridge.fallback=true`，不启动 Xray 用户同步。Xray 只监听 H2C，TLS 由 `xhttp_gateway` 终止。
- 每用户 outbound/routing/inbound user 由 Rust gRPC 同步；不要手工维护成第二份用户表。
- Xray 重启会清空 API 创建的对象；Rust 在下一轮 poll 以计数不一致检测并全量重放（5,000 用户约 16s）。
- Xray 不配置 Stats/API 上报到面板。

## Cloudflare 配置要点

- 生产四台均为配置文件启动，ingress 为 `http://127.0.0.1:10001`（Node 30 为 `10004`），未设置 `http2Origin`，即 H1 明文回源；`protocol: auto` 只影响隧道传输。
- **stream-up 必须使用 TLS/H2 回源**。现有 ingress 仅匹配 `^/cdn-api$`；新增 XHTTP 时使用独立 path + HTTPS 回源，例如：

```yaml
ingress:
  - hostname: hk2.wxmuma.cc.cd
    path: ^/cdn-api$
    service: http://127.0.0.1:10001
  - hostname: hk2.wxmuma.cc.cd
    path: ^/xhttp
    service: https://127.0.0.1:10003
    originRequest:
      http2Origin: true
      originServerName: hk2.wxmuma.cc.cd
  - service: http_status:404
```

- Xray/网关侧 TLS 证书必须覆盖 `originServerName` 且被 cloudflared 信任（公共 CA，或安装 Cloudflare Origin CA 根）；不得用 `noTLSVerify` 上生产。
- 回源地址是 `127.0.0.1` 时，`originServerName` 决定 SNI/证书校验；缺失会 TLS 校验失败。
- `service` 端口是 **gateway_port**（默认示例 10003），不是 Xray h2c 端口；Xray 只接受网关的 H2C。

### 可信真实 IP：本地 H2 网关

Cloudflare 不允许 Transform Rule 对 `X-Forwarded-For` 执行 `set`/`add`（API 20087），只 remove 也不会产生真实 IP；Worker 子请求中的 XFF 同样被剥离。因此生产采用本地 `xhttp_gateway`：

- cloudflared 回源 `https://127.0.0.1:<gateway_port>`；网关终止 TLS/H2。
- 网关读取 Cloudflare 覆盖写入的 `CF-Connecting-IP`，删除客户端 XFF/CF-Connecting-IP/Forwarded/X-Real-IP/True-Client-IP/X-Client-IP，重写可信 XFF 与 marker。
- 网关以 H2C 转发到 Xray；Xray 只监听回环。网关启动时强制 `--upstream` 为回环字面量，marker 不得是 Host、逐跳头或上述转发头。
- `CF-Connecting-IP` 缺失、非法、非公网（私网/CGNAT/链路本地/组播/广播）或回环（含 IPv4 映射回环）时网关返回 502，Rust 不会收到不可信 PROXY 源。
- 上游连接超时 5s；TCP 探活造成的 TLS EOF 只记 debug，不再产生误导性的 WARN。

```bash
# 网关 unit 的核心命令
ExecStart=/usr/local/v2node/xhttp_gateway \
  --listen 127.0.0.1:10003 --upstream 127.0.0.1:10002 \
  --cert /etc/xray/origin.crt --key /etc/xray/origin.key \
  --marker-file /etc/xray/gateway-marker
```

- 网关只监听回环；公网只暴露 Cloudflare。
- Xray `sockopt.trustedXForwardedFor` 只信任网关 marker，客户端无法直接伪造。
- `script/cloudflare_transform_rule.py` 仅作为 Cloudflare 头改写实验工具；XFF 不可写，不作为生产路径。

### 真实边缘 E2E（临时 Tunnel）

`tests/cloudflare_fallback_e2e.sh` 在 Node10 测试栈上创建临时 Tunnel/CNAME、启动网关 + Xray H2C + Rust fallback，并用 Xray 客户端经 Cloudflare 发 stream-up 请求；退出时删除 Tunnel 与 DNS。

```bash
# Node10 测试栈：/tmp/xhttp-fb-test（musl release + Xray + gateway + mock）
cd /tmp/xhttp-fb-test
CF_HOST=xhttp-rule-test.wxmuma.cc.cd \
CF_MARKER=unused \
USE_GATEWAY=1 \
SPOOF_XFF=198.51.100.9 EXPECT=real \
SKIP_DNS_WAIT=1 \
CF_DNS_TOKEN_FILE=/tmp/cf-dns-token CF_ZONE_FILE=/tmp/cf-zone-test \
BIN=/tmp/xhttp-fb-test XRAY=/tmp/xhttp-fb-test/xray \
bash cloudflare_fallback_e2e.sh
```

- `USE_GATEWAY=1` 时 cloudflared 回源网关，Xray 只提供 H2C；客户端伪造的 XFF 被网关剥离，Rust 应只报告真实 IP。
- 需要 `/tmp/cf-dns-token`（Zone DNS Edit）与 `/tmp/cf-zone-test`；测试后删除 Token 副本。
- 本地回环网关校验：`bash tests/xhttp_gateway_e2e.sh`。
- `script/cloudflare_transform_rule.py` 仅用于实验；Cloudflare 不允许写 XFF，不作为生产路径。
- 不要在 XHTTP 切流时改动 WS ingress；回滚只需撤掉 XHTTP 规则。
- **Quick Tunnel 不能用于验收**：其 Worker 会缓冲流式响应（最小 SSE 8s 0 字节），XHTTP packet-up/stream-up 客户端会超时。必须使用独立测试域名 + 命名 Tunnel。
- Access/WAF/Cache Bypass 需在命名 Tunnel 上单独验证；不得为 stream-up 打开 gRPC 后仍宣称 Access 有效。

## 已知限制

- 设备数：默认模式 Bridge 只看到 sidecar 回环地址，**不执行 IP 设备数限制，也不上报在线 IP**。`bridge.fallback=true` + 本地 H2 网关生效时，Rust 用 PROXY v2 真实 IP 恢复设备限制与在线 IP；网关缺失/非法 IP 时失败关闭。不得把 `127.0.0.1` 当作真实设备 IP。
- 网关只接受公网客户端 IP；WARP/CGNAT/私网/链路本地客户端会被 502 拒绝，如确有需要须单独评估。
- UDP/XUDP、H3、XMUX 高级调优不进入首版；相关用户继续 WS。
- Cloudflare 必须使用命名 Tunnel；Quick Tunnel 会缓冲流式响应，不能用于验收。
- **主路线为 stream-up + H2 回源**。HK/CF 全链路 Mihomo 实测可用（加密、Rust 鉴权/记账），10MB 下载略低于 packet-up，5MB 上传与并发明显更优。生产四台目前仍是 H1 回源；切换必须按 path/节点独立进行。
- **stream-up 的关键变量是回源协议，不是隧道 transport**：同一 QUIC 隧道下，把 XHTTP 回源改为 HTTPS/H2（Xray TLS ALPN h2 + `originRequest.http2Origin: true`）后，stream-up 实测 HTTP 200（约 2.1s），packet-up 也通过（约 1.8s）；H1 明文回源下 stream-up 30s 无数据超时。
  - 不要全局切换：WS 入口保持现有 H1；先按 path/节点独立灰度，并重测 Mihomo/MClash/Shadowrocket、Access/WAF/Cache Bypass、长连接。
- `protocol: auto/quic/http2` 只是 cloudflared↔Cloudflare 隧道传输，不改变回源 HTTP 版本；H1 回源下切换 transport 不能解决 stream-up 的请求体流式问题。
- HK/CF 全链路 packet-up vs stream-up 基准（Mihomo、H2 回源、Rust Bridge 记账）见 `docs/benchmark-results/2026-12-01-xhttp-cf-mode-comparison.md`。
- MClash 仅实现 packet-up/TLS/h2；面板只向私有 MClash 通道下发 `mode=packet-up` 的 XHTTP 节点，不下发 stream-up。MClash 未发布、非本轮门禁，继续走 WS。
- 真实 CF stream-up 空闲 300s 在约 126s 被上游取消（本地 Rust/Xray connIdle 已设 1900s）；用户已接受自动重连。stream-up 定位浏览/短连接；SSH/长连 WebSocket 等不能自动恢复的会话继续 WS。用户文档必须明示该边界。
- 大请求体：95MiB（约 100MB）双向通过；100MiB（104,857,600B）下载被截断，按接近 100MB 限制设计。

## 验证

```bash
# 渲染配置（默认 stream-up + TLS/ALPN h2；网关模式用 --gateway）
sudo bash script/render-xray-config.sh \
  --xhttp-port 10002 --bridge-port 22010 --gateway \
  --trusted-xff-marker X-Wxmuma-Edge-Trusted --out /etc/xray/config.json

# Xray 配置
xray run -test -config /etc/xray/config.json

# Rust/服务
systemctl status v2node-rust xray-xhttp cloudflared-xhttp
journalctl -u v2node-rust -u xray-xhttp --since '10 min ago'

# 回环双用户（构建机）
MODE=stream-up bash tests/xhttp_two_user.sh
MODE=packet-up bash tests/xhttp_two_user.sh   # 兼容/实验

# 可信真实 IP（stream-up fallback + 设备限制/失败关闭）
bash tests/xhttp_real_ip.sh

# 规模
LEVELS="100 1000 5000" bash tests/xhttp_scale.sh
LEVELS=5000 RESTART=1 bash tests/xhttp_scale.sh

# fallback 规模（无每用户 Xray 对象）
LEVELS="100 1000 5000" bash tests/xhttp_fallback_scale.sh
```

客户端验证至少覆盖：Clash Verge/Mihomo 的 stream-up（含 encryption）成功、错误 encryption 失败、TCP 上下行、撤销后新连接失败、已建立连接被关闭、WS 节点仍可用。MClash 暂不作为门禁；其只实现 packet-up。

Clash Verge GUI 导入已实测（2026-12-01）：在 GUI 中导入本地测试订阅里的标准 XHTTP stream-up 节点后可直接选中并上网，客户端不需要配置网关、XFF 或 marker；经真实 CF 临时 Tunnel + hk2 fallback 链路验证通过，测试后临时 CF/节点资源已清理。

网关对客户端透明：Clash Verge/Mihomo 只需导入含 XHTTP stream-up 节点的订阅，不需要配置网关、XFF 或 marker；普通客户端不带这些头也能通过（网关读取 CF-Connecting-IP）。旧版/未知客户端继续拿 WS。

fallback 模式的客户端测试可由测试客户端注入 `X-Forwarded-For` 与 secret 标记头；生产不得由客户端注入，必须由 Cloudflare 规则覆盖。

## 排障

| 现象 | 检查 |
|---|---|
| `mlkem: invalid encapsulation key length` | gRPC outbound Account 必须发送解析后的 key + XorMode/Seconds/Padding；不要发完整 `mlkem...` 串 |
| `not enough information for making a decision` | 缺少显式 API inbound 或静态 API 路由 |
| Xray 重启后全部用户失效 | 查 Rust 日志 `xray inbound user set differs; rebuilding`；计数检测应在 2s 内触发 |
| 用户撤销后旧连接不断 | 确认面板 etag 已更新、Rust 收到用户列表删除；实测活动会话约 2.7s 关闭 |
| 客户端经 CF 超时 | 先确认是命名 Tunnel；Quick Tunnel 会缓冲 SSE/XHTTP 流式响应，不是协议问题 |
| stream-up 经 CF 30s 无数据 | 回源是否仍为 H1；检查 Xray `security: tls` + `alpn: ["h2"]`、ingress `https://` + `http2Origin: true` + `originServerName`、证书是否覆盖该域名且被 cloudflared 信任；切换隧道 transport 无效 |
| 在线 IP 全是 127.0.0.1 / 设备限制失效 | 节点未开 `bridge.fallback`，或 Cloudflare 规则未覆盖 XFF/标记；检查 Xray `trustedXForwardedFor` 与网关 marker 一致。Rust 会拒绝回环 PROXY 源 |
| 网关 502 / `missing or invalid CF-Connecting-IP` | 请求未经 Cloudflare 或源 IP 非公网；不要直连网关；检查 cloudflared 回源与 CF 边缘 |
| 日志出现 `gateway TLS handshake closed` | TCP 探活正常，debug 级别；只有 `handshake failed` 才需检查 TLS/证书 |
| fallback 模式全部连接失败 | 检查 Xray `fallbacks.dest` 是否指向 Rust `bridge.port`、`xver` 是否为 2、Rust 是否 `bridge.fallback=true`；缺 PROXY 头会被拒绝 |
| 运行中切换 network/fallback 未生效 | 这是有意的安全限制：日志出现 `network or bridge.fallback change requires restarting v2node-rust`，重启服务后应用新配置 |
| 加密用户 fallback 握手失败 | Xray 必须 `decryption: none`，由 Rust 解密；不要同时配置 `--decryption-file` |
| 长连接空闲约 2 分钟后断开 | 真实 CF 边缘空闲取消；长空闲会话继续 WS，或等待受控心跳方案。不要误判为 Rust 鉴权失败 |
| 加密用户被拒 | 检查 inbound `decryption` 与客户端 `encryption` 是否同一入口、同一参数；不得改 `none` 绕过 |

## 2026-12-01 hk2 / HK-* 生产灰度（临时）

- 范围：面板 `Node10/HK-1` 及其子节点 `HK-2..HK-10` 切到 XHTTP stream-up；`香港-1..香港-10`（hk1）继续 WS。
- hk2：新 `v2node-rust` 以 bridge/fallback 运行；`xray-xhttp` H2C 10002、`xhttp-gateway` 10003；cloudflared ingress 增加 `^/xhttp` -> `https://127.0.0.1:10003`（`http2Origin: true`、`originServerName: hk2.wxmuma.cc.cd`、`caPool: /etc/xray/origin-ca.crt`）。原 WS `^/cdn-api$` ingress 保留，但 hk2 当前无 WS listener；旧缓存中的 HK-2..10 WS 条目需刷新订阅。
- TLS：临时使用本机 CA + cloudflared `caPool`（不是 `noTLSVerify`）；生产推广前必须换 Cloudflare Origin CA 或公共 CA。
- 面板 Node10/子节点：`network=xhttp`、`path=/xhttp`、`mode=stream-up`、`bridge.port=22010`、`bridge.fallback=true`；从该节点移除 `capability`（XHTTP 不支持能力令牌）。
- 生产面板只临时部署了 UA 门禁补丁（`ClientController`）；headers 白名单补丁尚未部署，生产 Clash 渲染当前不输出 `network_settings.headers`。
- 实测：Clash Verge 2.5.10 GUI 选择 HK-1，经真实 CF 出口为 hk2/HKG，测试用户记账增长；2.4.3 UA 不下发 XHTTP。
- 回滚备份：hk2 `/root/v2node-rust.bak-xhttp-20261201-1720`、`/root/cloudflared.config.yml.bak-xhttp-20261201-1720`、`/root/v2node-config.bak-xhttp-20261201-1720`；面板 `/root/node10-xhttp-bak-20261201-1720.json`、`/root/node11-19-xhttp-bak-20261201-1720.json`、`/root/ClientController.php.bak-xhttp-20261201-1730`。回滚需恢复面板节点行、cloudflared 配置和旧二进制，停止 `xray-xhttp`/`xhttp-gateway` 后重启 v2node-rust。

## 回滚

1. 停止 XHTTP 下发或 `xray-xhttp`/`cloudflared-xhttp`；WS 服务不受影响。
2. 面板/订阅继续保留 WS 条目；用户手动切回 WS。
3. 不删除 WS、不改 UUID/密钥/账本。
4. 保留 Xray/cloudflared 配置与日志摘要，记录失败现象与时间线。

## 安全

- 不把 Xray/Bridge/API 绑定到非回环；Bridge 只接受回环。
- 回源 TLS 使用真实证书/受信 CA；生产禁止 `noTLSVerify`。
- 真实 IP 标记头按节点随机生成并保密；由网关写入，不写入订阅/日志/进程参数。`/etc/xray/gateway-marker` 权限 0600，内容与 Xray `trustedXForwardedFor` 一致。
- 不记录 UUID 列表、订阅 URL、加密密钥或完整配置到日志/工单。
- 固定版本 + SHA-256；禁止追随 `main`。
- `LimitCORE=0`；不要重新开启 core dump。
- 生产配置修改需单独授权；本手册不授权灰度。
