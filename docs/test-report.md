# 验收报告：v2node-rust 0.2.3-rc1 优化批次

- 验收日期：2026-12-04
- 测试对象：`HEAD c5925a4`（`perf(proxy): trim hot-path buffers, headers, and locks (0.2.3-rc1)`）+ 未提交修复（15 个修改文件、3 个新增模块 `src/backoff.rs`、`src/buffers.rs`、`src/net.rs`）
- 版本：`Cargo.toml` 仍为 `0.2.3-rc1`；HEAD 无 tag；工作区未产生提交
- 验收基线：`docs/optimization-plan-2026-12-04.md` §4（测试计划）
- 环境：
  - Windows 10.0.26200 x64：质量门禁、单元测试、基准冒烟
  - Linux 构建机 `build-host`：x86_64、rustc/cargo 1.100.1、Python 3.14.4、Xray 26.11.9；e2e 使用仓库原样脚本与本工作区源码构建的 debug 二进制。仓库没有 build-host 专用入口，README 只约定 `BIN=... bash tests/...`；本机 SSH 配置存在 `build-host` 主机，故按 README 的既有方式在该机构建并执行。
- 测试源码一致性：本地工作区源码包 SHA-256 `039a321f3b80a56653db702b2d3b58e4c5765ba7ae406a4aa0a72f39d69725ef`，远程解包后 SHA-256 相同；远程二进制 `v2node-rust --version` = `0.2.3-rc1`

## 结论

**有条件接受。**

核心质量门禁、186 个单元/集成测试、12 个 Linux e2e 脚本、官方 Xray 互通均通过，未发现本批次引入的新功能失败。但有以下条件必须在发布前闭合或书面豁免：

1. **semaphore 热降容行为偏差（待确认）**：当降容前的在用连接数大于新上限时，旧连接释放后 permit 回到旧总数，新上限不会收敛生效；当前测试明确断言了这一行为（`4→2` 降容、drop 后 `available_permits=4`）。若产品承诺“降容只限制新接入”，需修复；否则需负责人书面接受该限制。
2. **§4.3 要求的新增 e2e 断言未落地**：`tests/` 目录零改动，429 退避、SIGTERM 排水、WS 半关闭尾部上传、DNS 竞速均无 e2e 新增断言；目前只有单元测试证据。
3. **spool 原子落盘无直接测试**：实现为 `tmp + sync_all + rename`，但现有 spool 测试只验证单飞合并与旧格式加载，未断言原子性/临时文件清理。
4. **XHTTP UDP/mux 是已知未实现项**：`xhttp_loopback_smoke.sh` 默认（含 UDP）失败，基线 `c5925a4` 同样失败，属 2026-11-30 已记录的 No-Go，不是本批次回归；但 §4.3 的“脚本全部成功”严格口径未满足，需在验收范围中明确排除或后续补齐。
5. **性能结论尚未成立**：Windows 基准仅冒烟，且与预览值存在多处 >5% 波动；Linux 补充运行又表现为高方差（W12 p50 3.9–8.2 ms、p99 峰值 45 ms），且没有同机 before 基线。需要受控 Linux 同机 before/after 至少 5 轮后，才能得出吞吐/P99 结论。

## 一、质量门禁（必须执行）

命令与结果（证据：`test-evidence/quality-gates.txt`、`test-evidence/cargo-test-full.log`）：

| 检查 | 命令 | 结果 |
|---|---|---|
| 格式 | `cargo fmt --all -- --check` | **Passed**，exit 0 |
| Lint | `cargo clippy --workspace --all-targets -- -D warnings` | **Passed**，exit 0，无警告 |
| 构建 | `cargo build --workspace` | **Passed**，exit 0 |
| 测试 | `cargo test --workspace` | **Passed**：186 passed / 0 failed / 1 ignored，与实现方声明一致 |

各 target 分布：

| target | passed | failed | ignored |
|---|---:|---:|---:|
| `v2node-proto` lib | 11 | 0 | 0 |
| `v2node-proto` `handshake_contract` | 9 | 0 | 0 |
| `v2node-rust` lib | 17 | 0 | 0 |
| `v2node-rust` main 单测 | 141 | 0 | 1 |
| `xhttp_gateway` bin 单测 | 5 | 0 | 0 |
| doctests（proto） | 3 | 0 | 0 |
| 其他 bin/doc target | 0 | 0 | 0 |
| **合计** | **186** | **0** | **1** |

唯一 ignored：`xray_api::tests::live_xray_api_smoke`，标注原因 `requires a live loopback Xray API`；不属于本批次必须执行项。

## 二、针对性回归测试

命令示例：`cargo test --workspace <filter>`。完整逐项输出见 `test-evidence/targeted-tests.txt`。

| 验收点 | 实际运行的测试 | 结果 | 覆盖说明 |
|---|---|---|---|
| DNS 正缓存/TTL | `dns_cache_caches_positive_answers_and_expires` | Passed | 注入 resolver 计数，验证二次命中与 TTL 过期重查 |
| DNS 负缓存 | `dns_cache_negative_entries_short_circuit_failures` | Passed | 失败结果缓存 5s，第二次不再查 |
| DNS 私有地址拒绝 | `dns_cache_rejects_and_caches_private_only_answers` | Passed | 私有答案被拒绝并缓存 |
| DNS LRU | `dns_cache_is_lru_bounded` | Passed | capacity=2，LRU 淘汰验证 |
| DNS 失败失效 | `dns_cache_invalidate_drops_entry` + 代码检查 `src/vless.rs:628` | Passed（单元级） | 连接失败路径会 `dns.invalidate(domain, port)`；没有覆盖“真实连接失败后再次查询”的集成测试，属覆盖边界 |
| 429 退避与锁释放 | `deliver_releases_lock_and_backs_off_on_429` | Passed | mock HTTP 首请求 429、次请求 204；验证 429 后批次回 NotSent、安排退避、发送返回后锁可立即获取 |
| 5xx/Unknown 分类 | `traffic_status_classification_matches_retry_policy` | Passed | 429=(可安全重试, 非 permanent)；5xx=(false,false)→Unknown；4xx permanent |
| NotSent 合并 | `merge_collapses_adjacent_not_sent_only`、`merge_respects_user_limit` | Passed | 只合并相邻 NotSent，且不超过 500 用户/批 |
| Unknown 不合并 | `unknown_batches_never_downgrade_after_429`、`unknown_outcome_is_replayed_only_with_idempotency` | Passed | Unknown 保持 batch_id，不参与合并；无幂等时丢弃 |
| 批次有界 | `chunking_splits_by_user_limit`、`take_next_waits_for_backoff_and_marks_sending` | Passed | 500 用户分片、发送前标记 Sending、退避期内不重发 |
| spool 单飞 | `spool_writer_is_single_flight_and_flushes_latest` | Passed | 50 次提交被合并为 1 次写，落盘为最新状态 |
| spool 旧格式 | `spool_format_stays_version_compatible` | Passed | 版本仍为 1；旧 JSON 无 `attempts/next_attempt_unix` 可加载并补 0 |
| spool 原子落盘 | 无对应测试 | **未覆盖** | 实现 `src/node.rs:700-723` 为临时文件 + `sync_all` + `rename`；测试未断言原子性 |
| TaskTracker 停机 | `tracker_drain_waits_for_sessions`、`tracker_drain_times_out_then_force_cancel_finishes`、`node_shutdown_closes_inflight_connections` | Passed | 等待排水、超时后强制取消、监听关闭在途连接 |
| WS 半关闭（origin 先 FIN） | `websocket_origin_fin_does_not_truncate_client_tail` | Passed | origin shutdown 后客户端 tail-1/tail-2 仍送达 |
| WS 半关闭（client Close） | `websocket_client_close_keeps_last_upload` | Passed | Close 前最后一帧仍送达，随后 EOF |
| semaphore 扩容 | `connection_limit_adjusts_in_place` | Passed | 2→5 可用 permit 增加，5→3 回收空闲 permit |
| semaphore 缩容 | `connection_limit_shrink_never_cuts_live_sessions` | Passed（有行为偏差） | 4→2、4 个 permit 全在用时无法回收；旧连接释放后可用 permit 回到 4，见“开放问题” |
| VLESS 固定头单读 | `truncated_vless_header_fails_without_hanging`、`vless_header_addons_are_rejected_in_one_read` | Passed | 22 字节一次读取；截断不挂起；addons 明确拒绝 |
| 缓冲池复用 | `pooled_buffers_are_reused_with_the_requested_size` | Passed | 同尺寸复用同一指针，不同尺寸单独分配 |
| accept 退避 | `accept_backoff_doubles_and_caps`、`log_limiter_emits_once_per_window_with_count` | Passed | 5ms 起倍增，上限 1s；日志限速窗口计数 |
| config watcher stat 短路 | `stat_fingerprint_detects_changes`、`watcher_snapshot_skips_unchanged_file`、`watcher_snapshot_reports_unreadable_without_updating` | Passed | mtime+size 不变返回 Unchanged（不读不哈希）；变化后重新读取；读取失败不更新指纹 |
| TLS 会话恢复默认关闭 | `session_resumption_is_disabled_by_default`、`session_resumption_issues_usable_tickets_when_enabled`、`session_resumption_does_not_affect_certificate_loading` | Passed | 默认 ticketer 不启用；开启后可用且重建复用；不影响证书加载 |
| TCP keepalive | `tcp_keepalive_is_enabled_on_accepted_stream` | Passed | accepted stream 上 `SO_KEEPALIVE=true`；15s/4 次为代码常量，0 值跳过设置在 `listener.rs:196-205`、`bridge.rs:121-126` |

## 三、Linux e2e（真实入口）

使用工作区源码在 `build-host` 构建 debug 二进制，按仓库原样脚本执行。证据：`test-evidence/e2e-linux-build.md`。

| 脚本 | 结果 |
|---|---|
| `tests/e2e.sh` | Passed（`E2E_PASS requests=20 reports=4`） |
| `tests/e2e_tls.sh` | Passed（`TLS_E2E_PASS requests=36`） |
| `tests/e2e_limits.sh` | Passed（`LIMITS_E2E_PASS elapsed_ms=1102 reports=4`） |
| `tests/e2e_config.sh` | Passed（`CONFIG_E2E_PASS log2=100`） |
| `tests/e2e_report.sh` | Passed（`REPORT_E2E_PASS total=36000 pushes=3 alive=7`） |
| `tests/e2e_encryption.sh` | Passed（`ENC_E2E_PASS`） |
| `tests/e2e_acme.sh` | Passed（`ACME_E2E_PASS http_cert=2063 dns_cert=2067 cf_calls=3`） |
| `tests/xhttp_gateway_e2e.sh` | Passed（`XHTTP_GATEWAY_PASS`） |
| `tests/xhttp_two_user.sh` | Passed（`XHTTP_TWO_USER_PASS mode=packet-up`） |
| `tests/xhttp_scale.sh` | Passed（`levels=100 1000 5000 restart=0 rust_restart=0 batch=0`） |
| `tests/interop_xray.sh` | Passed（官方 Xray 26.11.9，`INTEROP_ALL_PASS`） |
| `tests/xhttp_real_ip.sh` | Passed（`FAIL_CLOSED_OK` + `XHTTP_REAL_IP_PASS mode=stream-up`） |
| `tests/xhttp_loopback_smoke.sh`（默认含 UDP） | **Failed**：UDP echo 超时；节点日志 `unsupported VLESS address type 0`；Xray 走 `v1.mux.cool`/XUDP |
| `tests/xhttp_loopback_smoke.sh`（`SKIP_UDP=1`，packet-up/stream-up/stream-one） | Passed（三种模式 TCP/HTTP 全通过） |

UDP 失败已用基线 `c5925a4` 复现同样错误，并查到 `docs/benchmark-results/2026-11-30-xhttp-loopback-poc.md` 的既有 No-Go 记录，**不是本批次回归**。但 §4.3 的“脚本全部成功”严格口径因此不成立。

## 四、基准（Windows 仅冒烟，不作验收）

证据：`test-evidence/bench-l3-quick.log`、`test-evidence/bench-l3-full.log`、`test-evidence/bench-l2-pump.log`、`test-evidence/bench-proto-criterion.log`。

### L3 完整档（`--full --rounds 3`）对比实现方预览值

| workload | 预览 p50 / p99 | 本次 p50 / p99 | 变化（>5% 标注） |
|---|---|---|---|
| W11 connect+handshake | 427.7 / 500.0 us | 473.4 / 486.2 us | p50 **+10.7%**；p99 -2.8% |
| W12 1 MiB single session | 0.801 / 0.867 ms；1249.1 MiB/s | 0.851 / 0.983 ms；1175.8 MiB/s | p50 **+6.2%**；p99 **+13.4%**；吞吐 **-5.9%** |
| W13 1 session | 1.64 / 1.76 ms；611.5 MiB/s | 1.390 / 1.506 ms；719.5 MiB/s | p50 -15.2%；p99 -14.4%；吞吐 +17.7% |
| W13 40 sessions | 23.08 / 24.26 ms；1732.8 MiB/s | 23.245 / 23.309 ms；1720.8 MiB/s | p50 +0.7%；p99 -3.9%；吞吐 -0.7% |
| W13 200 sessions | 155.48 / 157.00 ms；1286.3 MiB/s | 116.710 / 127.355 ms；1713.6 MiB/s | p50 -24.9%；p99 -18.9%；吞吐 +33.2% |
| W13 1000 sessions | 809.09 / 1036.38 ms；1236.0 MiB/s | 905.035 / 948.909 ms；1104.9 MiB/s | p50 **+11.9%**；p99 -8.4%；吞吐 **-10.6%** |

快速档（默认 1/8/32，5 轮）本次两次运行差异也很大：W11 p50 417.7 / 408.2 us，W12 p50 0.784 / 0.811 ms，W13-1 p50 1.514 / 1.630 ms（第二次 p99 11.13 ms），W13-32 p50 17.878 / 18.419 ms。预览快速档 W11 为 780.7 us、W12 为 1.515 ms，与本次相差约一倍，说明 Windows 本机噪声/条件差异显著。

**判定**：Windows 数字只作冒烟。当前与预览值存在多处 >5% 波动，且方向不一致（有改善也有回退），不能据此判断性能收益或回退；需要在 Linux 构建机做同机 before/after（至少 5 轮、报 P50/P99）后才能形成验收结论。

### Linux 补充尝试（非验收）

在 `build-host`（Intel Xeon E5-2690 v4，32 vCPU 拓扑，共享机）上另外构建 release 版 L3 基准并运行：

- 首次 `--full` 因默认 `ulimit -n 1024` 在 1000 会话档失败（`Connection reset by peer`）；提高到 65535 后完成。
- 完整档 3 轮：W11 p50 940.3 us / p99 1130.7 us；W12 p50 3.86 ms / p99 4.02 ms（259.3 MiB/s）；W13 1/40/200/1000 = 45.06/95.33/316.48/1596.85 ms，RSS 8.5 MiB。
- 随后快速档 5 轮：W11 p50 926.3 us / p99 1996.7 us；W12 p50 8.19 ms / p99 45.47 ms（122.0 MiB/s），同一二进制在数分钟内变化近一倍。
- 结论：该共享机未隔离、无 before 基线，W13 1 会话档还出现 45 ms 的固定量级异常；这些数字只能证明“可运行”，不能作为性能验收或回退判据（证据：`test-evidence/linux-l3-quick.log`、`test-evidence/linux-l3-full.log`）。

### L2 / proto bench

- `bench_l2_pump`：W7 handshake median 465.0 us；W9 1 MiB single session 0.68 ms / 1465.0 MiB/s；W10 8 并发扩展 1/2/4/8 workers = 1.00x/1.64x/2.98x/3.82x。
- `cargo bench --bench proto_bench`：criterion 全部完成，例如 W1 179.62 ns、W3 12.306 us、W4 AES-NI 973.56 ns、W5 AES-NI 746.08 ns、W6 583.80 ns（区间中位数）；日志无敏感信息。

## 五、配置默认值与版本

证据：`test-evidence/defaults-and-negative-checks.txt`。

| 项 | 期望 | 实际 |
|---|---|---|
| `dns_cache_ttl_secs` | 默认开启，正 TTL 30s、负 TTL 5s、LRU 4096 | `30`；`DNS_NEGATIVE_TTL=5s`；`DNS_CACHE_CAPACITY=4096` |
| `tcp_keepalive_secs` | 默认 60s，interval 15s，retries 4，0 可关 | `60`；`TCP_KEEPALIVE_INTERVAL=15s`、`TCP_KEEPALIVE_RETRIES=4`；0 时跳过 `apply_tcp_keepalive` |
| `ws_heartbeat_secs` | 0（未改动） | 0 |
| `connection_idle_timeout_secs` | 0（未改动） | 0 |
| `max_connections` | 4096（未改动） | 4096 |
| `relay_buffer_size` | 32768（未改动） | 32768 |
| `udp_idle_timeout_secs` | 60（未改动） | 60 |
| `tls_session_resumption` | 默认关闭且未被改动 | `false`，单测确认 ticketer 不启用 |
| 版本 | 0.2.3-rc1 | `version = "0.2.3-rc1"` |
| 提交/tag | 不新增 | HEAD 仍为 `c5925a4`；HEAD 无 tag；工作区未提交 |

旧配置兼容：e2e 使用的 JSON 均未包含 `TcpKeepaliveSecs`/`DnsCacheTtlSecs`，节点正常启动并完成全部 e2e，说明新增字段按 `#[serde(default)]` 可选加载。

## 六、功能验收与覆盖边界

| 项 | 结果 | 证据/边界 |
|---|---|---|
| 429 面板 mock：上报不持锁、批次有界 | Passed（单元级） | `deliver_traffic` 在 HTTP 请求前释放 reporter 锁（`src/node.rs:1204-1213`），返回后再取；测试验证 429 后锁可立即获取、批次回 NotSent 并退避；批次上限 500 用户、每轮最多 8 批。**边界**：未测量“用户轮询/Xray 同步”在慢 429 响应期间的端到端延迟 |
| Happy Eyeballs | Partial（黑洞场景 unverified） | `connect_happy_fails_over_within_one_budget` 用“首个地址立即 refuse + 次地址可用”验证预算内连到可用地址；`interleave_prefers_first_family_and_alternates` 验证族交错；DNS 缓存单测用注入 resolver 计数验证重复查询命中。**未验证**：真正的 TCP 黑洞（SYN 丢弃）场景，以及“约 1×timeout 内连通”的耗时断言 |
| WS 半关闭尾部上传 | Passed | `websocket_origin_fin_does_not_truncate_client_tail`、`websocket_client_close_keeps_last_upload` 均为真实 tokio-tungstenite 双向流测试 |
| 配置 watcher：mtime/size 不变不读不哈希、变化后重载 | Passed | 3 个 watcher 单测 + `e2e_config.sh` 真实文件热重载/失败回滚/监听恢复 |
| 新增基准文档/日志敏感信息 | Passed | `docs/benchmark-results/2026-12-04-l3-windows-preview.md` 仅含聚合数字与命令；证据日志无 Token/UUID/密码/订阅 URL/节点 IP |

## 七、负向检查

| 检查 | 结果 |
|---|---|
| 默认值未变 | Passed：与 HEAD `c5925a4` 对比，除新增可选字段 `TcpKeepaliveSecs=60`、`DnsCacheTtlSecs=30` 外，`ws_heartbeat_secs`/`connection_idle_timeout_secs`/`max_connections`/`relay_buffer_size`/`udp_idle_timeout_secs`/`tls_session_resumption` 均无默认行变化 |
| 旧配置可加载 | Passed：e2e 配置均未包含新增字段，7 个核心 e2e 正常启动 |
| spool 版本 | Passed：`SPOOL_VERSION=1`；旧 JSON 加载测试通过；批大小仍 500、Unknown 240s、permanent 丢弃语义未变 |
| 面板 API | Passed：`src/panel.rs` 零改动；5 个端点路径与 HEAD 完全一致；e2e 请求日志与 mock 面板断言通过 |
| 协议 | Passed：`proto/`、`tests/` 零改动；VLESS 头布局测试通过；官方 Xray 26.11.9 `interop_xray.sh` 全部通过 |
| 新增依赖 | 仅将已锁定的 `socket2 0.6.5` 提升为直接依赖（`Cargo.lock` 仅增加一行），无新下载版本 |

## 八、开放问题与必须先修项

### 1. semaphore 热降容不收敛（需修复或书面豁免）

- 复现：`cargo test --workspace connection_limit_shrink_never_cuts_live_sessions -- --nocapture`。
- 现象：容量 4、4 个 permit 全在用时执行 `adjust_connection_limit(4, 2)`，可用 permit 为 0；释放 4 个旧连接后可用 permit 回到 **4**，不是 2。原因是 `forget_permits` 只能回收当时空闲的 permit，已在用连接归还的 permit 不会再次被收回。
- 影响：繁忙节点热降 `MaxConnections` 后，待旧连接自然退出，实际容量回到旧上限，降容目的落空；与“只限制新接入”的设计表述不一致。
- 建议：若该场景在发布范围内，改为带“当前上限”判定的连接准入器，或在每次 permit 归还时再次校正；若接受该限制，请负责人书面确认并在文档中写明。

### 2. §4.3 要求的新增 e2e 断言缺失

`tests/` 零改动；429 退避、SIGTERM 排水、WS 半关闭尾部上传、DNS 竞速目前只有单元测试。建议补齐以下最小 e2e 断言，或由负责人明确豁免：

- mock 面板首请求 429，验证下一轮退避与不重复计费；
- 发送 SIGTERM 后，在途连接完成尾部传输并在 `drain_timeout` 内退出；
- origin FIN 后客户端继续上传，服务端完整收到；
- 首个地址黑洞/失败、次地址可用时，连接在约 1×timeout 内建立且域名二次查询命中缓存。

### 3. spool 原子落盘无测试

实现正确性只能靠代码检查（临时文件 + `sync_all` + `rename`）。建议增加故障注入/中断测试：写入过程中崩溃或 rename 前失败，重启加载旧文件且不出现半写 JSON。

### 4. XHTTP UDP/mux 已知未实现

- `xhttp_loopback_smoke.sh` 默认失败，基线同样失败；`docs/benchmark-results/2026-11-30-xhttp-loopback-poc.md` 已记录 No-Go。
- 处理建议：在本批次验收范围中明确写出 `SKIP_UDP=1` 的 TCP/HTTP 口径；UDP/XUDP 适配单独立项，不能作为本批次回归。

### 5. 性能结论未成立

Windows 预览多次运行波动大，且与本次结果多处相差 >5%（W11 p50 +10.7%、W12 p99 +13.4%、W13-1000 p50 +11.9% 等）。需在 Linux 构建机同机、同配置做 before/after 至少 5 轮，记录 P50/P99/吞吐/RSS，才能判断是否满足 §5 的 P99 门禁。

## 九、覆盖缺口与可选后续

| 缺口 | 影响 | 建议 |
|---|---|---|
| Happy Eyeballs 黑洞 + 1×timeout 实测 | 只有“首个地址 refuse”单元证据 | 用临时防火墙/网络命名空间构造 SYN 丢弃，或增加可注入连接器的计时测试 |
| 429 慢响应期间用户轮询/Xray 同步延迟 | 未端到端测量锁外网络是否拖住其他循环 | 用延迟 mock 面板 + 并发请求做一次集成测试 |
| `max_connections` 热更新 e2e | 只验证了单测；未验证监听器不重建、已有连接不断 | 在 `e2e_limits.sh` 增加上限调高/调低场景 |
| Windows 基准 | 非验收证据，噪声大 | Linux 同机 before/after；按 `docs/benchmark-spec.md` §6 归档 |
| e2e 原始日志 | 含测试专用 UUID，未入库 | 保留在远程 `/tmp`，报告只引用脱敏后的通过标记 |

## 十、证据索引

- `test-evidence/quality-gates.txt`：fmt/clippy/build/test 命令与退出码
- `test-evidence/cargo-test-full.log`：`cargo test --workspace` 全量日志
- `test-evidence/targeted-tests.txt`：按名称筛选的针对性测试输出
- `test-evidence/defaults-and-negative-checks.txt`：默认值、版本、API/协议、敏感信息检查
- `test-evidence/bench-l3-quick.log`、`bench-l3-quick-run2.log`、`bench-l3-full.log`、`bench-l2-pump.log`、`bench-proto-criterion.log`：Windows 基准原始输出
- `test-evidence/linux-l3-quick.log`、`linux-l3-full.log`：Linux 共享机补充基准（非验收）
- `test-evidence/e2e-linux-build.md`：Linux e2e 命令、通过标记、UDP 失败基线复现
- `test-evidence/semaphore-shrink-caveat.txt`：semaphore 降容行为与代码/测试断言
