# XHTTP 节点侧契约审计（MClash stream-up）

- 日期：2026-12-01
- 范围：hk2 生产节点：Xray 26.11.9、xhttp_gateway、cloudflared、Rust Bridge
- 方式：只读检查；未修改 Xray/网关/cloudflared、未重启、未改 Cloudflare
- 结论：当前节点实现满足 MClash stream-up 契约，无需改代码；按下列配置冻结

## 冻结契约

- Xray `xhttpSettings` 仅显式配置 `mode=stream-up`、`path=/xhttp`；`noGRPCHeader` 未设置，按 Xray 26.11.9 默认 false，必须保持 false。
- session placement 使用 Xray 默认 path；MClash UUID session 已在真实链路通过。
- `scStreamUpServerSecs` 未覆盖，使用 Xray 默认 20–80。
- `scMaxEachPostBytes` 未覆盖，默认 1MB 是 chunk 上限，不是单连接上行总上限；不得调低。
- `xPaddingBytes` 未显式覆盖；Xray 默认行为已被 MClash 真实订阅（10 个 HK 节点）接受。若后续要写死 100–1000，需改 renderer/Xray 配置并重启，另行确认。
- `clients: []`、`decryption: none`、fallback `xver=2` → Rust Bridge；Rust 唯一解密/认证/计费。
- 网关只监听 `127.0.0.1:10003`，原样转发 `Content-Type: application/grpc`/Referer，流式 body，不缓存/不设上传上限；HTTPS/H2 回源到 Xray H2C 10002。
- cloudflared ingress：`^/xhttp` → `https://127.0.0.1:10003`，`http2Origin: true`、`originServerName: hk2.wxmuma.cc.cd`、`caPool: /etc/xray/origin-ca.crt`。
- GET EOF 关闭整个 session；POST 无 Content-Length；POST response 独立 drain；GET 200 后客户端再发 POST。

## 复核证据

- Xray 26.11.9；`xray run -test` 通过；`xhttpSettings` 仅含 `mode/path`；`clients=0`、`decryption=none`、`fallbacks=[{dest:127.0.0.1:22010,xver:2}]`。
- 监听：`127.0.0.1:10002`（Xray）、`127.0.0.1:10003`（网关）、`127.0.0.1:22010`（Rust Bridge）。
- 网关 marker/证书：marker 0600、私钥 0600、CA 644；证书 CN `hk2.wxmuma.cc.cd`，到期 2027-12-01。
- 真实 CF：HK-1 经 Cloudflare 出口 hk2/HKG；Clash Verge GUI 选择 HK-1 后 HTTP 成功，Rust 记账增长。
- MClash 交接证据：HK-1..HK-10 全部 HTTP 200；95MiB（99,614,720B）上传 HTTP 200；ECH accepted；官方 Xray `noGRPCHeader=false` 成功、`true` 失败。
- Cloudflare 只读设置：`http2=on`、`long_lived_grpc=off`（未修改）；API 未返回独立 `grpc` 字段，gRPC 开关状态仍需控制台/API 确认。
- 已知边界：Cloudflare 单请求约 100MB 上限；GET 125s 无字节读超时；长连接继续走 WS。

## 未处理/待确认

- Cloudflare gRPC 设置的实际开关状态（只读 UNKNOWN，未改 Cloudflare）。
- 若要求把 padding/stream 参数显式写死，需要 Xray 配置变更与重启，未执行。
- 生产面板 headers 白名单完整补丁、MClash 私有通道 stream-up 门禁不在本节点契约范围。
