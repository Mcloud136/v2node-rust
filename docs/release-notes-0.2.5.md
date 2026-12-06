# v2node-rust v0.2.5

审计修复版本（2026-12-06）。汇总 2026-12-06 全量性能审计复核后采纳的 10 项修复；其中 AUD-001 与 AUD-002 是 v0.2.4 引入的 P1 副作用。版本号按正式 semver 推进为 `0.2.5`。

## 修复

- **AUD-001（P1）**：认证失败/握手超时等错误路径最多 250 ms 尝试关闭后立即取消 pump，不再占用 permit 等待完整 `DrainTimeoutSecs`；正常 WS 半关闭排空语义不变。
- **AUD-002（P1）**：删除每轮固定 8 批上报上限，健康面板按 deadline 排空全部 due 批；遇到首个 429/连接失败或 5xx/unknown 立即结束本轮，避免大 backlog 放大面板故障。
- **AUD-003（P1）**：目标 DNS 解析增加进程级 64 并发信号量，许可随 `spawn_blocking` 任务持有到 `getaddrinfo` 返回，唯一域名风暴不再耗尽 blocking 池。
- **AUD-006（P2）**：`X-Forwarded-For` 告警接入 `LogLimiter`（5 s 窗口），限速但保留首条并统计被抑制数量。
- **AUD-007（P3）**：spool 快照序列化/写盘移到 blocking 池；`spool_dirty` 仅在写盘成功后清除，失败可重试；配置 spool 时发送前校验 generation ack，写盘失败不发送。
- **AUD-019（P3）**：加密泵 flush 阈值调整为 `capacity + 64`，16 KiB 明文一次写出，协议字节不变。
- **AUD-024（P3）**：证书每分钟 `fs::read` + X.509 解析移到 `spawn_blocking`，周期、错误处理与取消语义保持。
- **AUD-026（P3）**：面板 429/5xx 重试前消费响应体，恢复 HTTP/1.1 连接复用；HTTP/2 仍未启用。
- **AUD-028（P3）**：配置校验增加上界；超界配置将被拒绝。
- **AUD-018（P2，方案 A）**：`TlsSessionResumption` 现在是恢复总开关——`true` 同时启用 TLS1.3 ticket 与 TLS1.2 session-id 缓存，`false` 同时关闭两者。

## 升级说明（重要）

- **`TlsSessionResumption=false` 的语义已变化**：v0.2.4 中 false 只关闭 TLS1.3 ticket，TLS1.2 session-id 恢复仍开启；v0.2.5 中 false 会同时关闭 TLS1.3 ticket 与 TLS1.2 session-id 恢复。需要会话恢复的节点请显式设为 `true`。
- `cert_mode=none`（由 Cloudflare 等上游终止 TLS）**不受影响**。
- `cert_mode=file/self/remote/dns/http` 等由本进程终止 TLS 的节点，默认配置下 TLS1.2 客户端将每次完整握手，握手 CPU/延迟会上升；不会导致连接失败。TLS1.3 0-RTT 也随 ticket 一起关闭，客户端会回退到完整握手。
- 该开关是“开关”而非“吊销”：运行中从 false 切到 true 后，之前缓存的会话/票据可能重新可用；如需强制失效请重启进程。

## 配置上界（AUD-028，2026-12-06 产品确认）

| 字段 | 上界 |
|---|---:|
| `Runtime.RelayBufferSize` | 1 MiB（1048576） |
| `Runtime.WsMaxHeaderBytes` | 64 KiB（65536） |
| `Runtime.WsMaxMessageBytes` | 16 MiB（16777216） |
| `Runtime.MaxConnections` | 1,000,000（`0` 仍为不限制） |

超界配置在启动或热更新时会被拒绝；升级前请核对现网配置。

## 暂缓项

AUD-005（WS 消息默认值）、AUD-016（出站 keepalive 默认值）、AUD-021（网关 SIGTERM 排空 H2）、AUD-025（有界日志通道）、AUD-030（fat LTO/target-cpu 实验）按 2026-12-06 决策**暂缓**，未包含在本版本。

## 验证

- Windows：`cargo fmt --check`、`clippy -D warnings`、**220 passed / 0 failed / 1 ignored**、release build 通过。
- Linux（sops 构建机）：**222 passed / 0 failed / 1 ignored**（+2 个 `cfg(unix)` 测试）、e2e **14/14**。
- 专项：T1（AUD-001）、T2（AUD-002 健康 + 全 429）、T3（AUD-003）、AUD-018 TLS1.2/1.3 复用、AUD-024 strace、AUD-019 L2 A/B 均有 Linux 证据。
- 证据：[最终验收报告](https://github.com/Mcloud136/v2node-rust/blob/v0.2.5/docs/test-evidence/final-acceptance-2026-12-06.md)、[Linux 最终验收](https://github.com/Mcloud136/v2node-rust/blob/v0.2.5/docs/test-evidence/linux-final-2026-12-06.md)、[部署 runbook](https://github.com/Mcloud136/v2node-rust/blob/v0.2.5/docs/runbooks/deploy-0.2.5.md)。

## 制品校验

- 本版本提供 **linux-amd64（musl static-pie）**：
  - `v2node-rust-linux-amd64.tar.gz` SHA-256：`98aa7b39124aa5beaa894c3a1540be882f8ad18977b3402a4c0457b80c026e07`
  - `v2node-rust`（musl amd64）SHA-256：`30935e5ece2dc8eb2b6530202238bf77ebb26c9ea97289992b6fddb3f627a4aa`
- **arm64 未提供**（D1 可选，后续）；
- 证据归档 SHA-256：见 Release 资产列表/`SHA256SUMS`；不写入已提交 release notes（避免自引用）。
