# 第二轮验收报告：v2node-rust 0.2.3-rc1 修正

- 验收日期：2026-12-04
- 测试对象：`HEAD c5925a4` + 第二轮未提交修正（20 个修改文件、`src/limits.rs` 与 3 个新测试文件；版本仍 `0.2.3-rc1`，无提交、无新 tag）
- 需求基线：`docs/optimization-plan-2026-12-04.md` §4
- 环境：
  - Windows 10.0.26200 x64：fmt/clippy/build/test、L3 基准
  - Linux 构建机 `build-host`：x86_64、rustc/cargo 1.100.1、Python 3.14.4、Xray 26.11.9；按上一轮 `BIN=... bash tests/...` 方式构建并执行
- 源码一致性：工作区源码包 SHA-256 `4bd7ea8af523aa54e8be8182c50250f30d3251b56531cfc97860a29eb70b553b`，远程解包后相同；远程二进制 `v2node-rust --version` = `0.2.3-rc1`

## 结论

**有条件接受。**

B1/M1/M2/M3 的产品修正均有非空单元/集成测试覆盖并通过；Windows 205/0/1、Linux 207/0/1 全绿；12 个既有 Linux e2e 全部通过；XHTTP 默认 UDP/mux 仍为已知 No-Go。阻断“完全接受”的问题是**新增的 `tests/e2e_resilience.sh` 本身**：其 DNS 段 `/etc/hosts` 夹具写错，官方脚本在 DNS 段必失败；即使改成两行，解析顺序也把 `127.0.0.1` 排在前，未真正验证“黑洞首地址 + 可用次地址”的竞速。该问题属于测试交付物缺陷，不是已观测到的产品回归，但必须修复并重跑后才能给 DNS 竞速的 e2e 结论。

## 一、本机质量门禁

证据：`test-evidence/round2/quality-gates.txt`（汇总）、`quality-fmt.log`、`quality-clippy.log`、`quality-build.log`、`quality-test.log`。

| 检查 | 命令 | 结果 |
|---|---|---|
| 格式 | `cargo fmt --all -- --check` | **Passed**，exit 0 |
| Lint | `cargo clippy --workspace --all-targets -- -D warnings` | **Passed**，exit 0 |
| 构建 | `cargo build --workspace` | **Passed**，exit 0 |
| 测试 | `cargo test --workspace` | **Passed：205 passed / 0 failed / 1 ignored** |

Windows target 分布：

| target | passed | failed | ignored |
|---|---:|---:|---:|
| `v2node-proto` lib | 11 | 0 | 0 |
| `v2node-proto` `handshake_contract` | 9 | 0 | 0 |
| `v2node-rust` lib | 17 | 0 | 0 |
| `v2node-rust` main 单测 | 160 | 0 | 1 |
| `xhttp_gateway` bin 单测 | 5 | 0 | 0 |
| doctests（proto） | 3 | 0 | 0 |
| **合计** | **205** | **0** | **1** |

唯一 ignored 仍为 `xray_api::tests::live_xray_api_smoke`（`requires a live loopback Xray API`）。

Linux `build-host` 上 `cargo test --workspace`：**207 passed / 0 failed / 1 ignored**（main 162 passed + 1 ignored）。Linux 比 Windows 多 2 个 `cfg(unix)` 测试：

- `node::tests::spool_files_are_private_and_leave_no_temp_file`（本轮新增）
- `tls::tests::existing_private_key_permissions_are_corrected`（既有）

因此“Linux 另有 1 个 cfg(unix) 测试”若指**新增**的 cfg(unix) 测试则准确；若指总数差，则实际差 2。

## 二、定向测试（已按名称运行）

完整输出：`test-evidence/round2/targeted-tests.txt`。下列测试均有实际断言，不是空测试或 sleep 竞态。

### B1：重复 uid 聚合

| 测试 | 结果 | 关键断言 |
|---|---|---|
| `merge_aggregates_duplicate_uids_instead_of_dropping_bytes` | Passed | 左右批同 uid，合并后 entries 唯一且 upload/download 求和 |
| `merge_saturates_duplicate_uid_totals` | Passed | `i64` 饱和加，不溢出 |
| `merge_limits_by_unique_users_not_raw_entries` | Passed | 合并上限按唯一 uid 计算，而非原始条目数 |
| `merged_duplicate_uid_batches_send_the_summed_body` | Passed | 真实 mock HTTP 面板；请求体 `uid=7` 为 `[15,27]`，且只发 1 次 |
| `panel::tests::report_traffic_aggregates_duplicate_uids_in_body` | Passed | `report_traffic` 防御性聚合；body `7=[15,27]`、`8=[1,2]`，batch id 头保留 |

### M1：连接上限缩容/扩容

| 测试 | 结果 | 关键断言 |
|---|---|---|
| `limits::tests::admits_up_to_max_and_releases` | Passed | 达到 max 后拒绝，释放后可再入 |
| `limits::tests::shrink_is_immediate_and_converges_to_the_new_cap` | Passed | 4 个 permit 全在用时 `set_max(2)`，新接入立即拒绝；释放到 2 仍拒绝；全释放后最多 2，再 churn 也不超过 2 |
| `limits::tests::expand_takes_effect_immediately` | Passed | 2→5 后立即可接纳到 5，第 6 个拒绝 |
| `limits::tests::zero_means_unlimited` | Passed | `max=0` 不限制 |

补充代码检查：`ConnectionLimiter` 为 `max/active` 原子计数 + RAII permit；`NodeManager::apply_config` 复用同一对象并 `set_max`，listener/bridge 无需重绑。**边界**：未在 build-host 做真实进程的 4→2 热更新 e2e；`0→N` 时旧连接未计数，属于过渡期语义，未测试。

### M2：停机/投递截止

| 测试 | 结果 | 关键断言 |
|---|---|---|
| `delivery_deadline_bounds_hanging_panel_and_never_leaves_sending` | Passed | 面板黑洞；deadline 300ms；实际 <2s 返回；批次为 Unknown（非 Sending）；spool 落盘为 Unknown；只发 1 次 |
| `finish_traffic_bounds_shutdown_and_persists_unknown` | Passed | 黑洞面板；deadline 400ms；实际 <2s；无 Sending；spool 持久化 Unknown；batch id 保留 |

补充：build-host 的 `e2e_resilience.sh` SIGTERM 段（正常面板）测得节点日志 `shutdown signal received → node runtime stopped` = **1.828s**，小于 `DrainTimeoutSecs(4)+3`。**边界**：未做“面板黑洞 + 完整进程 stop”的端到端测试，M2 的完整 stop 仍有单测/组件级边界。

### M3：上报任务 abort 后同 batch id 重放

| 测试 | 结果 | 关键断言 |
|---|---|---|
| `aborted_report_batch_replays_with_same_batch_id` | Passed | 真实 mock 面板 + `task.abort()`；requeue 后为 Unknown；重放请求头两次均为同一 batch id；成功后 spool 删除 |
| `requeued_sending_without_idempotency_is_not_replayed` | Passed | 无幂等时 Unknown 保持丢弃语义，不重放 |

**边界**：未做配置热更新触发 abort 的完整进程 e2e。

### 其它定向点

| 验收点 | 测试 | 结果 |
|---|---|---|
| DNS 正/负/TTL/LRU/失效 | `dns_cache_caches_positive_answers_and_expires` 等 5 个 | Passed |
| Xray 同数不同集 | `reconcile_detects_same_count_different_set` | Passed（同数量但不同 email 也触发重建） |
| Xray 5000 用户有界/add-only | `sync_5000_users_is_bounded_and_add_only_on_restart` | Passed（首次 15000 upsert，重启后 0 remove-before-add、15000 fresh add，0.17s） |
| generation 分块 | `generation_guard_discards_superseded_chunks` | Passed（旧 generation 分块不提交） |
| WS Close | `websocket_client_close_keeps_last_upload`、`websocket_client_close_converges_without_waiting_for_drain` | Passed（Close 前最后帧送达；5s drain 配置下 <1s 收敛） |
| Bridge 热更新 | `hot_update_swaps_config_without_rebinding` | Passed（limiter 指针相同、keepalive 生效、local_addr 未变） |
| spool 原子（Windows） | `spool_replace_is_atomic_when_the_new_snapshot_fails` | Passed（rename 失败保留旧文件） |
| spool 原子/权限（Linux） | 同上 + `spool_files_are_private_and_leave_no_temp_file` | Passed（0600、无 `.tmp` 残留） |
| spool 旧格式 | `spool_format_stays_version_compatible` | Passed（version=1，旧 JSON 可加载） |
| 默认值/TLS | `resilience_defaults_are_enabled_and_configurable`、`session_resumption_is_disabled_by_default` | Passed |

## 三、Linux e2e

证据：`test-evidence/round2/e2e-linux-build.md`。

### 12 个既有脚本：全部 Passed

`e2e.sh`、`e2e_tls.sh`、`e2e_limits.sh`、`e2e_config.sh`、`e2e_report.sh`、`e2e_encryption.sh`、`e2e_acme.sh`、`xhttp_gateway_e2e.sh`、`xhttp_two_user.sh`、`xhttp_scale.sh`、`interop_xray.sh`、`xhttp_real_ip.sh` 均 exit 0，标记分别为 `E2E_PASS` / `TLS_E2E_PASS` / `LIMITS_E2E_PASS` / `CONFIG_E2E_PASS` / `REPORT_E2E_PASS` / `ENC_E2E_PASS` / `ACME_E2E_PASS` / `XHTTP_GATEWAY_PASS` / `XHTTP_TWO_USER_PASS` / `XHTTP_SCALE_PASS levels=100 1000 5000` / `INTEROP_ALL_PASS` / `XHTTP_REAL_IP_PASS`（另有预期的 `FAIL_CLOSED_OK`）。

### XHTTP loopback

- 默认（含 UDP）：rc=1，UDP echo 超时，节点日志 `unsupported VLESS address type 0`；已知 XUDP/mux No-Go（上一轮已在干净 `c5925a4` 复现，`docs/benchmark-results/2026-11-30-xhttp-loopback-poc.md` 有记录）。
- `SKIP_UDP=1`：packet-up / stream-up / stream-one 三种模式全部 `XHTTP_LOOPBACK_SMOKE_PASS`。

### `e2e_resilience.sh`：官方脚本 Failed（DNS 夹具 bug）

官方脚本（未修改）运行结果：**rc=1**，前三段通过，DNS 段失败：

| 段 | 结果 | 关键数字/标记 |
|---|---|---|
| 429 退避有界 | Passed | `push` 请求 **4** 次（脚本阈值 ≤8）；1 次 `keeping it for retry` + `retry_in_secs`；无 “dropping the batch” |
| SIGTERM 排水 | Passed | 节点日志 `shutdown signal received` → `node runtime stopped` = **1.828 s**（阈值 DrainTimeout 4 + 3 = 7s） |
| WS 半关闭尾部上传 | Passed | origin `tail.hex` 含 `TAIL-1234TAIL-5678-MORE`（hex 匹配） |
| DNS 竞速 | **Failed** | `RESILIENCE_E2E_FAIL: DNS race connection failed (blackhole first address + usable second)` |

根因（测试脚本 bug）：

```bash
echo "198.18.1.1 127.0.0.1 $DNS_NAME # $HOSTS_TAG" >> /etc/hosts
```

`/etc/hosts` 第一列才是地址；该行把 `127.0.0.1` 和 `$DNS_NAME` 都当成 `198.18.1.1` 的别名。受控验证 `getent ahosts dns-race-e2e.test` 与 `getaddrinfo` 都只返回 `198.18.1.1`，没有可用次地址，因此连接必失败。脚本 trap 已恢复 `/etc/hosts`（`HOSTS_CLEAN`）。

**诊断性复跑（临时副本，未入库）**：把该行改成两行（`198.18.1.1 $DNS_NAME` 与 `127.0.0.1 $DNS_NAME`）后，脚本 rc=0、`RESILIENCE_E2E_DNS_PASS elapsed_ms=239`。但另做顺序验证发现 `getaddrinfo` 返回顺序是 `127.0.0.1` 在前、`198.18.1.1` 在后；239ms 小于 300ms Happy Eyeballs 间隔，说明该诊断**直接连到了 127.0.0.1**，并未验证黑洞首地址的 failover。因此 DNS 竞速 e2e 仍为 **unverified**；产品层只有 `connect_happy_fails_over_within_one_budget`（首地址 refuse）和 `interleave_prefers_first_family_and_alternates` 单元证据。

**非 root 运行**：rc=0，输出 `RESILIENCE_E2E_SKIP: dns-race (requires root and a writable /etc/hosts)`，没有 `RESILIENCE_E2E_DNS_PASS`，随后仍打印总体 `RESILIENCE_E2E_PASS`。没有伪造 DNS PASS 行，但按任务“非 root 不应假 PASS”的口径，总体 PASS 仍构成假阳性（DNS 段未执行却得到 PASS），判 **Fail（语义）**；需要专用退出码或 `PASS_WITH_SKIP` 标记。

## 四、日志/卫生检查

| 项 | 结果 |
|---|---|
| `/etc/hosts` 清理 | Passed：官方失败、诊断、非 root 运行后均无 `v2node`/`dns-race`/`acme-test` 残留 |
| 临时目录清理 | Passed：本轮 `/opt/v2node-round2`、`/tmp/r2-*`、`/tmp/v2node-e2e*`、`/tmp/v2node-xhttp-*` 已删除；仅保留上一轮既有 capability 目录 |
| 测试 UUID | `e2e_resilience.sh` 每次生成随机 UUID 且成功路径不打印；`vless_ws_probe.py` 也不打印 UUID |
| 测试凭据 | mock 面板/ApiKey 仅使用字面量 `test` 与随机 TEST-ONLY UUID；无真实 Token/密码/订阅 URL |
| 失败日志 UUID | **Failed（卫生项）**：官方 DNS 失败时 `fail()` 打印原始 `node.log`，实测其中出现 batch UUID。新增测试的失败路径不是 UUID-free |
| 基准文档/日志 | 无 Token/UUID/密码/订阅 URL/节点 IP；新基准 CSV 增加了 CPU/OS/command 字段，均为本机信息 |

## 五、配置/兼容

证据：`test-evidence/round2/defaults-and-negative-checks.txt`。

| 项 | 实际 |
|---|---|
| DNS 缓存 | 默认开启：`dns_cache_ttl_secs=30`；负 TTL `5s`；LRU `4096` |
| TCP keepalive | 默认 `60s`，interval `15s`，retries `4`；`0` 时跳过 `apply_tcp_keepalive` |
| `ws_heartbeat_secs` | 0（未变） |
| `connection_idle_timeout_secs` | 0（未变） |
| `max_connections` | 4096（未变） |
| `relay_buffer_size` | 32768（未变） |
| `udp_idle_timeout_secs` | 60（未变） |
| `tls_session_resumption` | 默认 `false`（未变；单测确认 ticketer 不启用） |
| 版本 | `0.2.3-rc1`；HEAD `c5925a4`；无新 tag；无提交 |
| 旧配置 | e2e 配置均未包含 `TcpKeepaliveSecs`/`DnsCacheTtlSecs`，节点正常启动；`#[serde(default)]` 生效 |
| spool 旧文件 | version=1；旧 JSON 无新增字段可加载 |
| 面板 API | `api/v2/server/config`、`api/v1/server/UniProxy/{user,alivelist,push,alive}` 路径未变；`panel.rs` 仅增加 body 防御性聚合 |
| 协议 | `proto/`、`crates/` 零改动；Xray 26.11.9 `interop_xray.sh` 通过 |

## 六、基准（仅记录波动，不作性能验收）

### Windows（未受控）

| workload | quick（5 轮） | full（3 轮） |
|---|---|---|
| W11 p50/p99 | 383.0 / 881.8 us | 389.1 / 514.0 us |
| W12 p50/p99；吞吐 | 0.783 / 1.027 ms；1277.6 MiB/s | 0.788 / 0.855 ms；1269.7 MiB/s |
| W13 1 | 1.45 / 1.53 ms；691.8 MiB/s | 1.51 / 1.68 ms；661.4 MiB/s |
| W13 8 / 40 | 5.31 / **304.04** ms；1506.7 MiB/s | 28.86 / **323.39** ms；1386.0 MiB/s |
| W13 32 / 200 | 18.39 / 20.22 ms；1739.8 MiB/s | 147.61 / 149.16 ms；1354.9 MiB/s |
| W13 1000 | — | 811.19 / 812.40 ms；1232.8 MiB/s |

异常：quick 8 会话与 full 40 会话的 p99 达 304/323 ms，远高于同一轮 p50；属于 Windows 本机调度/后台噪声，未受控。与第一轮 full 相比，W13-40 p50 +24%、200 p50 +26%、1000 p50 -10%，方向不一致，不能作为回退/收益判据。

### Linux build-host（共享机，未受控）

| workload | quick（5 轮） | full（3 轮） |
|---|---|---|
| W11 p50/p99 | 814.2 / 1934.4 us | 961.7 / 1171.1 us |
| W12 p50/p99；吞吐 | 2.05 / 3.38 ms；487.2 MiB/s | 4.08 / 4.30 ms；244.9 MiB/s |
| W13 1 | 8.90 / 46.90 ms | 45.87 / 46.14 ms |
| W13 8 / 40 | 9.29 / 9.93 ms | 94.49 / 104.49 ms |
| W13 32 / 200 | 82.37 / 86.01 ms | 313.48 / 340.54 ms |
| W13 1000 | — | 1626.23 / 1627.39 ms |
| RSS | 11.3 MiB 采样 | 5.8 MiB 采样 |

同一二进制数分钟内 W12 p50 从 2.05 ms 变 4.08 ms、W13-1 从 8.90 ms 变 45.87 ms，明显未受控；RSS 采样点也不一致。仅证明可运行，不作为性能结论。

## 七、开放问题与必须先修项

### 1. `tests/e2e_resilience.sh` DNS 夹具错误（必须先修）

- 复现：`BIN=... bash tests/e2e_resilience.sh`（root），在 DNS 段失败。
- 期望：黑洞首地址 + 可用次地址，约 1×timeout 内连通，并验证首次地址确实失败。
- 实际：`/etc/hosts` 单行把 `127.0.0.1` 当别名，`getaddrinfo` 只返回 `198.18.1.1`，无次地址。
- 修复建议：改为两行（`198.18.1.1 $DNS_NAME` 与 `127.0.0.1 $DNS_NAME`）；同时验证 `getaddrinfo` 顺序确实把黑洞地址排在前面，或使用可控 resolver；断言“首地址尝试被黑洞/拒绝”与耗时下限（例如 ≥ Happy Eyeballs 300ms 或明确记录首地址失败），而不是只断言总耗时 <6s。
- 影响：DNS 竞速 e2e 目前无效，不能作为 Happy Eyeballs 的验收证据。

### 2. 失败路径日志含 UUID（必须先修/脱敏）

`e2e_resilience.sh` 的 `fail()` 直接 `tail node.log`；官方 DNS 失败时实测输出含 batch UUID。要求新增日志/测试无 UUID，建议在 fail() 中对 UUID 做正则脱敏，或只输出过滤后的错误行。

### 3. 非 root 总体 PASS 语义（判定 Fail，需修）

非 root 时脚本打印 `RESILIENCE_E2E_SKIP` 后仍打印 `RESILIENCE_E2E_PASS`。没有伪造 DNS PASS 行，但 DNS 段未执行却得到总体 PASS，按任务“不假 PASS”口径仍判 **Fail**。建议 SKIP 时返回专用退出码（如 2）或把总体标记改为 `RESILIENCE_E2E_PASS_WITH_SKIP`，并要求验收日志同时含 `dns=pass`。

### 4. 覆盖边界（非产品失败）

- DNS 竞速：e2e unverified；单元测试只覆盖“首地址 refuse”，未覆盖真实 SYN 丢弃的 1×timeout 行为。
- M2/M3：`finish_traffic`/abort 为组件级测试；缺完整进程的“黑洞面板 + SIGTERM”和“配置热更新 abort”e2e。
- M1：4→2 shrink/grow 单元覆盖充分；未做 build-host 真实进程热更新 e2e；`0→N` 过渡期旧连接未计数，未测试。
- B1：单元测试已用真实 TCP mock 校验 body 求和；未在完整节点+面板链路做重复 uid 端到端。

### 5. 基准

Windows/Linux 均未受控；Windows p99 出现 300ms 级尖峰，Linux 共享机同二进制波动近一倍。正式性能验收仍需同机 before/after、至少 5 轮。

## 八、证据索引

- `test-evidence/round2/quality-gates.txt`、`quality-fmt.log`、`quality-clippy.log`、`quality-build.log`、`quality-test.log`
- `test-evidence/round2/targeted-tests.txt`
- `test-evidence/round2/e2e-linux-build.md`
- `test-evidence/round2/linux-cargo-test-summary.txt`
- `test-evidence/round2/defaults-and-negative-checks.txt`
- `test-evidence/round2/hygiene-scan.txt`
- `test-evidence/round2/bench-l3-quick.log`、`bench-l3-full.log`
- `test-evidence/round2/linux-bench-quick.log`、`linux-bench-full.log`
