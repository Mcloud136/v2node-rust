# XHTTP 节点侧契约审计（MClash stream-up）

- 日期：2026-12-01
- 范围：node-2 生产节点：Xray 26.11.9、xhttp_gateway、cloudflared、Rust Bridge
- 方式：只读检查；未修改 Xray/网关/cloudflared、未重启、未改 Cloudflare
- 结论：当前节点实现满足 MClash stream-up 契约，无需改代码；按下列配置冻结

## 冻结契约

- Xray `xhttpSettings` 仅显式配置 `mode=stream-up`、`path=/xhttp`；`noGRPCHeader` 未设置，按 Xray 26.11.9 默认 false，必须保持 false。
- session placement 使用 Xray 默认 path；MClash UUID session 已在真实链路通过。
- `scStreamUpServerSecs` 未覆盖，使用 Xray 默认 20–80。
- `scMaxEachPostBytes` 未覆盖，默认 1MB 是 chunk 上限，不是单连接上行总上限；不得调低。
- `xPaddingBytes` 未显式覆盖；Xray 默认行为已被 MClash 真实订阅（10 个测试节点）接受。若后续要写死 100–1000，需改 renderer/Xray 配置并重启，另行确认。
- `clients: []`、`decryption: none`、fallback `xver=2` → Rust Bridge；Rust 唯一解密/认证/计费。
- 网关只监听 `127.0.0.1:10003`，原样转发 `Content-Type: application/grpc`/Referer，流式 body，不缓存/不设上传上限；HTTPS/H2 回源到 Xray H2C 10002。
- cloudflared ingress：`^/xhttp` → `https://127.0.0.1:10003`，`http2Origin: true`、`originServerName: node2.example.com`、`caPool: /etc/xray/origin-ca.crt`。
- GET EOF 关闭整个 session；POST 无 Content-Length；POST response 独立 drain；GET 200 后客户端再发 POST。

## 复核证据

- Xray 26.11.9；`xray run -test` 通过；`xhttpSettings` 仅含 `mode/path`；`clients=0`、`decryption=none`、`fallbacks=[{dest:127.0.0.1:22010,xver:2}]`。
- 监听：`127.0.0.1:10002`（Xray）、`127.0.0.1:10003`（网关）、`127.0.0.1:22010`（Rust Bridge）。
- 网关 marker/证书：marker 0600、私钥 0600、CA 644；证书 CN `node2.example.com`，到期 2027-12-01。
- 真实 CF：Node-1 经 Cloudflare 出口 node-2/REGION；Clash Verge GUI 选择 Node-1 后 HTTP 成功，Rust 记账增长。
- WS 生产回退：临时测试用户经生产面板“Node-1”WS 节点，用 Xray 26.11.9 客户端访问 `https://www.cloudflare.com/cdn-cgi/trace`，出口 `203.0.113.10/REGION`；测试用户和客户端配置已删除。说明 node-2 XHTTP 切换未影响 node-1 WS。
- MClash 交接证据：Node-1..Node-10 全部 HTTP 200；95MiB（99,614,720B）上传 HTTP 200；ECH accepted；官方 Xray `noGRPCHeader=false` 成功、`true` 失败。
- Cloudflare 只读设置：Zone 为 Free；`http2=on`、`http3=on`、`cache_level=aggressive`、`browser_cache_ttl=14400`、`security_level=medium`、`long_lived_grpc=off`（未修改）；API 未返回独立 `grpc` 字段，gRPC 开关状态仍需控制台/API 确认。`long_lived_grpc=off` 与 MClash 交接的“gRPC 开关保持开启”存在口径差异，但当前真实 MClash 链路 200/95MiB 已通过，暂不修改 Cloudflare。
- 已知边界：Cloudflare 单请求约 100MB 上限；GET 125s 无字节读超时；长连接继续走 WS。
- Cache/边缘只读复核：对 `/xhttp/audit-<ts>` 经真实 CF H2 请求返回 `HTTP/2 400`、`cf-cache-status: DYNAMIC`，未命中缓存；Zone `cache_level=aggressive` 未缓存该 XHTTP 路径。
- Access 只读复核：账户 Access apps 数量为 0；当前 XHTTP 不具备 Access 层保护，不能宣称 Access 已覆盖 GET/POST。
- WAF/规则只读复核：Cloudflare Rulesets 中 `http_request_firewall_custom`、`http_ratelimit`、`http_request_cache_settings`、`http_request_origin` 的 zone default 规则均为 0 条；Managed Free/Traffic 规则也未列出自定义规则。未发现会误伤 XHTTP 的自定义 WAF/速率/缓存规则；Managed WAF 全量验证仍未做。
- 旧版 `/firewall/rules`、`/rate_limits` API 返回 403（Token 权限不足），但 Rulesets API 已显示对应规则集为空；不据此宣称 WAF 全量通过。

## 回滚资产完整性（只读检查，未执行回滚）

- node-2 旧 Rust 二进制可执行（`v2node-rust 0.2.0`）。
- Xray 备份配置复制为 `.json` 后 `xray run -test` 通过；原文件无扩展名导致 Xray 无法识别格式，演练时需以 `.json` 传入。
- cloudflared 备份 YAML 可解析，ingress 2 条。
- 面板 Node-10/11–19 JSON 备份可解析；ClientController 备份 `php -l` 通过。
- 实际生产回退演练仍未执行，需要维护窗口。

## 未处理/待确认

- Cloudflare gRPC 设置的实际开关状态（只读 UNKNOWN，未改 Cloudflare）。
- 若要求把 padding/stream 参数显式写死，需要 Xray 配置变更与重启，未执行。
- 生产面板 headers 白名单完整补丁、MClash 私有通道 stream-up 门禁不在本节点契约范围。
