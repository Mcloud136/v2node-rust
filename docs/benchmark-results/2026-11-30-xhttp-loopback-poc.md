# XHTTP/H3 回环 PoC 第一阶段报告

- 日期：2026-11-30
- 状态：**No-Go（当前 sidecar 拓扑不得进入生产迁移评审）**
- 范围：`build-host` 非生产机回环 TCP/UDP；未配置 Cloudflare、未修改生产 DNS/Tunnel/订阅。

- 关联设计：`docs/adr/ADR-xhttp-identity-propagation.md`

## 1. 拓扑

```text
Xray test client (SOCKS5)
  -> XHTTP HTTP/1.1 loopback
  -> Xray XHTTP inbound (VLESS, single test UUID)
  -> VLESS + WebSocket + mlkem768x25519plus/native/1rtt
  -> Rust v2node-rust loopback listener
  -> local HTTP/UDP echo
```

- Xray：26.11.9，SHA-256 `e87bce586acdb9136aa5b1f1d9c8db9f1ea1d145b6d86368c7f6f662f9f6a66d`
- Rust：当前 capability 构建树，VLESS Encryption `native / 1rtt / ticket=0s`
- 单测试 UUID：仅用于回环传输验证
- 真实客户端 IP 门禁使用固定测试值 `203.0.113.7`，由 Xray WS outbound 头注入；这**不是**真实客户端 IP 提取。

## 2. 执行命令

```bash
BIN=/opt/build-target/debug \
XRAY=/opt/xray-test/xray \
MODE=packet-up \
SKIP_UDP=1 \
bash tests/xhttp_loopback_smoke.sh
```

`MODE` 分别执行 `packet-up`、`stream-up`、`stream-one`；UDP 门禁另行执行且不跳过。

## 3. 结果

| 项目 | packet-up | stream-up | stream-one |
|---|---|---|---|
| TCP GET 200,003 字节 | PASS | PASS | PASS |
| TCP POST 100,000 字节 SHA-256 | PASS | PASS | PASS |
| Rust 流量上报 | PASS | PASS | PASS |
| XFF `203.0.113.7` 进入 alive 上报 | PASS | PASS | PASS |
| UDP echo | **FAIL** | **FAIL** | **FAIL** |

UDP 失败时：

- Xray server 日志出现 `proxy/vless/inbound: received request for tcp:v1.mux.cool:0`；
- 随后出现 `common/mux: received request for udp:127.0.0.1:21014`；
- Rust 日志出现 `unsupported VLESS address type 0`；
- SOCKS5 UDP Associate 等待回包超时。

## 4. 门禁判定

| 硬门槛 | 判定 |
|---|---|
| 单测试用户传输 PoC | TCP 通过；UDP 未通过 |
| 多用户身份传播 | 未实现；当前 sidecar 使用共享 UUID |
| 真实客户端 IP 传递 | 未通过；仅验证固定 XFF 头可到达 Rust |
| 唯一流量记账点 | 单用户回环下 Rust 上报正常；sidecar 去重与撤销一致性未验证 |
| XHTTP XUDP → Rust UoT/command=2 | **未通过；Xray 走 mux/XUDP，Rust 当前不支持 mux** |

## 5. 结论与下一步

1. 当前 Xray XHTTP sidecar 不能透明替代 Rust WS 入站，至少 UDP 路径存在协议断层。
2. 在身份传播、真实 IP、唯一记账和 UDP/mux 适配完成前，不得进行 Cloudflare/H3 性能结论或生产迁移评审。
3. 下一阶段优先实现并验证以下任一路径：
   - sidecar 将 XUDP/mux 解复用为 Rust 支持的原生 VLESS UDP command=2；或
   - Rust 增加受限 mux/XUDP 适配层，并保持按原始 UUID 计费与设备限制。
4. 多用户场景必须保留原始 UUID 或使用可信身份头，不能继续共享 sidecar UUID。
5. Cloudflare Access、独立测试域名、独立 Tunnel、H1/H2/H3 矩阵、24 小时 soak 与 A/B 性能门槛均在上述门禁通过后执行。
