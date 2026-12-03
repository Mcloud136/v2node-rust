# 最终验收复跑报告：v2node-rust 0.2.3-rc1

> 发布说明：验收后版本号已推进并发布为 **v0.2.4**；被测代码与发布提交一致，仅版本号/文档变更。本文保留 `0.2.3-rc1` 构建标识。

- 验收日期：2026-12-04
- 测试对象：当前工作区（HEAD `c5925a4` + 未提交修正），版本 `0.2.3-rc1`
- 需求基线：`docs/optimization-plan-2026-12-04.md` §4；方法参照 `docs/test-report-round2.md`
- 源码一致性：本轮 stock 源码包 SHA-256 `06471f6658a9359985f99406e9911c6476fe93379ccc7e697e730a8831d41de1`，build-host 解包后相同；脚本 SHA-256 `1e41aeb7f25a324f77eddc748b25c16f7c0e06cd1a3a1c8a2e5a123b1f1a4709`。
- 环境：build-host Linux x86_64，rustc/cargo 1.100.1，Python 3.14.4，Xray 26.11.9，iptables 1.8.11（nf_tables），iproute2 6.19.0

## 结论

**可接受。**

最终 stock 脚本已自包含 DNS 夹具：root 直接运行 `BIN=/opt/v2node-final2/target/debug bash tests/e2e_resilience.sh` 得到 `RESILIENCE_E2E_DNS_MODE: iptables`、`RESILIENCE_E2E_DNS_PASS elapsed_ms=540`、`RESILIENCE_E2E_PASS dns=pass`、`BILLING_OK accepted=1 bytes=20000`；SIGTERM 1.828387s；WS 半关闭 tail 匹配。运行后 `/etc/hosts`、iptables、blackhole route、`.1/.2` lo 别名和远程临时目录均已清理；版本仍 `0.2.3-rc1`，无 tag/commit。上一轮的“有条件接受”已由本轮 stock 通过关闭。

## 0. 最终 stock 复跑（本轮，2026-12-04）

- 脚本 SHA-256：`1e41aeb7f25a324f77eddc748b25c16f7c0e06cd1a3a1c8a2e5a123b1f1a4709`（本地与 build-host 一致）
- 源码包 SHA-256：`06471f6658a9359985f99406e9911c6476fe93379ccc7e697e730a8831d41de1`
- 说明：上一轮测试清理删除了 `/opt/v2node-final2`，本轮为取得 stock 运行所需 BIN 做了一次 debug 重建（产品源码未改）；构建 exit 0，`v2node-rust --version` = `0.2.3-rc1`。

```bash
cd /opt/v2node-final2
BIN=/opt/v2node-final2/target/debug bash tests/e2e_resilience.sh
```

完整输出（rc=0，elapsed=12s）：

```text
BILLING_OK accepted=1 bytes=20000
RESILIENCE_E2E_DNS_PASS elapsed_ms=540
RESILIENCE_E2E_DNS_MODE: iptables
RESILIENCE_E2E_PASS dns=pass dir=/tmp/v2node-e2e-resilience
```

关键数字：

- DNS：mode=iptables，pass elapsed **540ms**；节点日志显示先尝试 `198.18.255.1`，约 301.2ms 后尝试 `198.18.255.2`（Happy Eyeballs staging）；第二次缓存查询重复该顺序。
- 429/计费：`BILLING_OK accepted=1 bytes=20000`；push 请求 4 次（≤8）。
- SIGTERM：`shutdown signal received → node runtime stopped` = **1.828387s**（≤ DrainTimeout 4 + 3）。
- WS 半关闭：`tail.hex` 含 `TAIL-1234TAIL-5678-MORE`，hex 匹配 yes。
- residual counters：`users=1 bytes=200000`（主停机）；最后清理阶段另有 59 字节 pending（预期清理路径）。
- push 状态 `['429','200','200','200']`，body 字节 `[20000,20000,200000,200000]`，accepted 420000（429 窗口 20000 + SIGTERM 上传/下载各 200000）。

清理：`HOSTS_CLEAN`、`NO_LO_ALIAS`、`NO_ROUTE`、`NO_IPTABLES_RULE`；远程 `/opt/v2node-final2`、源码包、`/tmp/v2node-e2e-resilience` 等已删除。证据：`test-evidence/final/stock-run.log`、`stock-run-summary.txt`。

## 1. 同步与构建（上一轮记录）

```bash
cd /d/example/v2node-rust
tar -czf /tmp/v2node-final2-src.tgz --exclude=./target --exclude=./.git ...
scp /tmp/v2node-final2-src.tgz build-host:/opt/v2node-final2-src.tgz
ssh build-host 'cd /opt/v2node-final2 && cargo build --workspace'
```

- 本地/远程 SHA-256 均为 `e4083f1e...dae936f`。
- `cargo build --workspace` exit 0；`v2node-rust --version` = `0.2.3-rc1`。

## 2. Linux 测试：Passed（上一轮记录）

```bash
cd /opt/v2node-final2
cargo test --workspace
```

**209 passed / 0 failed / 1 ignored**（main 164 + 1 ignored；proto 11+9、lib 17、gateway 5、doctests 3），与预期一致。证据：`test-evidence/final/linux-test-summary.txt`。

## 3. 核心验收：`e2e_resilience.sh`

### 3.1 上一版脚本 stock 运行（历史，已被本轮修复）

上一版脚本（未把黑洞地址加入 `lo`）曾输出 `PASS_WITH_SKIP dns=skip`，first=198.18.255.2。当前脚本已在 DNS setup 中同时添加 `.1/.2` 两个 lo 别名，本轮 stock 已 `dns=pass`（见 §0）。以下为历史记录：

```bash
cd /opt/v2node-final2
BIN=/opt/v2node-final2/target/debug bash tests/e2e_resilience.sh
```

```text
BILLING_OK accepted=1 bytes=20000
RESILIENCE_E2E_SKIP: dns-race (resolver order is not deterministic (first=198.18.255.2))
RESILIENCE_E2E_DNS_MODE: iptables
RESILIENCE_E2E_PASS_WITH_SKIP dns=skip reason="resolver order is not deterministic (first=198.18.255.2)"
```

- `first=198.18.255.2`，mode=iptables；iptables/ip/getent 均可用，iptables DROP 与 `.2` lo 别名建立成功。
- 原因：只把可用地址 `.2` 加到 `lo`，RFC 6724 偏好本地地址，两种 hosts 行序都无法让黑洞 `.1` 排第一；受控实验证明两地址都在 `lo` 时 `getent` 按 hosts 行序返回 `.1` 在前。
- 其余段：429 `BILLING_OK accepted=1 bytes=20000`、push 4 次（≤8）；SIGTERM **1.822715s**；WS 半关闭 tail hex 匹配 yes；residual counters `users=1 bytes=200000`（另有 39 字节来自最终清理停机）。

### 3.2 上一轮手工补 DNS 前置条件（历史）

上一轮预加 `198.18.255.1/32 dev lo` 后曾得到 `dns=pass`，用于证明产品路径；当前脚本已把该步骤内置。

```text
BILLING_OK accepted=1 bytes=20000
RESILIENCE_E2E_DNS_PASS elapsed_ms=533
RESILIENCE_E2E_DNS_MODE: iptables
RESILIENCE_E2E_PASS dns=pass dir=/tmp/v2node-e2e-resilience
```

- 节点日志证明先尝试 `.1`，约 301.9ms 后尝试 `.2`（Happy Eyeballs staging）；第二次（缓存）查询重复该顺序。
- SIGTERM **1.827802s**（≤ DrainTimeout 4 + 3）；WS 半关闭 tail hex 匹配 yes。
- push 状态 `['429','200','200','200']`，body 字节 `[20000,20000,200000,200000]`，accepted 合计 420000（429 窗口 20000 + SIGTERM 上传/下载各 200000）。
- residual 日志 `users=1 bytes=200000`；成功 drain 后无 spool 文件。
- 运行后清理了 `.1/.2` lo 别名、iptables 规则、blackhole route 与 hosts 行。

## 4. 回归：Passed

12 个既有 e2e 全部通过：`e2e.sh`、`e2e_limits.sh`、`e2e_config.sh`、`e2e_report.sh`、`e2e_tls.sh`、`e2e_encryption.sh`、`e2e_acme.sh`、`xhttp_gateway_e2e.sh`、`xhttp_two_user.sh`、`xhttp_scale.sh`、`interop_xray.sh`、`xhttp_real_ip.sh`。标记见 `test-evidence/final/e2e-12-scripts.txt`。

- XHTTP loopback 默认（含 UDP）仍失败，节点日志 `unsupported VLESS address type 0`，已知 XUDP/mux No-Go；`SKIP_UDP=1` 的 packet-up / stream-up / stream-one 全部通过。

## 5. 停机 counters 冲洗：Passed

- 单测（Linux 全量测试包含）：`state::tests::traffic_counters_take_all_drains_each_entry`、`node::tests::residual_counters_are_flushed_once_and_spooled` 均 ok。
- 进程级（preconditioned root 运行）：SIGTERM 后 `flushed residual traffic counters on shutdown users=1 bytes=200000`；mock 面板 accepted 420000 字节；成功 drain 后无 spool；最后清理阶段的 59 字节 pending 属预期清理路径。

## 6. 安全/卫生：Passed

- 实际 `node.log` 含 2 行 UUID，经 `e2e_resilience.sh` redact 后 **0 行**；stock/pass 的 stdout 均 0 行 UUID。无 token/api_key/password/订阅 URL 输出。
- `/etc/hosts`、iptables 规则、blackhole route、`lo` 别名均已清理（`HOSTS_CLEAN`、`NO_IPTABLES_RULE`、`NO_ROUTE`、`NO_LO_ALIAS`）；远程临时目录已删除，仅保留既有 capability 目录。
- 版本仍 `0.2.3-rc1`；HEAD `c5925a4`；HEAD 无 tag；无提交。
- 默认值未变：DNS 30/5/4096；keepalive 60/15/4 且 0 可关；idle/heartbeat=0；max_connections=4096；relay_buffer_size=32768；udp_idle_timeout=60；TLS 恢复默认关闭。证据：`test-evidence/final/build-identity.txt`。

## 7. 基准

本轮聚焦验收未运行基准（可选）；上一轮 quick 记录仅作非验收参考（Windows/Linux 均未受控，p99 有 300ms 级尖峰或共享机波动）。本轮无新的性能结论。

## 8. 历史失败已闭环

上一版 stock 脚本曾因只添加 `.2` lo 别名而输出 `PASS_WITH_SKIP dns=skip`（first=198.18.255.2）。本轮脚本已增加 `198.18.255.1/32 dev lo` 与对应 cleanup；stock 命令直接运行即得到 `RESILIENCE_E2E_DNS_PASS elapsed_ms=540` 与 `RESILIENCE_E2E_PASS dns=pass`，该失败已闭环，无遗留复现步骤。

## 9. 证据索引

- `test-evidence/final/stock-run.log`、`stock-run-summary.txt`（本轮 stock 完整输出与关键数字）
- `test-evidence/final/e2e-linux-build.md`
- `test-evidence/final/linux-test-summary.txt`
- `test-evidence/final/e2e-12-scripts.txt`
- `test-evidence/final/e2e-resilience-markers.txt`
- `test-evidence/final/counters-shutdown-evidence.txt`
- `test-evidence/final/redaction-verification.txt`
- `test-evidence/final/build-identity.txt`
