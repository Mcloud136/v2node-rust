# ADR：XHTTP/H3 Sidecar PoC 与原生迁移门槛

- 状态：Accepted（仅批准隔离 PoC；当前回环结果为 No-Go）
- 日期：2026-11-30
- 范围：客户端到 Cloudflare 入口的传输演进
- 决策：先做隔离 sidecar PoC；身份、记账和流式兼容未通过前，不进入生产迁移
- 第一阶段证据：`docs/benchmark-results/2026-11-30-xhttp-loopback-poc.md`
- 身份传播设计：`ADR-xhttp-identity-propagation.md`

## 背景

当前生产链路使用 VLESS over WebSocket over TLS，Cloudflare 终止外层 TLS，cloudflared 通过 Tunnel 回源到节点回环 WS。WS 建立在 TCP 上，在移动弱网、NAT 超时和 Wi-Fi/蜂窝切换场景存在队头阻塞与断连恢复上限。

XHTTP/H3 可能改善客户端到 Cloudflare Edge 的连接建立和弱网表现，但 XHTTP 不是 WS DuplexStream 的简单替换：它涉及 packet-up/down、stream-up/down、SSE、会话配对、XMUX、取消和背压。

## PoC 拓扑

```text
Xray Client
  └─ XHTTP（客户端到 Cloudflare Edge 可尝试 H3/QUIC）
       └─ Cloudflare Edge
            └─ Cloudflare Tunnel（cloudflared ↔ Cloudflare，QUIC 或 HTTP/2）
                 └─ cloudflared → 回环 Xray XHTTP Inbound
                      └─ Xray Outbound：VLESS + WS + VLESS Encryption
                           └─ 回环 Rust VLESS 服务
```

约束：

- 独立测试节点、独立域名、独立 path、独立测试用户。
- 不接入生产订阅，不向生产用户下发 XHTTP 配置。
- Xray sidecar 只做传输桥接，不向面板重复报告业务流量。
- sidecar 监听回环或受控内网。
- PoC 使用 Cloudflare Access、测试白名单或独立 HTTP 层访问控制；不得直接复用 WS 101 令牌。

## 硬门槛：身份与记账先于性能

当前 sidecar 拓扑存在身份断裂：

1. Xray inbound 已读取并鉴权客户端 UUID。
2. Xray outbound 到 Rust 时使用第二段 UUID。
3. Rust 只能看到第二段 UUID 和 sidecar 回环 IP。

因此不能默认声称“Rust 继续负责原有用户鉴权、设备数、限速和流量记账”。PoC 必须先验证：

- 单测试用户传输是否正确；
- 多用户场景如何传播原始 UUID；
- 客户端真实 IP 如何传递；
- 唯一流量记账点在哪里；
- 撤销、限速、设备数在两侧如何保持一致；
- XHTTP XUDP 到 Rust 传统 UoT/command=2 的转换是否正确。

未通过上述验证前，不得进行生产性能结论或迁移评审。

## 协议分段

必须分别记录，不得混为一谈：

| 区段 | 候选协议 | 说明 |
|---|---|---|
| 客户端 → Cloudflare Edge | H1.1/TCP、H2/TCP、H3/QUIC | 用户侧入口协议 |
| cloudflared → Cloudflare | QUIC 或 HTTP/2 | Tunnel 自身传输，独立于客户端协议 |
| Cloudflare/cloudflared → 本地 Xray | H1 或 H2 | Tunnel 不支持 H3 Origin |

PoC 矩阵：

- 客户端 Edge：H1、H2（若可用）、H3；
- Tunnel：QUIC、HTTP2；
- Origin：H1、H2；
- XHTTP 模式：packet-up、stream-up、stream-one。

不要求“任意组合全部通过”；每个组合必须标记 `supported / failed / not tested`。

## 必须验证的 Cloudflare 行为

- `Cache-Control: no-store` 是否传递并生效。
- GET/POST/OPTIONS 是否被正确转发。
- SSE/长响应是否被缓冲。
- 上下行是否被边缘代理截断。
- query/session 标识是否被规范化或移除。
- 请求/响应体大小是否触发限制。
- 空闲连接和长请求是否超时。
- Access/WAF/Rate Limiting 是否对多请求 Session 产生非预期阻断。
- `noSSEHeader`、chunked、H2 GOAWAY、Origin keepalive 对会话完整性的影响。

## 互操作前置

现有 `tests/interop_xray.sh` 已覆盖 Xray 26.11.9 与 Rust 在 WS 回环下的 VLESS Encryption 互通：

- `mlkem768x25519plus`；
- `native/xorpub/random`；
- 1-RTT、ticket=0s；
- X25519 静态密钥。

尚未覆盖：

- XHTTP 传输；
- 双段 VLESS；
- TLS/Cloudflare/Tunnel；
- 0-RTT；
- 多用户身份与记账。

PoC 必须锁定 Xray-core、cloudflared 版本与 SHA-256，不能追随 `main`。

## 指标与决策门槛

对照组：现有 WS + TLS + VLESS Encryption。

指标：

- p50/p95/p99：DNS、TCP/QUIC、TLS、HTTP 请求、首包、会话恢复；
- 上下行 Goodput；
- RTT、抖动、重传/丢失、连接失败率；
- CPU、RSS、句柄数、线程数、队列长度；
- Session 清理与 24 小时 RSS 曲线；
- 记账前后差异、重复/漏记账；
- 10 秒断网恢复后的可用时间。

建议分级：

| 等级 | 门槛 | 决策 |
|---|---|---|
| A | 正常网 p95 不劣于 WS 5% 以上；Goodput ≥ WS 95%；移动弱网有明确收益；恢复 p95 ≤5 秒；无记账差异、无 Session 泄漏 | 可提交生产迁移 ADR，不代表自动上线 |
| B | 正常网有可量化退化，但目标移动网络恢复/失败率/尾延迟显著改善；Goodput ≥ WS 80%；资源增量可接受 | 仅对通过验证的场景灰度 |
| C | 只在理想网络有效；弱网无可证明收益；回退慢；数据丢失/重复记账/内存持续增长 | 停止迁移，保留 WS |

B 级结果不得触发普遍原生 Rust 迁移。

## 原生 Rust 迁移预设计

只有 PoC 达到 A 或 B 级后才进入详细设计：

- `TransportFactory::connect(profile, cancel) -> Session`；
- `Session` 至少包含 `send/recv/shutdown_write/close/drain/backpressure_state/peer_metadata/metrics_snapshot`；
- WS 保持现有实现；
- XHTTP 分 H1/H2/H3；
- packet 模式按数据报/会话建模，stream 模式适配双工流，SSE 独立解析；
- `SessionManager` 负责 session ID、上下行配对、XMUX 并发上限、取消、背压与重连；
- VLESS framing 与 `v2node-proto` Encryption 位于传输会话之上；
- 所有队列按字节和条目数双重限界；
- 保留 WS 作为长期兼容和回滚通道。

## 验收产物

- Xray/cloudflared 精确版本与 SHA-256；
- 配置样例与回滚脚本；
- Cloudflare 兼容性矩阵；
- 身份、真实 IP、记账一致性报告；
- 抓包摘要与分段耗时；
- 24/72 小时资源曲线；
- A/B/C 分级结论；
- 原生 Rust 迁移 ADR（仅 A/B 级时）。
