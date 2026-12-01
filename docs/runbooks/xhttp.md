# XHTTP 运行手册（v3.0 首版）

适用：VLESS over XHTTP 主传输、WS 人工回退。生产灰度门禁见 `docs/adr/ADR-xhttp-migration.md`。

## 拓扑

```text
客户端 --TLS/H2--> Cloudflare 边缘 --命名 Tunnel(QUIC)--> cloudflared
  --TLS/H2 回源--> 127.0.0.1:<xhttp_port> Xray XHTTP inbound（按加密策略拆分，stream-up）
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

Xray 回环配置可用脚本生成（默认 **stream-up + TLS/ALPN h2**；decryption 从文件读取，输出 0600，并在本机通过 `xray run -test`）：

```bash
sudo bash script/render-xray-config.sh \
  --xhttp-port 10002 --api-port 10085 --path /xhttp \
  --tls-cert /etc/xray/origin.crt --tls-key /etc/xray/origin.key \
  --decryption-file /etc/xray/decryption.txt \
  --out /etc/xray/config.json

# 可信真实 IP（fallback，Rust 解密/鉴权；不再使用 decryption-file）
sudo bash script/render-xray-config.sh \
  --xhttp-port 10002 --api-port 10085 --path /xhttp \
  --bridge-port 22010 --trusted-xff-marker X-Wxmuma-Edge-<random> \
  --tls-cert /etc/xray/origin.crt --tls-key /etc/xray/origin.key \
  --out /etc/xray/config.json
```

- 脚本默认 `--mode stream-up`；`--mode packet-up` 仅用于回环实验、兼容只实现 packet-up 的客户端或 H1 回源应急预案。
- 经 Cloudflare 的 stream-up 必须提供 `--tls-cert/--tls-key`，脚本会生成 `security: tls` + `alpn: ["h2"]`；缺少 TLS 时只允许本地实验。
- 可信真实 IP 模式追加 `--bridge-port <rust_bridge_port> --trusted-xff-marker <secret_header>`：脚本生成 `clients: []`、`decryption: none`、`fallbacks: [{dest, xver: 2}]` 与 `sockopt.trustedXForwardedFor`。该模式禁止同时使用 `--decryption-file`（Rust 负责解密）。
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
     "settings": {"clients": [], "decryption": "<server decryption>"},
     "streamSettings": {"network": "xhttp", "security": "tls",
       "tlsSettings": {"certificates": [{"certificateFile": "/etc/xray/origin.crt",
         "keyFile": "/etc/xray/origin.key"}], "alpn": ["h2"]},
       "xhttpSettings": {"path": "/xhttp", "mode": "stream-up"}}}
  ],
  "outbounds": [{"tag": "direct", "protocol": "freedom"}],
  "routing": {"rules": [
    {"type": "field", "inboundTag": ["api"], "outboundTag": "api"}
  ]}
}
```

- **必须有显式 API inbound 与 `inboundTag=api → outboundTag=api` 静态路由**；只写 `api.listen` 会让 `AddRule` 返回 `common: not enough information for making a decision`。
- fallback 模式不使用 API：`settings` 为 `{"clients": [], "decryption": "none", "fallbacks": [{"dest": "127.0.0.1:<bridge_port>", "xver": 2}]}`，`streamSettings.sockopt.trustedXForwardedFor` 配置 secret 标记头；Rust 节点 `bridge.fallback=true`，不启动 Xray 用户同步。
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
    service: https://127.0.0.1:<xhttp_port>
    originRequest:
      http2Origin: true
      originServerName: hk2.wxmuma.cc.cd
  - service: http_status:404
```

- Xray 侧 TLS 证书必须覆盖 `originServerName` 且被 cloudflared 信任（公共 CA，或安装 Cloudflare Origin CA 根）；不得用 `noTLSVerify` 上生产。
- 回源地址是 `127.0.0.1` 时，`originServerName` 决定 SNI/证书校验；缺失会 TLS 校验失败。

### 可信真实 IP 的 Cloudflare Transform Rule

`bridge.fallback=true` 时，Xray 只信任带 secret 标记头的 `X-Forwarded-For`。必须在 Cloudflare 边缘（按 XHTTP 主机名/路径过滤）配置一条 Modify Request Header 规则：

- 过滤示例：`http.host eq "hk2.wxmuma.cc.cd" and starts_with(http.request.uri.path, "/xhttp")`，避免影响同域名的 WS 路径。
- **Set** `X-Forwarded-For` = `cf.connecting_ip`（覆盖，不是追加）。
- **Set** `<secret marker>` = `1`；标记头名与 `--trusted-xff-marker`、Xray `sockopt.trustedXForwardedFor` 完全一致。
- 标记头名使用随机值（如 `X-Wxmuma-Edge-` + 16 hex），不写入订阅、日志或工单。

行为：

- 规则生效：客户端伪造的 XFF/标记被覆盖，Rust 收到 PROXY v2 真实 IP。
- 规则缺失/未匹配：Xray 忽略 XFF，PROXY 源地址为 `127.0.0.1`，Rust 拒绝连接（失败关闭），不会绕过设备限制。
- 标记泄露时按节点轮换，并同步更新 Cloudflare 规则与 Xray 配置。

临时验证规则可用工具管理（Token 只通过环境变量提供，不写入仓库/日志）：

```bash
export CLOUDFLARE_API_TOKEN='<Zone Transform Rules Write + Zone Read>'
export CF_ZONE_NAME='wxmuma.cc.cd'
export CF_TEST_HOST='xhttp-rule-test.wxmuma.cc.cd'
export CF_TEST_PATH='/xhttp'
export CF_MARKER='X-Wxmuma-Edge-<random>'
export CF_RULE_STATE='/tmp/wxmuma-cf-xhttp-rule.json'

python3 script/cloudflare_transform_rule.py apply
python3 script/cloudflare_transform_rule.py show
python3 script/cloudflare_transform_rule.py cleanup
```

- `apply` 只追加/更新 `ref=wxmuma_xhttp_real_ip` 的规则，保留同 phase 其他规则；过滤到测试主机 + 路径。
- `cleanup` 删除该规则；若规则集由本次创建且已空，则删除规则集。
- 先准备测试主机与 Tunnel 指向测试栈，再执行 apply；真实伪造 XFF 测试通过后立即 cleanup。
- 本地离线校验：`bash tests/cloudflare_rule_mock.sh`（不调用真实 API）。

### 真实边缘 E2E（临时 Tunnel）

`tests/cloudflare_fallback_e2e.sh` 在 Node10 测试栈上创建临时 Tunnel/CNAME、启动 TLS/H2 fallback，并用 Xray 客户端经 Cloudflare 发 stream-up 请求；退出时删除 Tunnel 与 DNS。

```bash
# Node10 测试栈：/tmp/xhttp-fb-test（musl release + Xray + mock）
cd /tmp/xhttp-fb-test
CF_HOST=xhttp-rule-test.wxmuma.cc.cd \
CF_MARKER=X-Wxmuma-Edge-<random> \
SKIP_DNS_WAIT=1 EXPECT=real \
BIN=/tmp/xhttp-fb-test XRAY=/tmp/xhttp-fb-test/xray \
bash cloudflare_fallback_e2e.sh

# 无规则时的伪造 XFF 对照：应报告伪造地址（证明必须部署规则）
SPOOF_XFF=198.51.100.9 EXPECT=spoof ... bash cloudflare_fallback_e2e.sh

# 规则生效后复跑：伪造 XFF 仍应报告真实 IP
CF_HOST=xhttp-rule-test.wxmuma.cc.cd \
CF_MARKER=X-Wxmuma-Edge-<random> \
CF_ZONE_NAME=wxmuma.cc.cd \
APPLY_RULE=1 \
CF_RULE_TOOL=/tmp/xhttp-fb-test/cloudflare_transform_rule.py \
SPOOF_XFF=198.51.100.9 EXPECT=real \
BIN=/tmp/xhttp-fb-test XRAY=/tmp/xhttp-fb-test/xray \
bash cloudflare_fallback_e2e.sh
```

- `APPLY_RULE=1` 要求 `CF_TOKEN_FILE` 同时具备 Zone DNS Edit 与 Transform Rules Edit；脚本退出时清理规则、Tunnel 与 DNS。
- `CF_RULE_TOOL` 在 Node10 可指向 `/tmp/xhttp-fb-test/cloudflare_transform_rule.py`。
- `cfat_` 前缀的新 Token 可能不支持 `/user/tokens/verify`（返回 401）；工具会回退到 Zone 查询。Token 必须属于拥有 `wxmuma.cc.cd` 的账户（`Wxmuma@qq.com's Account`），仅覆盖 `wxmuma.cn` 的 Token 无法用于该 Zone。
- `CLIENT=mihomo` 时脚本只起测试栈/Tunnel，输出 `/mihomo.yaml` 与 done 文件路径，供本地 Mihomo 经 CF 连接；客户端完成后 `touch` done，脚本断言真实 IP 并清理。需传 `EXPECT_IP=<本地公网 IPv4>`。
- 大流量：`SOAK_MB=50`（或 `95`）会在同一临时 Tunnel 上跑下载/上传；95MiB 通过，100MiB（104,857,600B）下载被截断，生产按接近 100MB 限制处理。

- 脚本用 Cloudflare 边缘 IP + SNI/Host 连接，绕开本机 DNS 传播延迟；CNAME 仍由 API 创建并清理。
- 需要 `/tmp/cf-token-test`（Zone DNS Edit）与 `/tmp/cf-zone-test`；测试后删除。
- 当前 Node10 内嵌 Argo Token 只有 Tunnel/DNS 权限，不能读写 Transform Rules；规则测试需要单独的 Zone Transform Rules Token。
- 不要在 XHTTP 切流时改动 WS ingress；回滚只需撤掉 XHTTP 规则。
- **Quick Tunnel 不能用于验收**：其 Worker 会缓冲流式响应（最小 SSE 8s 0 字节），XHTTP packet-up/stream-up 客户端会超时。必须使用独立测试域名 + 命名 Tunnel。
- Access/WAF/Cache Bypass 需在命名 Tunnel 上单独验证；不得为 stream-up 打开 gRPC 后仍宣称 Access 有效。

## 已知限制

- 设备数：默认模式 Bridge 只看到 sidecar 回环地址，**不执行 IP 设备数限制，也不上报在线 IP**。`bridge.fallback=true` + Cloudflare 规则生效时，Rust 用 PROXY v2 真实 IP 恢复设备限制与在线 IP；标记缺失时拒绝回环来源。不得把 `127.0.0.1` 当作真实设备 IP。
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
# 渲染配置（默认 stream-up + TLS/ALPN h2）
sudo bash script/render-xray-config.sh \
  --tls-cert /etc/xray/origin.crt --tls-key /etc/xray/origin.key \
  --decryption-file /etc/xray/decryption.txt --out /etc/xray/config.json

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
| 在线 IP 全是 127.0.0.1 / 设备限制失效 | 节点未开 `bridge.fallback`，或 Cloudflare 规则未覆盖 XFF/标记；检查 Xray `trustedXForwardedFor` 与规则标记头名一致。Rust 会拒绝回环 PROXY 源 |
| fallback 模式全部连接失败 | 检查 Xray `fallbacks.dest` 是否指向 Rust `bridge.port`、`xver` 是否为 2、Rust 是否 `bridge.fallback=true`；缺 PROXY 头会被拒绝 |
| 运行中切换 network/fallback 未生效 | 这是有意的安全限制：日志出现 `network or bridge.fallback change requires restarting v2node-rust`，重启服务后应用新配置 |
| 加密用户 fallback 握手失败 | Xray 必须 `decryption: none`，由 Rust 解密；不要同时配置 `--decryption-file` |
| 长连接空闲约 2 分钟后断开 | 真实 CF 边缘空闲取消；长空闲会话继续 WS，或等待受控心跳方案。不要误判为 Rust 鉴权失败 |
| 加密用户被拒 | 检查 inbound `decryption` 与客户端 `encryption` 是否同一入口、同一参数；不得改 `none` 绕过 |

## 回滚

1. 停止 XHTTP 下发或 `xray-xhttp`/`cloudflared-xhttp`；WS 服务不受影响。
2. 面板/订阅继续保留 WS 条目；用户手动切回 WS。
3. 不删除 WS、不改 UUID/密钥/账本。
4. 保留 Xray/cloudflared 配置与日志摘要，记录失败现象与时间线。

## 安全

- 不把 Xray/Bridge/API 绑定到非回环；Bridge 只接受回环。
- 回源 TLS 使用真实证书/受信 CA；生产禁止 `noTLSVerify`。
- 真实 IP 标记头按节点随机生成并保密；只由 Cloudflare 边缘规则覆盖设置，不写入订阅/日志。
- 不记录 UUID 列表、订阅 URL、加密密钥或完整配置到日志/工单。
- 固定版本 + SHA-256；禁止追随 `main`。
- `LimitCORE=0`；不要重新开启 core dump。
- 生产配置修改需单独授权；本手册不授权灰度。
