# v2node-rust 实施阶段补丁独立复核报告

- 复核日期：2026-12-06
- 代码基线：HEAD `69f1a4e`（`v0.2.4`）+ 未提交工作区改动
- 实施报告：`docs/audit/2026-12-06-implementation-report.md`
- 复核依据：`docs/audit/2026-12-06-performance-audit-review.md` §5.1/§3.2、`docs/audit/2026-12-06-performance-audit.md`、`docs/test-evidence/baseline-2026-12-06.md`、实际 `git diff`
- 复核范围：AUD-001、002、003、006、007、019、024、026、028、018（方案 B），共 10 项
- 复核性质：**只读**。未修改任何源码、测试、脚本或既有文档；未 commit/push。唯一新增文件为本报告。
- 独立验证环境：Windows 11 x64，rustc/cargo 1.100.0；Windows 数字不作为 Linux 生产验收（`docs/benchmark-spec.md` §8）。

---

## 1. 逐项结论总表

| ID | 结论 | 关键证据 | 需修正/备注 |
|---|---|---|---|
| AUD-001 | **通过** | `src/listener.rs:327-333`、`src/vless.rs:112-118`：`Err` 分支 250 ms 后 `pump.abort()` 并返回；`Ok` 路径仍走原 `drain_timeout + 1 s`。新增 `listener::tests::invalid_vless_header_releases_the_connection_before_drain_timeout` 通过；既有 `websocket_origin_fin_does_not_truncate_client_tail` 通过。 | 错误路径的 WS Close/TLS close_notify 是 250 ms 内的 best-effort；若对端不读，abort 会直接丢弃底层流。属可接受取舍，建议在注释/运维文档写明。 |
| AUD-002 | **需修正** | `src/node.rs:1481-1535` 已删除 8 批上限，`take_next_outgoing`（`1264`）返回 `None` 或 deadline 才退出；但**可重试失败会在同一 pass 内再次变为 due**：`apply_outcome` 的 429/5xx 退避为 2 s 起（`1399/1416`），当 backlog B 较大、一次 pass 超过 2 s 时，同一批会被反复选中；同时新窗口持续追加，B 可增长。新增 `delivery_drains_five_thousand_users_in_one_pass`（`3178`）只覆盖**全部成功**，未覆盖 429/5xx。 | 需要“失败感知”的 pass 上界：遇到首个可重试失败即 break（或连续失败预算，如 4）；否则面板 429/5xx 时每轮请求数随 backlog 增长，恢复无界风暴。补 5000 用户 + 全 429 测试。 |
| AUD-003 | **通过** | `src/vless.rs:293-327`：64 并发信号量；`run_bounded_lookup` 在 `spawn_blocking` 前 `acquire_owned`，许可 move 进阻塞闭包；成功/错误/panic/cancel 均由 RAII 释放。测试 `cancelled_dns_lookup_keeps_its_permit_until_lookup_finishes`（`2116`）通过。 | 测试未显式证明“成功/错误后许可释放”，且第二任务若在 100 ms 内未被调度会“假通过”；建议加“第二任务已启动”信号和成功/失败释放用例（可延后）。 |
| AUD-006 | **通过** | `src/listener.rs:56`、`744-760`：XFF 告警统一走 `LogLimiter`，首条保留并携带 suppressed；测试 `xff_warning_is_rate_limited_but_first_line_is_kept`（`1012`）通过（独立重复 5 次均通过）。 | 测试窗口仅 30 ms、sleep 45 ms，属时间敏感；建议窗口加到 ≥200 ms（可延后，测试稳定性问题）。 |
| AUD-007 | **需修正** | generation/ack 模型方向正确：`write_spool_if_dirty`（`1215-1246`）在锁内仅克隆快照并提交，序列化/写盘在 `write_spool_job`；失败记录 `failed_generation`，dirty 只在 `acked >= spool_generation` 时清除；新增 `spool_write_failure_keeps_dirty_and_retries`（`2719`）通过。**但发送前的 `writer.flush()`（`1505-1518`）只等待 pending 清空，不校验 `acked_generation >= 本次 generation`**。 | 写盘失败（磁盘满/权限/rename 失败）时 `flush` 仍返回，随后仍发送；崩溃重启后 spool 仍是旧快照（NotSent），会以旧快照中的同一 `batch_id`（幂等关闭时无 id）重发——`PushIdempotency=false`（默认）时面板无法去重，重复计费。报告“`Sending` 落盘屏障保留”不成立。需在 `flush` 后检查 ack（仅在配置 spool 时）或书面接受 best-effort。另：`Arc::from(self.batches.clone())` 仍在锁内 O(B) 深拷贝，属性能残余，可延后。 |
| AUD-019 | **通过** | `crates/v2node-proto/src/encryption.rs:992`：`flush_limit = capacity.max(1024) + 64`；`16 KiB` 两帧 16426 ≤ 16448。新增 `pump_coalesces_two_full_frames_into_one_write`（`1331`）通过；既有 handshake/echo 测试通过。 | Linux L2 syscall/吞吐未跑（T10），报告已如实标注。 |
| AUD-024 | **部分通过** | `src/node.rs:2141-2210`：`reload_if_changed` 与 `certificate_days_left` 均移入 `spawn_blocking`，周期/错误级别保持；`TlsManager` Clone 编译通过。 | 无自动化测试；`spawn_blocking` 不可取消，`select!` 取消只停止等待；`NodeRuntime::stop` 的 `abort_all` 只中止 `cert_loop` 句柄，不等待阻塞任务，runtime drop 仍可能等待。需 Linux strace/e2e 并明确接受该语义。 |
| AUD-026 | **通过** | `src/panel.rs:646-648`：先保存 `status`，再 `response.bytes().await`，之后不再使用 `response`；新增 `retry_consumes_error_body_and_reuses_the_connection`（`1221`）通过，断言 2 请求/1 TCP 连接。 | HTTP/2 未启用（符合范围）；大错误体无限量缓冲是既有取舍，面板可信时可接受。 |
| AUD-028 | **通过** | `src/config.rs:198-201`、`238-255`：4 个上界与 `MaxConnections=0` 语义；新增 `runtime_buffer_and_connection_upper_bounds_are_enforced`（`445`）通过。 | 数值（1 MiB/64 KiB/16 MiB/1M）仍需产品确认；超界配置升级会被拒绝，报告已标注。 |
| AUD-018 | **通过** | `README.md:138`、`src/config.rs:112-114`、`docs/optimization-plan-2026-12-04.md:263`：明确开关只控制 TLS 1.3 ticket，TLS 1.2 session-id 恢复始终开启；运行时代码未改。 | 无运行时测试（纯文档）；方案 A 未实施，符合范围。 |

**计数**：通过 7；部分通过 1（AUD-024）；需修正 2（AUD-002、AUD-007）。共 10/10 有结论。

---

## 2. 问题详述

### 2.1 AUD-002（需修正，P2，若面板敏感可升 P1）429/5xx 时 pass 内请求数仍可随 backlog 增长

**代码事实**

- `src/node.rs:1477-1535`：
  - `loop` 的唯一退出是 `deadline` 或 `take_next_outgoing` 返回 `None`；
  - 每个批次发送后 `apply_outcome`（`1363-1445`）对 429/5xx 设置 `next_attempt_unix = now + backoff`（`1399/1416`），backoff 从 2 s 起；
  - `take_next_outgoing` 从 `self.batches` 头部扫描“`next_attempt_unix <= now`”的批（`1264-1340`），因此**只要一次 pass 持续超过 2 s，先前失败的批次会再次变为 due 并被重发**；
  - 新窗口仍按 `push_interval` 追加批次；在面板持续 429/5xx 时 backlog B 不降反升。

**触发与影响**

- 面板持续 429/5xx、backlog B 较大（如 5000 用户积压 1 小时后 B≈600；1 天后 B≈14k）：
  - 单次 pass 会尝试发送所有 due 批；若单批耗时几十毫秒，pass 很快超过 2 s，失败批被再次选中；
  - 请求数上界从旧实现的 8/轮变成 **O(B) 且 B 随时间增长**；面板恢复前会持续收到放大的 429 洪峰，可能延长故障。
- 旧 `MAX_SEND_BATCHES_PER_ROUND=8` 正是为“429/5xx storm 不把一个 report cycle 变成无界重试”而加；本次删除后没有等价的失败感知上界。实施报告 §6 的“若面板极快且积压极大会发出数百批”低估了这个场景（可持续数千批/轮）。

**要求修正**

1. 在 `deliver_traffic_until` 增加**失败感知的 pass 上界**：`apply_outcome` 后，如果本次结果是可重试错误（`!permanent`，含 429/definitely_not_sent 与 5xx/unknown），立即 `break`；或设置 `MAX_RETRYABLE_FAILURES_PER_PASS`（建议 1–4）。这样：
   - 健康面板：5000 用户 10 批、10000 用户 20 批仍在一轮排空；
   - 429/5xx：每轮最多 1–4 个失败请求，backlog 留到下一轮，不再放大面板故障。
2. 新增测试：5000 用户 + mock 面板对所有请求返回 429，断言单次 `deliver_traffic_until` 的请求数 ≤ 小常数（如 1 或 4）、批次未丢且带退避；随后面板返回 204，断言下一轮能排空。
3. 实施报告需修正“429/5xx 风暴不会变成无界重试”的表述；当前退避只阻止**立即**重试，不阻止同一 pass 在 2 s 后再次选中。

### 2.2 AUD-007（需修正，P2/P3）发送前 flush 不校验 ack，Sending 落盘屏障不是强保证

**代码事实**

- `src/node.rs:1501-1518` 的注释声称 “Sending marker must reach disk before the request leaves”，但：
  - `write_spool_if_dirty`（`1215-1246`）提交快照后只记录 `spool_submitted_generation`；
  - `SpoolWriter::flush`（`942-956`）只等待 `pending` 清空，**不检查 `acked_generation`**；
  - `write_spool_job`（`788-835`）在写盘/序列化失败时返回 `None`，`record_spool_result` 记录 `failed_generation`，但 `deliver_traffic_until` 不读取该状态。
- 结果：spool 写失败（磁盘满、权限、rename/fsync 失败）时 `flush()` 仍返回，代码继续发送该批。

**触发与影响**

- 配置了 `TrafficSpoolPath`，写盘失败；本批标记 `Sending` 的 snapshot 未落盘；请求发出且面板接受；进程崩溃/重启：
  - 旧 spool（NotSent）被加载，批次以旧快照中的同一 `batch_id` 重发；
  - `PushIdempotency=false`（默认）时 `batch_id_arg=None`，面板无法去重 → 重复计费；
  - `PushIdempotency=true` 时使用同一 `batch_id`，去重依赖面板实际遵守 `X-V2Node-Batch-Id`（仓库内无法验证）；若不遵守仍会重复。
  - 若旧 spool 比该批更早（快照完全没包含它），崩溃会**丢失**该批流量（少计）；两种情况都说明“先落盘再发送”未被保证。
- 该风险在旧实现中也存在（旧代码同样在写失败后继续发送），**不是本次新引入的回归**；但本次新增 generation/ack 机制后，修复成本很低，且实施报告明确声称“`Sending` 落盘屏障保留”，与实际不符。

**要求修正**

1. 在 `deliver_traffic_until` 内捕获本次 `write_spool_if_dirty` 后的 `spool_generation`；`writer.flush()` 成功后检查 `writer.acked_generation() >= generation`（仅当 `spool_path.is_some()`；无 spool 时跳过，保持“不落盘”语义）。若不满足：
   - `reporter.abandon_send(&outgoing)`（回 NotSent/Unknown，清 `next_attempt_unix`）；
   - `write_spool_if_dirty()`；
   - `break`，不要发送。
2. 新增测试：把 `.tmp` 路径占成目录使写盘失败 + mock 面板计数；断言 `deliver_traffic_until` **不发送**、批次回到可重试状态、面板 hits=0；释放路径后再发送成功。
3. 性能残余（可延后）：`Arc::from(self.batches.clone())` 仍在 reporter 锁内深拷贝全部 `SpoolBatch/SpoolEntry`，B 大时是 O(B) 分配；AUD-002 修复后正常 B 有界，建议后续用更轻的快照构造或明确接受。

### 2.3 AUD-024（部分通过，P3）代码方向正确，但没有测试且阻塞任务不可取消

- `src/node.rs:2141-2210`：`spawn_blocking` 包裹 `reload_if_changed` 与 `certificate_days_left`，周期（`cert_reload_interval_secs`）和错误级别保持；`TlsManager: Clone` 编译通过。方向正确。
- **未验证**：实施报告写明“本机无 strace”，没有新增测试；T 系列要求 Linux `strace`/`tokio-console` 或慢文件系统验证。
- **取消/停机语义**：`tokio::select!` 的 `cancel.cancelled()` 只放弃等待，`spawn_blocking` 任务继续运行；`BackgroundTasks::abort_all`（`61-70`）只 abort `cert_loop` 的 JoinHandle，不等阻塞任务。节点 stop 不会显式等待；进程 runtime drop 仍可能等待 hung 的 NFS/FUSE 读。实现报告 §6 已承认“spawn_blocking 不可强杀”，但未给出线上验收口径。
- **要求**：发布前在 Linux 构建机跑 `strace -f -c -p` 或慢文件系统用例；若产品接受“本地文件 + best-effort 取消”，在 README/运行手册写明。代码本身可保留。

### 2.4 测试质量备注（不阻塞，但建议加固）

- **AUD-006**：`xff_warning_is_rate_limited_but_first_line_is_kept`（`src/listener.rs:1012`）使用 30 ms 窗口 + 45 ms sleep；在共享/高负载 CI 上一次调度停顿 >30 ms 就会让第二条告警提前出现，断言失败。建议窗口 ≥200 ms、sleep 2×；或给 `LogLimiter` 注入时钟。
- **AUD-003**：`cancelled_dns_lookup_keeps_its_permit_until_lookup_finishes`（`src/vless.rs:2116`）用 100 ms timeout 断言第二任务未完成；若第二任务在 100 ms 内根本未被 poll，会假通过。建议加“第二任务已启动”oneshot 后再计时；并补一条“成功/错误后许可释放”的用例。
- **AUD-001**：测试 1 s 超时覆盖 250 ms 路径，余量充足；未断言 Close 帧（错误路径 best-effort，非必需）。
- **AUD-002**：5000 用户测试只覆盖成功路径；429/5xx 用例缺失（见 2.1）。
- 夹具纪律整体良好：随机 UUID、localhost/文档地址、临时目录、无真实 Token/UUID/密码输出；`spool_write_failure_keeps_dirty_and_retries` 在断言失败时会留下临时目录（建议 Drop guard），属小问题。

---

## 3. 独立复跑结果（不采信报告自述）

在复核时工作区执行：

| 命令 | 退出码 | 结果 |
|---|---:|---|
| `cargo fmt --all -- --check` | 0 | 无输出 |
| `cargo clippy --workspace --all-targets -- -D warnings` | 0 | `Finished dev profile`，0 warning / 0 error（0.17 s，缓存命中） |
| `cargo test --workspace` | 0 | **215 passed / 0 failed / 1 ignored** |
| `cargo build --release --workspace` | 0 | `Finished release profile`（0.16 s，缓存命中） |
| `git diff --check` | 0 | 仅 README/plan 的 CRLF 提示，无 whitespace error |

测试计数明细（独立复跑）：

| 测试目标 | passed | failed | ignored |
|---|---:|---:|---:|
| `v2node-proto` lib | 12 | 0 | 0 |
| `v2node-proto` `handshake_contract` | 9 | 0 | 0 |
| `v2node-rust` lib | 17 | 0 | 0 |
| `v2node-rust` main bin | 169 | 0 | 1 |
| `xhttp_gateway` bin | 5 | 0 | 0 |
| doc-tests（proto） | 3 | 0 | 0 |
| doc-tests（rust） | 0 | 0 | 0 |
| **合计** | **215** | **0** | **1** |

与实施报告 `215 passed / 0 failed / 1 ignored` 一致；与基线 207 相比 +8，正好对应新增 8 个测试（proto +1、main +7）。

新增 8 个测试单独复跑均通过：

- `encryption::tests::pump_coalesces_two_full_frames_into_one_write`
- `config::tests::runtime_buffer_and_connection_upper_bounds_are_enforced`
- `panel::tests::retry_consumes_error_body_and_reuses_the_connection`
- `node::tests::spool_write_failure_keeps_dirty_and_retries`
- `node::tests::delivery_drains_five_thousand_users_in_one_pass`
- `listener::tests::xff_warning_is_rate_limited_but_first_line_is_kept`（重复 5 次均通过）
- `listener::tests::invalid_vless_header_releases_the_connection_before_drain_timeout`
- `vless::tests::cancelled_dns_lookup_keeps_its_permit_until_lookup_finishes`

未执行（与实施报告一致）：Linux T1/T2/T3、AUD-024 strace、AUD-019 L2、AUD-026 H2 兼容。

---

## 4. 范围越界与报告一致性

### 4.1 范围纪律

- 实际改动 8 个已跟踪文件，与实施报告 §5 一致：
  `README.md`、`crates/v2node-proto/src/encryption.rs`、`docs/optimization-plan-2026-12-04.md`、`src/config.rs`、`src/listener.rs`、`src/node.rs`、`src/panel.rs`、`src/vless.rs`。
- 未改 `Cargo.toml`、`Cargo.lock`、`CHANGELOG.md`、版本号；未改协议线格式；未改 `docs/audit/` 既有文件或 `docs/test-evidence/` 既有文件。
- `README.md`/`docs/optimization-plan` 的改动属于 AUD-018 方案 B 的文档口径，**不是**无关重构；`config.rs` 的字段注释也属 AUD-018，上界属 AUD-028。
- **未发现被排除项被实施**：AUD-004/005/008/009/010/011/013/015/016/017/020/021/022/023/025/030 均未出现在 diff 中（例如 `listener.rs` 的 WS 心跳仍是 `Mutex<Instant>`，`node.rs` 的 `estimate_connection_kib` 未改，`encryption.rs` 的 padding 合并未改）。
- 无 `unsafe`；新增生产代码无 `unwrap/expect`（`unwrap/expect` 仅在测试中）。
- 新增测试使用随机 UUID、localhost/文档 IP、临时目录、无真实凭据；无敏感输出。

### 4.2 报告一致性

| 报告声明 | 复核结果 |
|---|---|
| 10/10 实施、9 代码 + 1 纯文档 | 代码/文档均存在；但其中 AUD-002、AUD-007 存在需修正的残余，不能表述为“全部完成即验收通过” |
| 新增 8 个测试 | 属实（8 个） |
| 215 passed / 0 failed / 1 ignored | 独立复跑一致 |
| fmt/clippy/build 退出 0 | 独立复跑一致（clippy/build 为缓存命中） |
| “429/5xx 风暴不会变成无界重试” | **不准确**：退避只阻止立即重试；pass 超过 2 s 或 backlog 大时，同一批会再次 due；见 2.1 |
| “`Sending` 落盘屏障保留” | **不准确**：`flush` 不校验 `acked_generation`；写失败时仍发送；见 2.2 |
| “spool 快照仍在 reporter 锁内克隆” | 属实，已作为性能残余记录 |
| “AUD-024 未测” | 如实标注；但仍缺发布前 Linux 验证 |
| “工作区初始仅有两个未跟踪审计文件与 get-packet.html” | 复核时工作区另有并发会话新增的 `docs/test-evidence/*`（11:51–11:57，非本复核/实施创建）；该句已过时，属小瑕疵 |

---

## 5. 发布前必须处理项与可延后项

### 5.1 必须处理（阻塞最终验收）

1. **AUD-002 失败感知上界**：在 `deliver_traffic_until` 对首个可重试失败 break（或连续失败预算 1–4）；补 5000 用户 + 全 429 测试。理由：当前实现会在面板 429/5xx 且 backlog 大时随 B 放大请求，恢复旧 8 批上限所要防的风暴。
2. **AUD-007 发送屏障**：`flush` 后检查 `acked_generation >= 本次 generation`（仅配置 spool 时），失败则 `abandon_send` + break；补“写盘失败不发送”测试。若产品明确接受 best-effort，必须在实现报告/运维文档改为“best-effort”，不能声称强屏障。
3. **Linux 验证**（不是代码修正，但发布前置）：
   - AUD-001 T1（WS Upgrade 后非法 22 B，<1 s 关闭、permit 回落）；
   - AUD-002 T2（5000 用户 mock 面板 10 请求、第二轮清空；加 429 场景）；
   - AUD-003 T3（iptables DROP 53、4096 唯一域名、Threads/spool 延迟）；
   - AUD-024 strace/tokio-console 或慢文件系统；
   - AUD-019 T10（syscall/吞吐）、AUD-026 H2 决策（本阶段可不启用）。

### 5.2 可延后（不阻塞，但应记录）

1. AUD-007 的 `Arc::from(self.batches.clone())` 锁内 O(B) 深拷贝：AUD-002 修复后正常 B 有界；高积压时再优化。
2. AUD-024 的 `spawn_blocking` 不可取消/停机不等待：若证书路径为本地磁盘，可接受；若可能 NFS/FUSE，需在运行手册写明或改读法。
3. AUD-006 测试窗口 30 ms → ≥200 ms；AUD-003 测试加“第二任务已启动”信号和成功/失败释放用例；AUD-001 错误路径 Close/close_notify 的 best-effort 说明。
4. AUD-028 上界数值待产品确认；AUD-018 方案 A（关闭 TLS 1.2 session-id）待安全评审。
5. 实施报告修正：429 风暴、Sending 屏障两处表述；初始工作区状态更新。

### 5.3 是否建议进入最终验收

**不建议直接进入最终验收。** 建议顺序：

1. 修正 AUD-002 的失败感知上界与 AUD-007 的发送屏障（或由产品书面接受 AUD-007 的 best-effort 语义）；
2. 补对应测试并在 Linux 构建机跑 T1/T2/T3/AUD-024；
3. 其余 8 项（AUD-001/003/006/019/024/026/028/018）代码与 Windows 测试已通过，可在上述两项关闭后进入最终验收。

---

*复核报告结束。未修改任何代码；未 commit/push。*

---

## 第二轮复核跟进（2026-12-06）

> 范围：仅闭合上轮 AUD-002/AUD-007 两个阻塞项；不重审上轮已通过项。保留上轮内容与 AUD ID，不改历史结论。

### 1. 阻塞项结论

| ID | 上轮阻塞 | 本轮结论 | 关键证据 |
|---|---|---|---|
| AUD-002 | 429/5xx + 大 backlog 时 pass 内请求数无上界 | **阻塞已关闭** | `apply_outcome`（`src/node.rs:1372-1460`）改为返回“是否结束本轮”：成功/permanent 4xx → `false`；`definitely_not_sent` → `true`；5xx/unknown（idempotency true → 保留 Unknown；false → 丢弃）均 → `true`；`deliver_traffic_until`（`1489-1581`）在 `apply_outcome` 返回 true 时 `break`。 |
| AUD-007 | `flush` 不校验 ack，写失败仍发送 | **阻塞已关闭** | 捕获 `spool_generation` 与 `spool_required`（`src/node.rs:1500-1515`）；`flush` 后仅当 `spool_required` 时校验 `writer.acked_at_least(generation)`（`1542`）；不满足则 `abandon_send` + `write_spool_if_dirty` + `break`，不进入发送（`1543-1546`）。 |

### 2. 逐项核对

#### AUD-002（阻塞已关闭）

- **语义覆盖**：
  - `definitely_not_sent`（429/连接/DNS/request 错误）→ 保持 NotSent/Unknown 并设置 2 s 起退避，返回 `true`；
  - 5xx/unknown + `PushIdempotency=true` → 保留 Unknown、退避，返回 `true`；
  - 5xx/unknown + `PushIdempotency=false` → 按既有语义丢弃该批（避免重复计费），仍返回 `true`；
  - 成功、permanent 4xx → 返回 `false`，继续排空。
  与需求一致。注意：**`apply_outcome` 的 true 语义是“结束本轮”，不是“该批仍可重试”**；idempotency=false 的 unknown 已被丢弃但仍返回 true。实施报告 §2/§4.1 的“返回该批是否仍可重试”措辞不准确，建议改为“返回是否应结束本轮”（报告一致性问题，非代码阻塞）。
- **break 行为**：`deliver_traffic_until` 在 `apply_outcome` 后 `write_spool_if_dirty` 再 `break`；失败批保留在 `batches`（NotSent/Unknown）且带退避，其他未处理批保持 NotSent；不会重复发送已应用 outcome 的批，也不会丢失未发送批（idempotency=false 的 unknown 丢弃是既有显式语义）。
- **健康面板 deadline 排空**：成功/permanent 4xx 继续循环；5000 用户 10 批、10000 用户 20 批仍在 deadline 内排空。极端健康 backlog 下每轮请求数为 O(B)（不是旧 8 批上限），这是为消除 >4000 用户积压的有意取舍；请求全部成功，deadline（60 s）限制总时长，不限制次数。若产品担心健康面板也承受不了极端成功排空速率，可另加“健康 pass 预算”（如 64/轮），但不应恢复 8/轮。当前规模（5000/10000）可接受。
- **新测试**：`delivery_stops_after_first_retryable_failure_with_large_backlog`（`src/node.rs:3272`）：
  - 5000 用户（10 批）+ 面板全 429：断言 `hits==1`、`batches.len()==10` 且全部 NotSent、失败批 `next_attempt_unix>now`；
  - 面板恢复 + 清零退避：断言 `batches.is_empty()` 且累计 `hits==11`（1 失败 + 10 成功）。
  - 修复前（无 break）同一场景会发 10 次，`hits==1` 断言失败；修复后通过。测试有效。
  - **独立负面验证**：在临时副本中把 `if stop_pass { break; }` 改为 `if false && stop_pass`，该测试失败：`left: 10, right: 1`（`a retryable failure must end the pass...`），证明测试确实能捕获旧行为。
  - 缺口：只覆盖 429；5xx/unknown、连接失败、idempotency=false 丢弃分支由代码审查确认，建议补 `apply_outcome` 单测断言各分支返回值（非阻塞）。

#### AUD-007（阻塞已关闭）

- **generation/ack 检查**：`write_spool_if_dirty` 后捕获 `spool_generation` 与 `spool_path.is_some()`（`1500-1515`）；`flush()`（`942-956`）等待 writer 写完后，`acked_at_least(generation)`（`914-916`）检查；仅在 `spool_required` 时执行（`1542`）。未配置 spool 时跳过，保持无落盘语义。
- **失败处理**：ack 未推进 → `abandon_send`（NotSent/Unknown、清 `next_attempt_unix`）→ `write_spool_if_dirty` → `break`；不发送该批。`abandon_send` 会让批次立即重试；下次 pass 重新提交 spool，若仍失败仍不发送；解除后正常发送。
- **并发正确性**：`acked_generation` 由 writer 在 `record_spool_result` 中 `fetch_max`（单调），且在释放 `write_lock` 前记录；`flush` 等待 `write_lock`，因此 `flush` 返回后 ack 已可见。`deliver_lock` 保证同一时刻只有一个 sender；sender 持有期间没有其他路径提交更新的 generation，检查与发送之间不存在“新 generation 覆盖”竞态。路径变更属低概率配置操作，最坏是旧路径 ack 后发送，不影响本批持久性。
- **新测试**：`spool_write_failure_blocks_the_send`（`src/node.rs:3362`）：
  - 用目录占用 `.tmp` 使写盘失败；断言 `panel.hits==0`、批次仍在且 NotSent、`next_attempt_unix==0`、`spool_dirty==true`；
  - 移除阻塞后同一 `deliver_traffic_until` 成功发送，`hits==1`、批次清空；
  - `TestPathGuard` 在失败时清理路径。测试有效：修复前 `flush` 不校验 ack 会照常发送，`hits==0` 断言失败。
  - **独立负面验证**：在临时副本中把 `if spool_required && !writer.acked_at_least(...)` 改为 `if false && ...`，该测试失败：`left: 1, right: 0`（`a batch whose Sending snapshot failed to reach disk must not be sent`），证明测试确实能捕获旧行为。
- **残余**：`Arc::from(self.batches.clone())` 仍在锁内 O(B) 深拷贝；报告 §6 已如实标注，AUD-002 修复后正常 B 有界，可延后。

### 3. 报告一致性与范围

**上轮 4 处不实表述**：

1. “429/5xx 不会无界重试”——已删除，改为“首个可重试失败即 break”，与实际代码一致；
2. “Sending 屏障保留”——已改为“仅在配置 spool 时强屏障；未配置时 best-effort”，与代码一致；
3. “10/10 全部完成”——已改为“10/10 已实施；AUD-002/007 经复核修正并复测”；
4. “初始工作区仅两个未跟踪文件”——已更新为“已有并发会话生成的未跟踪 docs/test-evidence/*，非本阶段创建”。

**新增 1 处措辞不精确**：实施报告 §2/§4.1 说 `apply_outcome` 返回“该批是否仍可重试”；实际 true 表示“结束本轮”，idempotency=false 的 5xx/unknown 批已被丢弃但仍返回 true。建议改为“返回是否应结束本轮”。不影响代码正确性。

**范围纪律**：

- `git diff --stat` = 8 个已跟踪文件，`+969/−97`，与实施报告 §5 一致；
- 未改 `Cargo.toml`/`Cargo.lock`/版本号/`CHANGELOG.md`；未改协议线格式；
- 未触碰排除项（AUD-004/005/008/009/010/011/013/015/016/017/020/021/022/023/025/030）；`src/node.rs` 的 `AtomicU64` 属 AUD-007 generation/ack，不是 AUD-010/011；
- 本轮新增文档仅实施报告的 §4.1/§6 更新；本复核只追加本节，未改其他文档。

### 4. 测试加固确认

- **AUD-006**：`xff_warning...` 窗口 30 ms → **200 ms**，跨窗口 sleep **450 ms**（`src/listener.rs:1062-1071`）；独立重复 3 次均通过（每次约 0.45 s），未观察到 flake。
- **AUD-003**：`cancelled_dns_lookup...` 增加“第二任务已启动”oneshot（`src/vless.rs:2130-2137`）再计时，消除假通过；新增 `bounded_lookup_releases_its_permit_on_success_and_error`（`2155`）断言成功/错误后 `available_permits()==1`。均通过。
- **spool 测试清理**：`TestPathGuard`（`src/node.rs:2492-2504`）用于 `spool_write_failure_keeps_dirty_and_retries` 与 `spool_write_failure_blocks_the_send`；失败时清理目录/文件。通过。
- 未发现新的时间敏感 flake；全量测试 6.02 s 主 bin，XFF 单测 0.45 s。

### 5. 独立复跑（第二轮）

| 命令 | 退出码 | 结果 |
|---|---:|---|
| `cargo fmt --all -- --check` | 0 | 无输出 |
| `cargo clippy --workspace --all-targets -- -D warnings` | 0 | 0 warning / 0 error（0.20 s，缓存命中） |
| `cargo test --workspace` | 0 | **218 passed / 0 failed / 1 ignored** |
| `git diff --check` | 0 | 仅 README/plan 的 CRLF 提示，无 whitespace error |
| `cargo build --release --workspace` | 0 | `Finished release profile`（0.17 s，缓存命中） |

测试计数：proto lib 12、契约 9、rust lib 17、main **172**（1 ignored）、gateway 5、doc 3 = **218**；与实施报告一致。新增测试单独复跑：
`delivery_stops_after_first_retryable_failure_with_large_backlog`、`spool_write_failure_blocks_the_send`、`bounded_lookup_releases_its_permit_on_success_and_error` 均通过；XFF 测试重复通过。

### 6. 本轮结论与验收建议

- **AUD-002：阻塞已关闭（代码 + 测试）**；仅需修正报告措辞（“结束本轮”），并建议补 5xx/unknown/连接失败的返回值单测（非阻塞）。
- **AUD-007：阻塞已关闭（代码 + 测试）**；强屏障仅在配置 spool 时生效，与字段语义一致；O(B) 快照克隆仍是可延后性能项。
- **上轮 4 处不实表述已更正**；新增 1 处措辞不精确，建议改。
- **范围纪律通过**：8 文件 +969/−97，无 Cargo/版本/CHANGELOG/排除项/协议格式改动。

**是否建议进入最终验收**：**两个代码阻塞项已关闭，建议进入“Linux 验收阶段”，但不建议直接关闭最终验收/发布。** 仍为未验证项：

1. Linux T1（AUD-001）、T2（AUD-002 健康 + 全 429，真实进程/mock 面板）、T3（AUD-003 4096 唯一域名/DNS 阻塞）；
2. AUD-024 `strace`/`tokio-console` 或慢文件系统验证（`spawn_blocking` 不可取消、停机不显式等待的语义需确认）；
3. AUD-019 T10（Linux L2 syscall/吞吐）；
4. AUD-026 H2 兼容决策（当前未启用，符合范围）；
5. 产品确认 AUD-028 上界数值与 AUD-018 方案 A（TLS1.2 session-id 关闭）。

在上述 Linux 证据齐备前，最终验收结论应保持“未关闭”。

