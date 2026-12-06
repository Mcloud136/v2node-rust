# v2node-rust 性能审计 §5.1 采纳项实施报告

- 实施日期：2026-12-06
- 代码基线：HEAD `69f1a4e`（`v0.2.4`）。本阶段开始时工作区已有并发会话生成的未跟踪 `docs/test-evidence/*` 与审计文件（非本阶段创建），本阶段未修改这些既有文件
- 实施依据：`docs/audit/2026-12-06-performance-audit-review.md` §2.1/§2.2/§2.3/§3.1/§3.2/§5.1，`docs/audit/2026-12-06-performance-audit.md` 对应条目
- 实施范围：复核 §5.1 中的 10 项（AUD-001、002、003、006、007、019、024、026、028、018），未实施排除项
- 性质：仅工作区代码/文档变更；**未 commit、未 push、未发布、未改版本号/CHANGELOG**；未修改 `docs/audit/`、`docs/test-evidence/` 下既有文件
- 验证环境：Windows 11 x64，rustc/cargo 1.100.0；Windows 数字仅作冒烟，不作为 Linux 生产验收（`docs/benchmark-spec.md` §8）

---

## 1. 逐项状态总览

| ID | 状态 | 测试 | 备注 |
|---|---|---|---|
| AUD-001 | 已实施 | 已测（进程内 T1 等价用例） | Linux e2e T1 未跑 |
| AUD-002 | 已实施（复核修正后复测） | 已测（5000 用户健康/全 429 两场景） | Linux e2e T2 未跑 |
| AUD-003 | 已实施 | 已测（取消保留许可 + 成功/错误释放） | Linux T3 压测未跑 |
| AUD-006 | 已实施 | 已测（限速 + 首条保留） | 测试窗口已加固 |
| AUD-007 | 已实施（复核修正后复测） | 已测（写失败保留 dirty + 写失败不发送） | 与 AUD-002 同批 |
| AUD-019 | 已实施 | 已测（计数 `poll_write`） | L2 基准未跑 |
| AUD-024 | 已实施 | 未测（本机无 strace） | 建议 Linux 验证 |
| AUD-026 | 已实施 | 已测（连接复用） | HTTP/2 按范围不启用 |
| AUD-028 | 已实施 | 已测（越界/边界） | 2026-12-06 产品已确认四个上界 |
| AUD-018 | 已实施（方案 A：运行时 + 文档） | 已测（session_storage/ticketer 单测） | TLS1.2 握手复现待 Linux |

**10 项采纳范围内 10/10 已实施**（其中 AUD-002 / AUD-007 经补丁复核指出阻塞项后已修正并复测；AUD-018 按用户决策采用方案 A 运行时+文档）；**范围外 AUD-005/016/021/025/030 按 2026-12-06 决策暂缓**，不在本轮实施范围。

---

## 2. 逐项实施说明

### AUD-001（P1）认证失败/握手超时路径提前释放连接

**文件**：`src/listener.rs`、`src/vless.rs`

- `run_ws` 在 `vless::serve` 返回 `Err` 时：先 `timeout(250 ms, &mut pump)` 给对端 Close 窗口，随后 `pump.abort()` 并立即返回；成功路径仍走原有 `drain_timeout + 1 s` 外层保护。
- `serve_with_options` 的 VLESS Encryption 分支在 `serve_plain` 返回 `Err` 时同样 250 ms 后 abort 加密泵并返回；成功路径保持原有 `drain_timeout` 排空。
- 正常 WS 半关闭状态机（`ws_to_io` 内 `inbound/outbound` 首方向结束后等待另一方向）未修改；`websocket_origin_fin_does_not_truncate_client_tail` 等既有测试继续通过。

**新增测试**：`listener::tests::invalid_vless_header_releases_the_connection_before_drain_timeout`
- 原始 TCP 完成 WS Upgrade，发送带非法 VLESS 版本（1）的 22 字节掩码帧，之后**不回 Close、不关 socket**；
- 断言 1 s 内服务端关闭 TCP，且 `ConnectionLimiter.active()` 回落到 0。修复前该路径会等待约 10 s，用例会超时失败。

**未验证**：Linux `tests/e2e_limits.sh` 的 T1 全链路（TLS/WS/真实进程）。建议命令见 §6。

### AUD-002（P1，规模已确认）+ AUD-007（P3）上报批处理与 spool 快照

> 2026-12-06 用户确认：生产单节点每推送窗口活跃用户约 **4000–8000**，AUD-002 按 **P1** 记录；修复已按下列失败感知上界实施。

**文件**：`src/node.rs`

- 删除 `MAX_SEND_BATCHES_PER_ROUND = 8`；`deliver_traffic_until` 改为 `loop`：
  - **健康面板**：按 deadline（report 60 s / poll 5 s / 停机排空各自 deadline）排空全部 due 批，5000/10000 用户不再积压；
  - **失败感知上界**：`apply_outcome` 返回“**是否应结束本轮**”，而不是“该批是否仍可重试”。遇到首个面板级瞬时失败（429/连接失败等 `definitely_not_sent`，以及 5xx/unknown——无论 `push_idempotency=true` 保留 Unknown，还是 `false` 直接丢弃）立即 `break`，本轮不再继续扫描 backlog。仅靠 `next_attempt_unix` 的 2 s 退避不足以防 backlog 大、pass 超过 2 s 时同一批再次 due 并放大 429/5xx 请求；
  - `5xx/unknown` 即使因 `push_idempotency=false` 被丢弃，也视为面板级瞬时故障并结束本轮（避免继续向不健康面板发送 backlog）；仅 `permanent` 4xx 与成功继续排空。
- spool 快照改为 generation 模型：
  - reporter 每次状态变化 `mark_spool_dirty()` 递增 `spool_generation`；
  - `write_spool_if_dirty()` 仅在内存克隆 `Vec<SpoolBatch>` 为 `Arc<[SpoolBatch]>` 并提交，**JSON 序列化与写盘都在 blocking 池执行**（`write_spool_job`），不再在 reporter 锁内序列化；
  - writer 成功写盘后记录 `acked_generation`，失败记录 `failed_generation`；reporter 只有观察到 `acked >= spool_generation` 才清除 `spool_dirty`，失败或更早的 ack 都会使下一次调用重试；
  - 单飞/合并语义保留：pending 只保留最新完整快照；`Delete` 与 `Write` 都带 generation。
- 发送前强屏障（仅配置 spool 时）：`take_next_outgoing` 标记 Sending 后调用 `write_spool_if_dirty()`，捕获本次 `spool_generation`；`writer.flush()` 等待写盘结束后，再校验 `writer.acked_at_least(spool_generation)`。若写盘/序列化/fsync/rename 失败导致 ack 未推进，则 `abandon_send` + break，**不发送该批**，避免崩溃重启后按旧 spool 快照重发（`PushIdempotency=false` 时会重复计费）。未配置 spool 时跳过该检查（无落盘语义）。
- `merge_not_sent`、`aggregate_entries`（按 uid 饱和相加）、`should_drop_batch` 未改。

**新增测试**：
- `node::tests::delivery_drains_five_thousand_users_in_one_pass`：5000 用户 × (1,2) → 断言一轮内 `pending`/`batches` 清空、mock 面板恰好 10 次请求、10 个请求体覆盖 5000 个唯一 uid。旧的 8 批上限只会发 8 批并残留 2 批。
- `node::tests::delivery_stops_after_first_retryable_failure_with_large_backlog`（复核跟进新增）：5000 用户 + 面板全 429 → 断言单 pass 只发 **1** 个请求（首个可重试失败即停）、10 批均保留为 NotSent 且失败批带退避；面板恢复并把退避清零后，下一轮排空全部 10 批（累计 11 次请求）。修复前该 pass 会继续扫描并发出 10 批。
- `node::tests::apply_outcome_reports_whether_to_stop_the_pass`（本轮新增）：直接断言分支返回值与状态——成功→false 且批次移除；permanent 4xx→false 且批次移除；429/连接失败→true 且 NotSent + 退避；5xx/unknown（idempotency=true）→true 且 Unknown 保留；5xx/unknown（idempotency=false）→true 且批次丢弃。
- `node::tests::spool_write_failure_keeps_dirty_and_retries`：占住临时文件路径使首次写盘失败 → 断言 `spool_dirty` 仍为 true；释放后重试成功、dirty 清除、磁盘快照含批次。修复前 dirty 在序列化前被清除且失败只 warn，第二次不会重试。
- `node::tests::spool_write_failure_blocks_the_send`（复核跟进新增）：spool 写盘失败时断言 mock 面板 **0 请求**、批次回到 NotSent 且 dirty 保留；移除阻塞后下一 pass 发送成功。修复前 flush 不校验 ack，会照常发送。
- 两个 spool 失败用例均使用 `TestPathGuard` Drop 清理临时目录/文件，失败断言也不会在共享主机留残留。
- 既有 `take_next_waits_for_backoff_and_marks_sending`、`delivery_deadline_bounds_hanging_panel_and_never_leaves_sending`、`aborted_report_batch_replays_with_same_batch_id`、spool 单飞/原子替换用例继续通过。

**未验证**：Linux `tests/e2e_report.sh` 的 T2（真实 mock 面板 + 进程级 spool 文件）。建议命令见 §6。

### AUD-003（P1）DNS 阻塞解析并发上限

**文件**：`src/vless.rs`

- 新增进程级 `Semaphore(64)`（`OnceLock<Arc<Semaphore>>`），并提供 `run_bounded_lookup`：**许可在 `spawn_blocking` 前获取，并 move 进 blocking 闭包**，直到 `getaddrinfo` 返回才释放。调用方被 deadline 取消/丢弃 future 时，只放弃等待，不会提前释放许可，因此 OS 解析线程数真正被限制在 64，保护 spool/config 等其他 blocking 工作。
- `resolve_targets` 的域名分支改为 `lookup_host_limited(domain, port)`，不再直接调用 tokio `lookup_host`；缓存、负缓存、deadline 错误语义保持不变。
- 许可等待也受 `resolve_domain_cached` 外层 `timeout_at(deadline, ...)` 约束；超时仍写入 `LookupFailed` 负缓存并返回 “DNS lookup timeout”。

**新增测试**：
- `vless::tests::cancelled_dns_lookup_keeps_its_permit_until_lookup_finishes`：本地 `Semaphore(1)`，第一个 `run_bounded_lookup` 阻塞并占住许可，abort 外层 future 后，第二个 lookup 在 100 ms 内仍拿不到许可；释放第一个 blocking 闭包后第二个完成。按复核 §2.4 加固：第二个任务先发“已启动”oneshot 再开始计时，避免调度延迟造成假阴性。
- `vless::tests::bounded_lookup_releases_its_permit_on_success_and_error`（复核跟进新增）：成功与 `io::Error` 两条路径后 `available_permits()` 均回到 1，验证无许可泄漏。

**未验证**：Linux T3（iptables DROP 53、4096 唯一域名、`/proc/<pid>/status` Threads、spool 延迟）。建议命令见 §6。

### AUD-006（P2）X-Forwarded-For 告警限速

**文件**：`src/listener.rs`

- 新增 `static XFF_LOG: LogLimiter = LogLimiter::new(Duration::from_secs(5))`。
- 抽出 `warn_untrusted_xff(headers, trusted, limiter)`：两条原告警共用同一 5 s 窗口；窗口内只发首条，并携带 `suppressed` 计数，后续窗口补报被抑制数量。
- 未配置 `trusted_x_forwarded_for` 与“收到未信任 XFF”两种场景都接入。

**新增测试**：`listener::tests::xff_warning_is_rate_limited_but_first_line_is_kept`
- 用 `tracing-subscriber` 自定义 `Layer` 捕获事件；同窗口 3 次调用只产生 1 条（`suppressed=0`），跨窗口后第 2 条携带 `suppressed=2`。直接验证“限速但不丢首条”。
- 按复核 §2.4 加固：窗口从 30 ms 提升到 **200 ms**、跨窗口 sleep 450 ms（>2×），降低共享 Windows 主机调度抖动导致的假阴性。

### AUD-019（P3）加密泵 flush 阈值

**文件**：`crates/v2node-proto/src/encryption.rs`

- `flush_limit = capacity.max(1024) + 64`。默认 capacity 16 KiB 时，两个 8 KiB 帧合计 16426 B ≤ 16448 B（池化上限），16 KiB 明文可一次 `write_all` 写出。
- 未改帧格式、AEAD 参数、读路径或缓冲池容量。

**新增测试**：`encryption::tests::pump_coalesces_two_full_frames_into_one_write`
- 计数 `AsyncWrite::poll_write` 的实现；写入 16 KiB 明文，断言 `poll_write` 恰好 1 次（修复前为 2 次）。

**未验证**：Linux L2/WAN 基准的 syscall/吞吐对比（T10 的性能部分）。建议命令见 §6。

### AUD-024（P3）证书每分钟读取/解析移出 async worker

**文件**：`src/node.rs`

- `cert_loop` 中 `tls.reload_if_changed()` 与 `certificate_days_left(&cert_file)` 均改为 `spawn_blocking`，并用 `tokio::select!` 与 `cancel.cancelled()` 组合：
  - 周期、执行顺序（先 reload 再 expiry check）、`Ok(true)/Ok(false)/Err` 日志级别保持不变；
  - 新增 JoinError 分支（reload 为 `warn`，expiry 为 `debug`，与原错误处理口径一致）；
  - 取消时停止等待并退出循环；`spawn_blocking` 无法强杀，已开始的短文件读/解析会在后台完成。
- `reload_if_changed` 与 `certificate_days_left` 的同步实现未改，`apply_node` 的其他路径不受影响。

**未验证**：本机无法 `strace`/`tokio-console` 验证 worker 不再阻塞。建议 Linux 命令见 §6。

### AUD-026（P3）面板重试前消费响应体

**文件**：`src/panel.rs`

- `send_with_retry` 在 429/5xx 可重试分支：先保存 `status`，再 `response.bytes().await` 消费错误体，最后记录 `panel returned {status}`。`bytes(self)` 之后不再使用 `response`，编译问题已消除。
- **HTTP/2 未启用**（按要求需面板/Cloudflare 验证后再议），`reqwest` feature 未改。

**新增测试**：`panel::tests::retry_consumes_error_body_and_reuses_the_connection`
- 本地 HTTP/1.1 mock：同一连接先回 `429` + 5 字节 body，再回 `204`；`retry_count=1`、backoff=0。
- 断言请求 2 次、**TCP 连接仅 1 条**。修复前未读 body，hyper 不复用连接，会观察到 2 条连接。

### AUD-028（P3）配置上界校验

**文件**：`src/config.rs`

- 在 `AppConfig::validate()` 增加上界（下界保持原样）：

| 字段 | 最终上界 | 错误信息 |
|---|---:|---|
| `Runtime.RelayBufferSize` | 1 MiB = 1048576 | `Runtime.RelayBufferSize must be <= 1048576` |
| `Runtime.WsMaxHeaderBytes` | 64 KiB = 65536 | `Runtime.WsMaxHeaderBytes must be <= 65536` |
| `Runtime.WsMaxMessageBytes` | 16 MiB = 16777216 | `Runtime.WsMaxMessageBytes must be <= 16777216` |
| `Runtime.MaxConnections` | 1,000,000（`0` 仍表示不限制） | `Runtime.MaxConnections must be <= 1000000 (0 means unlimited)` |

> **2026-12-06 产品已确认以上四个上界**（`MaxConnections=0` 仍为不限制）；与当前默认值（32768 / 8192 / 1048576 / 4096）均不冲突。超界配置升级后会被拒绝，这是确认后的预期行为。

**新增测试**：`config::tests::runtime_buffer_and_connection_upper_bounds_are_enforced`
- 对 4 个字段分别断言 `上界` 通过、`上界 + 1` 拒绝；另断言 `MaxConnections=0` 通过。

### AUD-018（P2，方案 A 已实施）TLS 恢复语义运行时修正

**文件**：`src/tls.rs`、`src/config.rs`、`README.md`、`docs/optimization-plan-2026-12-04.md`

- `TlsManager::build_server_config` 的 `TlsSessionResumption` 分支改为：
  - `true`：保持现有行为——`session_storage` 使用复用 256 条内存缓存（TLS1.2 session-id 恢复），并启用/复用 TLS1.3 `ticketer`；
  - `false`：`session_storage = Arc::new(rustls::server::NoServerSessionStorage {})`（TLS1.2 session-id 不缓存），ticketer 保持默认禁用（TLS1.3 ticket 不签发）。
- 错误路径不变：只有 `true` 分支会创建 ticketer，创建失败仍返回 `anyhow` 错误；`false` 分支不会新增错误点。
- TLS1.2/TLS1.3 版本选择、ALPN、证书加载、SNI 逻辑均未改。

**测试**：
- `tls::tests::session_resumption_is_disabled_by_default`：默认 `ticketer.enabled()==false` 且 `session_storage.can_cache()==false`。
- `tls::tests::session_resumption_switch_controls_tls12_session_storage`（新增）：false 时 `put` 返回 false、`get` 为 None；true 时 `can_cache()`、`put/get/take` 均生效。
- `tls::tests::session_resumption_issues_usable_tickets_when_enabled`：true 时 ticket 可用、重建复用同一 ticketer/session_storage；新增 `can_cache()` 断言。
- **未做**：真实 TLS1.2 握手 session-id 复用集成测试（需要 rustls 客户端/`openssl s_client` 环境）；建议 Linux 验证命令见 §6。

**文档同步**：
1. `README.md`：`Runtime.TlsSessionResumption` 改为“恢复总开关；true 同时启用 TLS1.3 ticket 与 TLS1.2 session-id 缓存，false 两者都禁用”。
2. `src/config.rs`：字段注释改为方案 A 语义。
3. `docs/optimization-plan-2026-12-04.md` P2-7：标注 2026-12-06 产品确认并采用方案 A。
4. `config.example.json` 只含布尔值、JSON 无注释，未改；语义以 README/config.rs 为准。

---

## 3. 验证命令与精确结果

| # | 命令 | 退出码 | 结果 |
|---|---|---:|---|
| 1a | `cargo fmt --all` | 0 | 无输出 |
| 1b | `cargo fmt --all -- --check` | 0 | 无格式差异（0 行输出） |
| 2 | `cargo clippy --workspace --all-targets -- -D warnings` | 0 | `Finished dev profile`，0 warning / 0 error |
| 3 | `cargo test --workspace` | 0 | **220 passed / 0 failed / 1 ignored** |
| 4 | `cargo build --release --workspace` | 0 | `Finished release profile ... in 54.66s` |
| 5 | `git diff --stat` | 0 | 9 个已跟踪文件变更（见 §5） |

### 3.1 测试计数明细（workspace）

| 测试目标 | passed | failed | ignored |
|---|---:|---:|---:|
| `v2node-proto` lib | 12 | 0 | 0 |
| `v2node-proto` `tests/handshake_contract.rs` | 9 | 0 | 0 |
| `v2node-rust` lib | 17 | 0 | 0 |
| `v2node-rust` main bin | 174 | 0 | 1 |
| `xhttp_gateway` bin | 5 | 0 | 0 |
| doc-tests（proto） | 3 | 0 | 0 |
| doc-tests（rust） | 0 | 0 | 0 |
| **合计** | **220** | **0** | **1** |

**对比：**
- 与原始基线 `207 passed / 0 failed / 1 ignored`：**+13 passed**（首轮 8 个 + 复核跟进 3 个 + 本轮决策 2 个），failed/ignored 不变；
- 与首轮实施 `215 passed / 0 failed / 1 ignored`：**+5 passed**；
- 与上轮复核修正 `218 passed / 0 failed / 1 ignored`：**+2 passed**（`tls::tests::session_resumption_switch_controls_tls12_session_storage`、`node::tests::apply_outcome_reports_whether_to_stop_the_pass`）；另有既有 TLS 测试增加 `session_storage` 断言，不增加计数；
- proto lib +1 仍为 AUD-019；main bin 由 169 → 174，其余目标计数不变。

### 3.2 新增测试全部通过（逐项）

```
test encryption::tests::pump_coalesces_two_full_frames_into_one_write ... ok
test config::tests::runtime_buffer_and_connection_upper_bounds_are_enforced ... ok
test panel::tests::retry_consumes_error_body_and_reuses_the_connection ... ok
test node::tests::spool_write_failure_keeps_dirty_and_retries ... ok
test node::tests::spool_write_failure_blocks_the_send ... ok
test node::tests::delivery_drains_five_thousand_users_in_one_pass ... ok
test node::tests::delivery_stops_after_first_retryable_failure_with_large_backlog ... ok
test listener::tests::xff_warning_is_rate_limited_but_first_line_is_kept ... ok
test vless::tests::cancelled_dns_lookup_keeps_its_permit_until_lookup_finishes ... ok
test vless::tests::bounded_lookup_releases_its_permit_on_success_and_error ... ok
test listener::tests::invalid_vless_header_releases_the_connection_before_drain_timeout ... ok
test tls::tests::session_resumption_switch_controls_tls12_session_storage ... ok
test node::tests::apply_outcome_reports_whether_to_stop_the_pass ... ok
```

---

## 4. 与复核建议的偏差

| 项 | 复核建议 | 实际实现 | 原因 |
|---|---|---|---|
| AUD-002 | 删除 8 批常量、`for` 改 `loop` | 同左 + **首个可重试失败即 break**（补丁复核 §2.1/§5.1） | 仅 deadline 上界在 429/5xx + 大 backlog 时仍会放大请求；失败感知上界是复核要求的阻塞项修正 |
| AUD-007 | Err 分支恢复 `spool_dirty=true` | 按本阶段任务要求升级为 generation/ack 模型：序列化移出锁、写盘成功才 ack、失败重试；**发送前校验 ack**（补丁复核 §2.2/§5.1） | 任务明确要求“快照序列化移出 reporter 锁”，仅恢复 dirty 无法满足；`flush` 只等待 pending 清空，不是持久化强保证 |
| AUD-003 | `static Semaphore` + 在 `timeout_at` 内 `acquire` 后调用 `lookup_host` | `Semaphore(64)` + 自建 `spawn_blocking`，许可 move 进 blocking 闭包 | 若仅在 `lookup_host` 外层持许可，调用方超时 drop 后会提前释放许可，仍可产生无界 detached 解析线程；移入闭包才是真正上界 |
| AUD-019 | `capacity.max(1024) + 64` | 同左 | 无偏差 |
| AUD-024 | 补丁只移动 `reload_if_changed` | 同时移动 `reload_if_changed` 与 `certificate_days_left`，并补 JoinError 分支 | 两者都在 60 s 周期内做同步 `fs::read`/X.509 解析，属同一条发现 |
| AUD-026 | 先取 status 再 `bytes()` | 同左；未开 HTTP/2 | 按任务排除 H2 |
| AUD-028 | 上界 1 MiB/64 KiB/16 MiB/1M | 同左；2026-12-06 产品已确认 | 无偏差 |
| AUD-018 | 复核原建议：优先方案 B 文档 | 2026-12-06 用户决策采用**方案 A**：false 同时关闭 TLS1.3 ticket 与 TLS1.2 session-id；true 两者都开启 | 用户已确认；本阶段按方案 A 实施运行时与文档 |

### 4.1 补丁复核跟进（`docs/audit/2026-12-06-patch-review.md`）

| 复核条目 | 修正内容 | 对应测试 |
|---|---|---|
| §2.1 / §5.1-1：AUD-002 失败感知上界 | `apply_outcome` 返回**是否应结束本轮**；`deliver_traffic_until` 在首个可重试/未知失败后 `break`。健康面板仍按 deadline 排空 backlog；429/5xx 每轮只尝试到首个失败批。 | `delivery_stops_after_first_retryable_failure_with_large_backlog`、`apply_outcome_reports_whether_to_stop_the_pass` |
| §2.2 / §5.1-2：AUD-007 发送屏障 | 捕获本次 `spool_generation`；`flush` 后仅当配置 spool 时校验 `acked_at_least(generation)`；失败则 `abandon_send` + break，不发送。dirty/重试语义保持 generation/ack 模型。 | `spool_write_failure_blocks_the_send` |
| §2.4：AUD-006 测试窗口 | 30 ms → 200 ms，跨窗口 sleep 450 ms（>2×），降低共享主机调度抖动。 | 既有 `xff_warning_...` 加固 |
| §2.4：AUD-003 测试信号 | 第二个 lookup 先发“已启动”oneshot 再计时；新增成功/错误后许可释放断言。 | `cancelled_dns_lookup_...` 加固 + `bounded_lookup_releases_its_permit_on_success_and_error` |
| §2.4：spool 失败测试清理 | 新增 `TestPathGuard` Drop guard，两个 spool 失败用例失败时也清理临时目录/文件。 | spool 两个失败用例 |
| §4.2：报告表述 | 删除“429/5xx 不会无界重试”“Sending 屏障保留”等不实表述；更新状态、计数、未验证项与初始工作区说明。 | 本报告 §1/§2/§3/§6 |

### 4.2 2026-12-06 用户决策

| 项 | 决策 |
|---|---|
| AUD-018 | 采用**方案 A**：`TlsSessionResumption=false` 同时关闭 TLS1.3 ticket 与 TLS1.2 session-id 恢复；`true` 两者都开启。运行时与文档均已按此实施。 |
| AUD-028 | 确认四个上界：relay buffer 1 MiB、header 64 KiB、WS message 16 MiB、MaxConnections 1,000,000；`0` 仍为不限制。代码已按此实施，不再标注待确认。 |
| AUD-002 | 生产单节点每推送窗口活跃用户约 **4000–8000**，按 **P1** 记录；修复已实施，无需改代码。 |
| AUD-005 | 按复核建议**暂缓**（WS 消息默认值需客户端矩阵）。 |
| AUD-016 | 按复核建议**暂缓**（出站 keepalive 默认开启需产品决策/流量评估）。 |
| AUD-021 | 按复核建议**暂缓**（网关 SIGTERM 排空 H2 需确认 systemd 语义）。 |
| AUD-025 | 按复核建议**暂缓**（有界日志通道依赖产品取舍）。 |
| AUD-030 | 按复核建议**暂缓**（fat LTO/target-cpu 需 Linux 同机基准）。 |

---

## 5. 改动文件清单

```
README.md                             |   2 +-
crates/v2node-proto/src/encryption.rs |  77 +++++-
docs/optimization-plan-2026-12-04.md  |   1 +
src/config.rs                         |  49 +++++
src/listener.rs                       | 196 ++++++++++++-
src/node.rs                           | 582 +++++++++++++++++++++++++++++-----
src/panel.rs                          |  82 ++++++-
src/tls.rs                            |  40 ++-
src/vless.rs                          | 116 +++++++-
9 files changed, 1045 insertions(+), 100 deletions(-)
```

新增文件：`docs/audit/2026-12-06-implementation-report.md`（本文件）。
未跟踪的 `get-packet.html`、`docs/audit/` 与 `docs/test-evidence/` 既有文件未触碰。未改 `Cargo.toml`、版本号、CHANGELOG。

---

## 6. 遗留风险与未验证项

以下项目本机无法给出 Linux 生产验收，**均未声称已验证**：

1. **AUD-001 T1（Linux e2e）**
   - 建议：在 Linux 构建机跑 `BIN=<repo>/target/debug tests/e2e_limits.sh`，并新增“WS Upgrade 后发非法 22 B、不回 Close”用例；断言 <1 s 关闭、`ss -tn state established '( sport = :<port> )'` 无残留；结合 `ConnectionLimiter.active()` 指标。
2. **AUD-002 T2（Linux e2e）**
   - 单测已覆盖 5000 用户/10 批（健康面板）与 5000 用户 + 全 429（失败感知上界）；建议扩展 `tests/e2e_report.sh` + `tests/mock_panel.py`，跑真实进程并断言：健康面板 10 次请求、第二轮 `batches.is_empty()`、spool 不增长；全 429 时单轮仅 1 次请求、NotSent 保留且下一轮可继续。
3. **AUD-003 T3（Linux 压测）**
   - 建议：`iptables -I OUTPUT -p udp --dport 53 -j DROP`（及 TCP 53）后，以有效 UUID 发起 4096 个唯一域名连接，观察 `/proc/<pid>/status` 的 `Threads`（补丁后不应超过基线 + 64 个工作线程）与 spool 写入延迟 <1 s。
4. **AUD-024（Linux IO 纪律）**
   - 建议：`strace -f -c -p <pid>` 观察 60 s 内证书路径 `read` 次数；`tokio-console` 确认 async worker 无长阻塞；或用 NFS/FUSE 慢文件系统模拟。
5. **AUD-019 性能部分**
   - 计数单测已证明 16 KiB 一次 `poll_write`；建议 Linux 同机 `bench_l2_pump` 对比 syscall/吞吐（T10）。
6. **AUD-026 HTTP/2**
   - 明确未启用；需面板与 Cloudflare 验证 H2 兼容后再议。
7. **AUD-018 方案 A（Linux TLS1.2/1.3 握手复现）**
   - 运行时已实施；单测覆盖 `session_storage`/ticketer 语义，但未跑真实握手复用。建议在有证书的 Linux 测试节点分别用 `true/false` 启动后执行：
     - `openssl s_client -connect 127.0.0.1:<port> -servername <name> -tls1_2 -reconnect </dev/null 2>/dev/null | grep -E '^(New|Reused),'`
     - `openssl s_client -connect 127.0.0.1:<port> -servername <name> -tls1_3 -reconnect </dev/null 2>/dev/null | grep -E '^(New|Reused),'`
   - 预期：`false` 时全部为 `New`（TLS1.2 session-id 与 TLS1.3 ticket 都不复用）；`true` 时首条 `New`、后续 `Reused`。

**实现层面的已知取舍/风险**：
- `spawn_blocking` 不可强杀：AUD-024 的取消只停止等待；AUD-003 的 64 个许可在极端 OS 解析挂死时会长期占用，但不会拖垮其他 blocking 工作（这是设计目标）。
- AUD-002 的放大量已由“首个可重试失败即 break”封顶：健康面板仍会在 deadline 内排空 backlog（极端积压且面板极快时单轮可能发出较多成功请求，这是有意的排空行为），但任何 429/5xx/连接失败都会立即结束本轮，不会按 backlog 放大失败请求。若健康面板也承受不了极端的成功排空速率，应通过 `PushInterval`/容量治理，而不是恢复固定批次数。
- AUD-007 的强屏障只在配置 `TrafficSpoolPath` 时生效；未配置 spool 时不存在“落盘后发送”语义，仍按内存队列 best-effort，这与字段设计一致。
- spool 快照仍在 reporter 锁内 **克隆** `Vec<SpoolBatch>`（O(B) 内存拷贝），但 JSON 序列化与 fsync 已移出锁；AUD-002 修复后 B 在正常规模下有界。
- 配置上界属于新的“拒绝面”（AUD-028）；数值已于 2026-12-06 产品确认，超界配置升级后会被拒绝。
- Windows 测试只证明逻辑与回归；生产性能与 e2e 仍需 Linux 构建机验收。

---

## 7. 停止条件声明

- §5.1 的 10 项全部有明确状态且均已实施（AUD-018 采用方案 A，含运行时与文档）；AUD-002 / AUD-007 已按补丁复核 §2.1/§2.2 修正并复测。
- 2026-12-06 用户决策项已落盘：AUD-018 方案 A、AUD-028 上界确认、AUD-002 P1（4000–8000）、AUD-005/016/021/025/030 暂缓。
- 所有要求的验证命令已执行并记录退出码与计数（220 passed / 0 failed / 1 ignored）。
- 未执行 `git commit` / `git push` / 发布 / 部署；工作区变更保持未提交状态。
