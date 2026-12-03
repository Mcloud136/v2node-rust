# 第二轮修正独立复评：v2node-rust 2026-12-04 优化批次

- 复评日期：2026-12-04
- 评审对象：`HEAD c5925a4` + 工作区未提交改动（20 个 tracked 文件，+4000/−522；新增 `src/limits.rs`、`tests/e2e_resilience.sh`、`tests/vless_ws_probe.py`、`tests/e2e_origin.py`）
- 需求基线：`docs/optimization-plan-2026-12-04.md`；上一轮报告：`docs/test-report.md`
- 评审性质：只读复评。除本文件外未修改任何文件、未提交、未打 tag。
- 结论摘要：**B1 / M1 / M2 / M3 全部闭环；m1/m2/m4/m5/m6/m7/m8/m9/m10 全部闭环；产品代码未发现新的 blocker/major。**
  唯一未闭环项是验收基建：新增的 `tests/e2e_resilience.sh` DNS 竞速段存在确定性写法错误，且本轮没有任何 Linux 实跑证据。因此整体判定见 §9：**暂不可进入验收（阻塞项在验收脚本，不在产品代码）**。

## 0. 复核方法与实测

- 逐文件读取本轮全部 20 个 tracked 改动、4 个新增源码/测试文件、`docs/test-report.md`、`docs/test-evidence/round2/*`，对照上一轮评审记录逐条核对。
- 本机（Windows，非验收环境）实跑：
  - `cargo fmt --check` → exit 0
  - `cargo clippy --workspace --all-targets --offline -- -D warnings` → exit 0
  - `cargo test --workspace --offline` → **205 passed / 0 failed / 1 ignored**（11+9+17+160+5+3），与实现方声明一致；`docs/test-evidence/round2/quality-test.log` 记录同值
- Linux e2e：本轮证据目录 `docs/test-evidence/round2/` 只有 Windows 质量门禁与 targeted 单测日志，**没有**新增 e2e 的 build-host 运行记录；上一轮 `docs/test-evidence/e2e-linux-build.md` 的源码 SHA 对应第一轮包，早于本轮脚本。

## 1. B1（合并批次重复 uid 丢账）—— 闭环

**实现核对**
- `unique_users`（node.rs:717-719）按去重 uid 计数；`merge_not_sent` 的合并上限改为 `unique_users(left ∪ right) <= MAX_BATCH_USERS`（node.rs:1026-1027），语义与“每批最多 500 个用户”一致。
- `aggregate_entries`（node.rs:722-737）用 `BTreeMap<i32,(i64,i64)>` 对同名 uid 做 `saturating_add` 求和，合并结果 entries 内 uid 唯一（node.rs:1035）。
- `take_next_outgoing` 由 entries 1:1 生成 `traffic` 并据此计算 `total`（node.rs:1180-1201）；`report_traffic` 侧再加一层防御聚合：`data.entry(uid).or_insert([0,0])` + 饱和累加（panel.rs:795-801）。即使加载到第一轮遗留的重复 uid spool，请求体与 `total` 也一致（两侧都按 uid 求和）。
- 饱和边界一致：entries 先按 uid 饱和合并，请求体对唯一 uid 再加一次；`total` 对合并后 entries 求和，三者相等。

**测试证据**
- `merge_aggregates_duplicate_uids_instead_of_dropping_bytes`、`merge_saturates_duplicate_uid_totals`、`merge_limits_by_unique_users_not_raw_entries`（node.rs:2329-2408）覆盖求和、饱和、唯一用户上限。
- `merged_duplicate_uid_batches_send_the_summed_body`（node.rs:2892-2918）使用真实 mock panel 捕获 **HTTP body**，断言 `body["7"] == [15,27]`；`panel.rs` 另有真实 HTTP 用例断言重复 uid 求和与 `X-V2Node-Batch-Id` 透传。
- 结论：**无覆盖、无丢字节、无双重计数**；B1 关闭。

## 2. M1（max_connections 缩容不收敛）—— 闭环

**实现核对**
- `ConnectionLimiter`（limits.rs:22-89）：`max`/`active` 两个 `AtomicUsize`；`try_acquire` 严格 `active < max`，CAS 循环（compare_exchange_weak, AcqRel/Acquire）；`max == 0` 为不限制；`ConnectionPermit::drop` 仅 `fetch_sub(1)`。
- **无 Notify、无等待队列**：准入是 try-only，满额即丢弃连接，因此不存在“丢唤醒/忙等/取消安全”问题；`try_acquire` 在 `set_max` 并发时最多可能多放行/误拒 1 个连接，属一次性、有界的瞬态，不破坏“已有连接不断、新连接立即受限、释放后严格收敛”的语义。
- 集成：listener.rs:208、bridge.rs:144 使用 `try_acquire`，permit 随会话任务生命周期持有（`let _permit`）；`NodeManager::apply_config` 复用同一 `Arc` 并 `set_max`（node.rs:2107-2118）。
- Bridge 热更新：`same_plan` 仅在 Arc 身份变化或 bind 变化时重绑（node.rs:1685-1697），N→M（双方 >0）不重绑；`BridgeListener::update` 整体替换 `BridgeState{config,context}`（bridge.rs:204-206），keepalive/limiter 对后续 accept 生效。
- 测试：4 活跃→缩 2→逐条释放→严格只允许 2 个新接入→churn 后仍不超 2（limits.rs:107-142）；扩容立即生效、0 不限制（144-170）；Bridge 热更新不重绑（bridge.rs:358-390）。

**残余（minor）**
- `0 ↔ N` 上限开关会新建/丢弃 limiter 对象：Bridge 因此仍会重绑一次（短暂 accept 空窗），且 N→0→N 过渡期旧在途连接不计入新 limiter。属边缘且不可完全避免的语义，建议文档注明。

## 3. M2（停机无上界）—— 闭环

**实现核对**
- `stop()`（node.rs:529-586）顺序：停接入（仅 cancel accept token）→ `abort_poll` → `timeout_at(deadline, disable_all)` → `tracker.close + timeout_at(deadline, wait)` → 强制 cancel + 1s 兜底 → 关链路表 → `requeue_inflight_traffic` → `drain_traffic_until(deadline)` → `abort_all`。
- 统一绝对 deadline：`drain = drain_timeout.max(1)`（node.rs:530-531）；`deliver_traffic_until` 对 `deliver_lock`、spool `flush`、HTTP 请求全部 `timeout_at(deadline, …)`（node.rs:1359-1411）；超时请求按“未知结果”应用（idempotency=true → `Unknown` 同 id 重放；false → 按既有“避免双计”规则丢弃）。
- 报告循环 60s 上限（`MAX_DELIVER_BUDGET`）、poll 循环 5s 上限（`POLL_DELIVER_BUDGET`），poll 不再被无界推送拖住（node.rs:651-655）。
- `finish_traffic`（node.rs:1420-1444）：循环派发→`is_empty/has_due_batch` 判定→最终 `requeue_sending` + 1s 有界 flush；注释与实现一致。
- 多节点并发停止：`NodeManager::stop` 使用 `join_all`（node.rs:2134-2138），总耗时由 max 而非 sum 决定。
- 总时长构成：`≤ drain + 1s（强制等待）+ 1s（spool flush）+ accept 循环收敛/abort_all 的少量余量`。README 已写明“DrainTimeoutSecs + 约 2 秒收尾余量”（README.md:131）。称其为“严格上界”略强于事实（收尾两段在共享 deadline 之外），但相对旧版“数分钟级”已是可运营的有界值；e2e 以 drain=4s、断言 ≤7s 验证。

**测试证据**
- `delivery_deadline_bounds_hanging_panel_and_never_leaves_sending`（node.rs:2750-2789）：真实黑洞 panel + 300ms deadline，断言耗时 <2s、内存与 spool 均为 `Unknown`、只发出 1 次请求。
- `finish_traffic_bounds_shutdown_and_persists_unknown`（node.rs:2792-2825）：400ms deadline，断言无 `Sending`、spool 持久化为 `Unknown` 且 batch_id 不变。
- 停机 e2e（tests/e2e_resilience.sh:182-201）已写入（未在 Linux 实跑，见 §7）。

**残余（minor）**
- `finish_traffic` 返回后到 `abort_all` 之间，仍存活的 report 循环理论上可再取一个批次并落盘 `Sending`；进程退出后下次启动 `load_spool` 会把 `Sending` 转 `Unknown`（node.rs:1082-1086），不会永久滞留。若要“磁盘上也不留 Sending”，可先 abort 再 flush。

## 4. M3（热重载 Sending 滞留）—— 闭环

**实现核对**
- `requeue_sending`（node.rs:1211-1224）：`Sending → Unknown`，保留 `batch_id` 与 `unknown_since_unix`，`attempts+1` 并按 2s 起退避设置 `next_attempt_unix`；`idempotency=false` 时后续 `take_next_outgoing` 仍按既有规则丢弃，不重放。
- `apply_config`：`abort_tasks()` 后立即 `requeue_inflight_traffic()` 再排水（node.rs:306-313）；`stop()` 在 `abort_all` 之前也先 requeue（node.rs:579）。
- 启动恢复路径一致：`load_spool` 将 `Sending` 转 `Unknown` 并补 `unknown_since`（node.rs:1081-1087）；`abandon_send`（node.rs:1228-1245）处理“deadline 在请求发出前触发”的情形，回 `NotSent`（或原 `Unknown`）并清零退避，避免误标未知。

**测试证据**
- `aborted_report_batch_replays_with_same_batch_id`（node.rs:2828-2889）：真实 abort 在途请求（mock panel 以 Notify 确定已收到请求），requeue 后同 id 重放成功并删除 spool。
- `requeued_sending_without_idempotency_is_not_replayed`（node.rs:2921-2933）：非幂等时 Unknown 被丢弃，符合“避免双计”语义。
- 结论：不存在“进程内永久滞留到 240s 后静默丢弃”的窗口；M3 关闭。
- 注意：requeue 带 2s 退避，停机排水本身不会在同一次退出内重放该批（`has_due_batch` 为假即退出），而是落盘留给下次启动/重启后的报告循环——与设计一致，但“停机内完成重放”并非承诺。

## 5. 其余 minor 修复复核（m1/m2/m4/m5/m6/m7/m8/m9/m10）

| 项 | 判定 | 证据 |
|---|---|---|
| m1 DNS 失效/负缓存文案/key | 闭环 | `DnsEntryValue::{Resolved, LookupFailed, PrivateOnly}`（vless.rs:303-312），文案区分“lookup failed recently / private or unavailable”（438-460）；`invalidate` 有单测（2189-2202），失败/私网文案有单测（2240-2290）。key 仍为 `(domain,port)`，但缓存归属单个 `VlessContext`，任意 Runtime 变化都会新建 context+空缓存（注释固化该契约，vless.rs:294-300）；可接受，属“靠不变量保证”的隐式约束 |
| m2 Xray 集合对账 | 闭环 | `reconcile_sidecar` 改为比较 `HashSet<email>`（xray_runtime.rs:208-252），同数不同集也会重建；`reconcile_detects_same_count_different_set` 验证删除 stale+重建；`sync_5000_users_is_bounded_and_add_only_on_restart`（779-810）真实 5000 用户、无 sleep |
| m4 WS Close 快速收敛 | 闭环 | inbound 收到 Close 经控制通道通知 outbound 立即回 Close（listener.rs:600-607、644-660）；`websocket_client_close_converges_without_waiting_for_drain`（2216-2234）在 5s drain 下断言 <1s 收敛。控制通道 `try_send` 不阻塞，通道满时退化为 drain 超时（有界），无死锁 |
| m5 Bridge 原子热更新 | 闭环 | `BridgeState{config,context}` 单 ArcSwap 原子替换（bridge.rs:99-110、204-206）；accept 每连接读取最新 state；`hot_update_swaps_config_without_rebinding`（358-390）断言 keepalive 生效且 socket 未重绑。注释所称“上限变化不再重绑”仅对 N→M 成立（0↔N 例外，见 §2 残余） |
| m6 网关日志限速 | 闭环 | TLS 握手超时 warn 走 `TLS_TIMEOUT_LOG`（xhttp_gateway.rs:38-40、137-153）；accept 日志仍限速 |
| m7 spool 加固 | 闭环 | 临时文件创建即 0600（OpenOptionsExt::mode，node.rs:779-787）、rename 后 fsync 父目录（796-806）、`SPOOL_FLUSH_TIMEOUT=1s`（656-657）；单飞 `flush` 文档注明调用方必须有 deadline（886-889）。新增 `spool_replace_is_atomic_when_the_new_snapshot_fails`（2539-2561，临时路径被目录占用时旧 spool 不变）与 `spool_files_are_private_and_leave_no_temp_file`（2564-2583，0600+无残留，`cfg(unix)`） |
| m8 基准 CSV 字段 | 闭环 | 新增 `cpu`/`os`/`command` 字段（bench_l3_loopback.rs:285-333），符合计划“含 commit/CPU/OS/命令” |
| m9 文档一致性 | 闭环 | README 增补内存估算与 DrainTimeout 语义（README.md:131 等）、e2e 列表（196）；config.example.json 增补 `TcpKeepaliveSecs/DnsCacheTtlSecs`（48-49）；CHANGELOG 记录第二轮修复；无新增必需环境变量/隐藏开关（`env::var` 仅出现在既有 xray_api 测试辅助中） |
| m10 测试质量 | 闭环 | generation 测试改用 `Notify`（xray_runtime.rs:756-777）并断言“被超越的 pass 提前停止（upserts<600、records<200）”；5000 用户与 spool/合并测试均无固定 sleep；新增测试包含正/负/边界（饱和、唯一用户上限、临时文件失败、非幂等不重放） |

## 6. 新发现（按分级）

### Major

**E1｜`tests/e2e_resilience.sh` DNS 竞速段写法错误，且本轮无 Linux 实跑证据（验收基建，非产品代码）**
- 位置：tests/e2e_resilience.sh:228（`echo "198.18.1.1 127.0.0.1 $DNS_NAME # $HOSTS_TAG" >> /etc/hosts`）；跳过逻辑 222-224；总 PASS 251。
- 证据/影响：按 `/etc/hosts(5)` 单地址语法，该行只建立 `dns-race-e2e.test → 198.18.1.1` 一条映射，“127.0.0.1”被当作主机名别名。因此以 root 实跑时目标只有黑洞地址，`TcpConnectTimeoutSecs=2` 后必然失败于 `DNS race connection failed`——脚本无法通过；而以非 root/容器只读 `/etc/hosts` 运行时该段打印 SKIP，脚本末尾仍打印 `RESILIENCE_E2E_PASS`，形成“DNS 段未测也总 PASS”的假阳性。
- 另：`docs/test-evidence/round2/` 无该脚本在 Linux 的通过记录；因此计划 §4.3 的“DNS 竞速”断言实际上既未证明、当前也无法证明。
- 建议修复（最小改动）：改成两行并保持黑洞地址在前，例如
  `198.18.1.1 $DNS_NAME # tag` 与 `127.0.0.1 $DNS_NAME # tag`；总 PASS 行区分 `dns=pass|skip`，验收口径要求 `dns=pass`；在 build-host 上实跑并把通过标记归档到 round2 证据。

### Minor（均不阻塞代码合入）

1. **e2e 429 段未断言计费金额**：e2e_resilience.sh:172-179 只断言“分类为可重试、退避、请求数 ≤8、无丢弃日志”，未用 mock 的 `reports.log`（mock_panel.py:79 已记录 body）验证“该 uid 的总量最终恰好上报一次”。建议补一条求和断言，才能证明“不重复计费”。
2. **e2e 固定端口**：20021/18091（e2e_resilience.sh:21-22）在共享构建机上有冲突风险；建议沿用可配置 `PORT/PANEL` 环境变量约定或随机空闲端口。
3. **DNS 缓存命中未证明**：第二次 probe 只要求成功（237-242），未区分“命中缓存/重新解析”。可断言第二次耗时显著小于第一次或检查节点日志。
4. **M2 总时长措辞**：node.rs:516-517 注释称“严格 wall-clock 上界约 drain+2s”；实际强制等待 1s 与 spool flush 1s 在共享 deadline 之外，另有 accept 收敛/abort_all 余量。属可接受近似，建议注释改为“≈ drain + 2s + 少量收敛余量”。
5. **requeue 后不在停机内重放**：`requeue_sending` 给 2s 退避（node.rs:1219-1221），`finish_traffic` 在 `!due` 时退出（1429）。语义正确（落盘待下次启动），但应在停机文档中写明“停机不重试未知批，重启后按幂等规则重放”。
6. **finish 之后仍可能落盘 Sending（窗口）**：finish_traffic 返回→abort_all 之间 report 循环理论上可再取批；启动路径会转 Unknown（node.rs:1082-1086）。建议先 abort 再最终 flush，或在文档标注。
7. **预先存在：停机不冲洗 `NodeState.counters`**（node.rs:1820-1834 只在 report_loop 定时搬 counters；stop 只排 reporter）。每次 SIGTERM/热重载可能丢失“上次推送以来”的计量（默认推送间隔 60s；`node_report_min_traffic>0` 时可能更多）。本轮未引入、也未修复；建议作为下一项，把 counters 在 stop/apply_config 中先搬入 reporter 再排水。**计费丢失风险，建议尽快排期。**
8. **Xray 对账改为每轮拉全量 email 集合**（xray_runtime.rs:219-225）：每次 sync/reconcile 一次 `ListInboundUsers`，5000 用户约数百 KB/60s/节点。正确性换成本，可接受；可在节点数多时改增量哈希/计数+抽样。
9. **0↔N 上限过渡**：创建新 limiter 时旧在途连接不计入、Bridge 重绑一次（node.rs:2111-2118、1685-1697）。边缘语义，建议文档注明。
10. **CAS vs set_max 瞬态**：缩容瞬间最多多放行 1 个连接；扩容瞬间最多误拒 1 个（limits.rs:55-75）。与“立即生效”的严格定义有 1 个连接的偏差，可接受。
11. **`sync_5000` 的 5s 墙钟断言**（xray_runtime.rs:788-793）：无 IO、5s 余量充足，但仍有理论上的慢机抖动风险；可改为统计断言或放宽。
12. **spool 0600 测试仅 `cfg(unix)`**：本机 Windows 未执行该用例；依赖 Linux CI 覆盖。
13. **仓库卫生**：`get-packet.html`、`docs/progress-review-2026-11-29.md` 仍为游离未跟踪文件；`docs/test-report.md` 与 `docs/test-evidence/semaphore-shrink-caveat.txt` 是上一轮结论（“semaphore 降容偏差待确认”“tests/ 零改动”），本轮已过时，提交前应加注“round2 已闭环”或保留为历史并明确日期。

## 7. 兼容与默认值核对

| 项 | 结果 |
|---|---|
| `ws_heartbeat_secs=0`、`connection_idle_timeout_secs=0`、`max_connections=4096`、`relay_buffer_size=32768`、`udp_idle_timeout_secs=60` | 未变（config.rs:137-145；config.example.json:33-41） |
| TLS 会话恢复默认关闭 | `tls_session_resumption: false` 未变（config.rs:150） |
| spool 版本 1 / 格式 | `SPOOL_VERSION=1` 未变；`attempts/next_attempt_unix` 仍 `serde(skip)`；旧文件加载测试保留（node.rs:2492 起） |
| 面板 API/协议 | `panel.rs` 仅新增请求体按 uid 求和与测试；路径、字段、`X-V2Node-Batch-Id` 语义未变 |
| PROXY v2 / XFF | `bridge.rs::read_proxy_v2` 与 listener XFF 逻辑未改 |
| 版本/依赖 | `Cargo.toml` 仍 `0.2.3-rc1`；依赖仅上一轮新增的 `socket2 0.6.5`（与 lock 一致），`limits.rs` 仅用 std |
| 提交/tag | 无（HEAD 仍 `c5925a4`） |
| 默认开启的两个新行为 | `TcpKeepaliveSecs=60`、`DnsCacheTtlSecs=30` 默认开启，可配 0 关闭；CHANGELOG/README/config.example 已记录，符合既定“开箱即用+可回退”偏好 |
| 安全/敏感信息 | 新增日志未见 token/密钥/URL；e2e 使用随机 UUID、`ApiKey: "test"`、`/tmp` 临时目录、`/etc/hosts` 清理；`node2.example.com` 为既有 e2e 约定的 Host 校验域名，非凭据 |

## 8. 对新增 e2e 的独立结论

| 脚本 | 结论 |
|---|---|
| `tests/e2e_resilience.sh` | 429/SIGTERM/WS 半关闭三段设计合理、断言真实（真实 HTTP mock、真实 SIGTERM、真实 origin FIN+尾部上传）；**DNS 段因 `/etc/hosts` 写法错误不可通过，且非 root 时 SKIP 仍打印总 PASS**；无本轮 Linux 实跑证据。判定：**不可作为验收证据，直至修复并在 build-host 实跑通过** |
| `tests/e2e_origin.py` | 模式与记录逻辑正确；echo 模式用 0.15s 静默判读完整 payload，在极端调度抖动下有截断风险（本机回环影响很小） |
| `tests/vless_ws_probe.py` | RFC6455+VLess 固定头实现正确（IPv4/IPv6/域名分支、掩码、Ping/Pong、Close）；不打印 UUID/payload；“origin FIN 后继续上传”场景刻意在收到服务端 Close 后发送数据帧，属测试所需的“对抗式”客户端行为，脚本内已注明 |

## 9. 最终结论

- **产品代码：可接受。** B1、M1、M2、M3 及 m1/m2/m4–m10 全部有代码与测试证据闭环；未发现新的 blocker 或产品代码 major；质量门禁（fmt/clippy/build/test 205/0/1）本机复跑通过。
- **批次整体：暂不可进入验收。** 唯一阻塞项是 **E1（验收基建）**：`tests/e2e_resilience.sh` 的 DNS 段写法错误、非 root 时静默跳过仍总 PASS，且本轮新增 e2e 没有任何 Linux 实跑证据。计划 §4.3 的“DNS 竞速/429 退避/SIGTERM 排水/WS 半关闭”e2e 门禁因此不成立。
- 进入验收的前置条件：
  1. 修正 `e2e_resilience.sh` DNS 段（两行 hosts 映射）并让总 PASS 区分 `dns=pass/skip`；
  2. 在 build-host 构建机实跑四段 e2e 并归档通过标记（含 `RESILIENCE_E2E_PASS` 与各段编号），补 429 计费求和断言；
  3. 更新/加注上一轮 `docs/test-report.md` 与 `semaphore-shrink-caveat.txt` 的过时结论；
  4. 明确排除项：XHTTP UDP/mux（既有 No-Go，已复现基线一致）、性能结论（仍缺 Linux 同机 before/after）。

## 10. 残余风险（非本轮阻塞）

1. 停机/热重载不冲洗 `NodeState.counters`（预先存在，计费丢失窗口为一个推送间隔，见 Minor 7）。
2. Xray `disable_all` 超时后可能留下部分未禁用的 sidecar 用户（node.rs:543-557），进程重启后重新对账可收敛。
3. 幂等重放依赖面板实际遵守 `X-V2Node-Batch-Id`（服务端去重），仓库内无法验证；需在验收时用真实面板确认。
4. XHTTP UDP/mux 仍不可用（与基线一致，非本批回归）。
5. 性能（P99/RSS）仍无 Linux 同机 before/after，P3-1 仅部分闭环。
