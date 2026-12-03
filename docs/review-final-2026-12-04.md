# 最终轮聚焦复评：counters 冲洗、e2e DNS/账单/脱敏、vless debug 日志

- 复评日期：2026-12-04
- 评审对象：在本轮改动前工作区（21 个 tracked 文件，+4166/−536）之上的**最终轮新增改动**：
  - `src/state.rs::TrafficCounters::take_all`（+39 行）
  - `src/node.rs::flush_counters_to_reporter` / `flush_residual_counters` 及 `stop()` 调用点
  - `src/vless.rs::connect_happy` 两条 debug 日志
  - `tests/e2e_resilience.sh` 重写（DNS 确定性夹具、脱敏、PASS/SKIP 语义、429 计费断言）
  - `tests/e2e_origin.py` 新增 `--host`
  - `README.md` / `CHANGELOG.md` 补充
- 需求基线：`docs/optimization-plan-2026-12-04.md`；上一轮输入：`docs/review-round2-2026-12-04.md`、`docs/test-report-round2.md`
- 评审性质：只读。除本文件外未修改任何文件、未提交、未打 tag。

## 0. 复核方法与实测

- 逐行读本轮全部新增/修改代码与脚本；对照上一轮文档逐项核销。
- 本机（Windows，非验收环境）实跑：
  - `cargo fmt --check` → exit 0
  - `cargo clippy --workspace --all-targets --offline -- -D warnings` → exit 0
  - `cargo test --workspace --offline` → **207 passed / 0 failed / 1 ignored**（11+9+17+162+5+3），与实现方声明一致；`docs/test-evidence/final/quality-test.log` 同值
- 静态检查：`bash -n tests/e2e_resilience.sh` 通过；`e2e_origin.py`、`vless_ws_probe.py` 通过 Python AST 解析。
- 脱敏函数实测（用脚本内同一组 sed 表达式跑样本）：UUID、`x-v2node-batch-id:`、`token=...`、URL 均被替换；**带引号的 JSON（`"ApiKey":"..."`）与 `key = value`（等号前有空格）不被替换**（见 §3 发现 M-2）。
- 版本/标签/提交：`Cargo.toml` 仍 `0.2.3-rc1`；HEAD 仍 `c5925a4`；无新 tag、无新提交。
- 本轮 `docs/test-evidence/final/` 只有 Windows 质量门禁、targeted 单测和 redact 自测；**没有** `e2e_resilience.sh` 在 build-host 的运行记录。

## 1. counters 冲洗（state.rs / node.rs）—— 闭环

**`take_all`（state.rs:134-147）**
- 逐 entry 对 `up`、`down` 各做一次 `swap(0, Relaxed)`，返回非零项。与 `storage()` 写入并发时，任一增量要么落在 swap 前（本次带走）、要么落在 swap 后（留给下一次 take），**每字节恰好归属一次**；`take`/`take_all` 都用 swap，二者并发也不会重复。
- 过滤 `up > 0 || down > 0`；`Vec` 预分配按 DashMap len，无 panic 路径。测试 `traffic_counters_take_all_drains_each_entry`（state.rs:512-532）覆盖多 entry、零 entry 不返回、二次 take 为 0。

**`flush_counters_to_reporter`（node.rs:1488-1528）**
- 只对 `state.users.get(&uuid)` 存在的用户结算；未知/已移除 uuid 不建批次（注释与 `apply_users` 的“移除时已结算”约定一致，属有意丢弃，非新增损失）。
- `i64::try_from(up).unwrap_or(i64::MAX)` 饱和转换；`bytes` 用 u64 饱和累加；`reporter.add_all` 内部仍是饱和加，面板请求体与 `total` 由 B1 的 uid 聚合保证一致。
- 结算后立即 `enqueue_pending` + `write_spool_if_dirty`：即使共享 drain deadline 已过，批已入内存队列并提交 spool 快照；`finish_traffic` 末尾的 1s `flush_spool` 会等待落盘（前提：配置了 `TrafficSpoolPath`；默认空路径时只能在内存中等待最后一次推送，退出即丢——见 M-6）。
- 日志 `node_id/users/bytes`，**不含 UUID**（node.rs:461-465）。

**stop() 顺序（node.rs:589-598）**
`links.close_all() → flush_residual_counters() → requeue_inflight_traffic() → drain_traffic_until(deadline) → abort_all()`，与任务要求一致。
- 与 report_loop 的竞态：report_loop 在 abort_all 前仍存活，其 `state.counters.take(&uuid)` 与本函数 `take_all` 都是 swap，互斥；report_loop 的 counters→reporter 搬运与 flush 的 add_all 都在 reporter 锁内串行，不会双计。`apply_users`（poll，已被 abort 但可能仍在跑）同时只会是“take 先或 take_all 先”，同样互斥。
- 极端窗口：poll 在 `users.apply` 移除用户之后、`counters.take` 之前被 abort，而 flush 恰好把该 uuid 的计数换走并在 `users.get` 处丢弃——这些字节在“poll 被 abort”的既有路径下本来就无法归属（基线同样会在退出时丢失），非本轮新增损失，记为残余风险 R-4。
- 测试 `residual_counters_are_flushed_once_and_spooled`（node.rs:2947-2997）真实覆盖：只结算已知用户（`(1,30)`）、unknown uuid 不建批、二次调用为 `(0,0)`、内存批次与 spool 内容一致。

结论：**counters 冲洗实现正确、无重复计费、无新增丢失路径；闭环。**

## 2. e2e_resilience.sh —— 静态复核可接受，DNS 段逻辑正确

**DNS 确定性夹具（291-393）**
- 双地址：`198.18.255.1`（黑洞）与 `198.18.255.2`（lo 别名，origin `--host` 绑定），`/etc/hosts` 写**两行**并保证黑洞行在前（`write_hosts`，323-328）。
- 两条黑洞路径：优先 `iptables -I OUTPUT 1 -d 198.18.255.1/32 -j DROP`（真实静默丢 SYN），失败回退 `ip route replace blackhole ...`（快速失败路径）。
- 解析顺序预检：`getent ahostsv4` 取首地址；不是黑洞则**交换一次**行序再验；仍不确定则 `dns=skip` 并给出真实原因（329-336）。这消除了上一轮“127.0.0.1 被当别名”的确定性缺陷。
- 行为断言：节点日志必须出现 `tcp connect attempt ... 198.18.255.1`（证明先尝试黑洞）；若日志出现该地址的失败（快速失败路径）则只校验总预算 ≤6000ms；静默丢包路径额外要求 `elapsed ≥ 250ms`（证明 300ms Happy Eyeballs 分级后才启动可用地址）；第二次 probe 再验缓存路径可用（348-367）。
- PASS/SKIP 语义：只有 `DNS_RESULT=pass` 才打印 `RESILIENCE_E2E_PASS dns=pass`；否则打印 `RESILIENCE_E2E_PASS_WITH_SKIP dns=skip reason="..."`（389-393），**不存在 DNS 未验证却输出裸 PASS 的路径**（grep 全脚本仅 390 一处裸 PASS）。
- 清理：`trap cleanup EXIT` 覆盖 hosts 行、iptables 规则、blackhole 路由、lo 别名（59-75）；DNS 段末尾再清理一次（379-386）。`set -e`/`fail` 退出都会触发 trap。

**429 计费断言（186-250）**
- 保留 `PUSHES ≤ 8` 的有界性断言；新增“恢复后恰好一次 200”与“总额 20000 字节”断言：用 `requests.log`（method path status）与 `reports.log`（path body，写在状态判定之前）按序配对，只对 200 求和。
- 可靠性前提成立：push 由 `deliver_lock` 串行、mock 单进程；alive 请求在 `reports.log` 中被 `endswith("/push")` 过滤；探针 payload 10000 → 上/下行各 10000，总额 20000 与 `WS_PROBE_OK` 的载荷一致；即使 429 窗口把流量拆成多个 NotSent 批，`merge_not_sent` 会把相邻批合并为一次 200 推送，`accepted==1` 不会误判。
- 结论：该断言能同时捕获“重复计费（accepted>1）”与“少计（total<20000）”。

**脱敏（40-57）**
- `fail()` 只输出经 `redact` 处理的 `node.log`/`mock.out` tail；覆盖 UUID、`X-V2Node-Batch-Id`、`token/api_key/password/secret=...`、完整 URL。上一轮实测的 batch UUID 泄漏已消除。
- 覆盖缺口见 M-2（带引号 JSON / 等号前空格）。

**其它**
- `e2e_origin.py --host`（66-72）实现正确，DNS 段用 lo 别名绑定；其余阶段默认 `127.0.0.1` 不变。
- 端口 20021/18091 仍固定（M-8）。
- 第二轮报告 §七 的三条“必须先修”（DNS 夹具、fail 泄漏 UUID、非 root 假 PASS）在本轮脚本中均已对应修复；但**脚本尚未在 build-host 实跑**（M-1）。

## 3. vless debug 日志与文档

- `connect_happy` 新增两条日志（vless.rs:572 `tcp connect attempt failed`、592 `tcp connect attempt`），均为 `debug!`，字段仅 `target`（解析后的 `IP:port`）与 `io::Error`；不含域名、凭据或 UUID。默认 `Log.Level=info`（config.rs:41），生产默认不输出；debug 下每次尝试两条、无分配热点，性能影响可忽略。与既有 UDP debug 日志（`target = %session.target`）风格一致。结论：可接受；隐私注意点见 M-9。
- README 更新了 `MaxConnections` 热更新语义、`DrainTimeoutSecs` 的 counters 冲洗与 +2s 收尾、keepalive/DNS 缓存字段与内存估算；CHANGELOG 增加 counters 冲洗条目。内容与实现一致（唯一措辞注意点：spool 未配置时只在内存，见 M-6）。

## 4. 发现分级

### Blocker
- 无。

### Major
- 无（产品代码与脚本逻辑均未发现需阻断的问题）。

### Minor（本轮相关）

- **M-1 固定版 e2e 未在 build-host 实跑**：`docs/test-evidence/final/` 无 `e2e_resilience.sh` 运行产物；上一轮报告 §七 要求“修复并重跑后才能给 DNS 竞速 e2e 结论”。静态审计表明脚本行为正确（dns=pass 或诚实 PASS_WITH_SKIP），但 **`dns=pass` 目前没有证据**。建议在 build-host 上以 root 跑一次并归档通过标记（若因解析顺序输出 PASS_WITH_SKIP，按“诚实 skip”记录，不得计为 DNS 竞速通过）。
- **M-2 脱敏不覆盖带引号 JSON 与空格等号**：`tests/e2e_resilience.sh:46` 的正则要求 key 后紧跟 `=`/`:`，实测 `{"ApiKey":"sekret"}`、`"token": "x"`、`api_key = abc` 不会被替换（`redact-selftest.txt` 只覆盖了 `token=` 形式）。当前 `fail()` 只转储 node.log/mock.out，实际不含此类格式，故暂无泄漏；建议把正则改为 `"?[[:space:]]*[=:][[:space:]]*"?` 形式并给 selftest 增加引号样本。
- **M-3 DNS 缓存命中仍未证明**：第二次 probe 只断言成功（362-367），未区分“命中缓存”与“重新解析”。建议复用上一轮的“缓存命中=第二次耗时显著更小/日志计数”断言。
- **M-4 getent 与节点 getaddrinfo 顺序可能不一致**：预检用 `getent ahostsv4`，节点用 glibc `getaddrinfo`；若两者排序不同，探针可能因“可用地址先连上”而 `elapsed<250ms` → **失败（false FAIL）**，不会 false PASS（安全方向）。建议失败时同时输出 `getent` 结果与节点 `tcp connect attempt` 序列便于诊断。
- **M-5 `PASS_WITH_SKIP` 退出码为 0**：脚本仅在文本上区分 skip；验收脚本若只看 exit code 会把“DNS 未测”当通过。建议验收口径显式 grep `dns=pass`，或 skip 时返回专用退出码。
- **M-6 spool 未配置时 counters 冲洗只在内存**：默认 `TrafficSpoolPath` 为空，`write_spool_if_dirty` 直接返回（node.rs:1519-1526）；若最后一次推送失败，冲洗的 counters 在退出时丢失。README 已提示 `kill -9` 会丢窗口，但未点明“spool 未配置”这一条件；建议补一句。
- **M-7 SIGKILL/崩溃不触发 EXIT trap**：iptables DROP、blackhole 路由、lo 别名、hosts 行会残留在测试机（`trap cleanup EXIT` 只在正常退出/可捕获信号时执行）。测试机可接受，建议在 CI 前置清理或 runbook 注明。
- **M-8 e2e 固定端口**：20021/18091 仍固定，共享构建机上有冲突风险；建议支持环境变量覆盖。
- **M-9 debug 日志含目标 IP:port**：`connect_happy` 日志为解析后的目标地址（用户访问目的地在 debug 级可见）；默认 info 关闭，与既有日志一致；如需更严隐私可在 release 文档强调生产保持 `Log.Level=info`。
- **M-10 Linux 测试计数未复跑**：本轮声明 207 与本机/最终证据一致（Windows）；Linux 会再叠加 2 个 `cfg(unix)` 用例（`spool_files_are_private_and_leave_no_temp_file`、`existing_private_key_permissions_are_corrected`），预期 209；`test-report-round2.md` 里的 “Linux 207” 是上一轮数字，最终轮无 Linux cargo test 记录。
- **M-11 文档残留**：`test-report-round2.md` §七 的三条待修项已在本轮修复，但该报告未加注“final 轮已闭环”；`docs/test-evidence/semaphore-shrink-caveat.txt` 仍是旧结论；工作区仍有游离文件（`get-packet.html`、`docs/progress-review-2026-11-29.md`）。建议 final addendum + 提交前清理。

## 5. 兼容与默认值复核

| 项 | 结果 |
|---|---|
| `ws_heartbeat_secs=0`、`connection_idle_timeout_secs=0`、`max_connections=4096`、`relay_buffer_size=32768`、`udp_idle_timeout_secs=60` | 未变（config.rs:137-145） |
| TLS 会话恢复默认关闭 | 未变（config.rs:150） |
| spool 版本/格式 | `SPOOL_VERSION=1` 未变；本轮只在 `load_spool` 之外新增 counters 结算，不改格式 |
| 面板 API/协议、PROXY v2、XFF | 未变（本轮无相关改动） |
| 版本/依赖/提交 | `0.2.3-rc1`；依赖仍只有上一轮 `socket2 0.6.5`；HEAD `c5925a4`，无 tag、无提交 |
| 新增配置 | 仍是带默认值的可选字段（`TcpKeepaliveSecs`/`DnsCacheTtlSecs`），无必需环境变量/隐藏开关 |
| 计费语义 | counters 冲洗只把“本会延迟到下一推送周期”的计数提前结算；`node_report_min_traffic` 的累计语义不变（低于阈值时仍延迟，flush 只发生在停机） |

## 6. 最终结论

- **产品代码：可接受。** counters 冲洗的并发与计费语义正确（swap 互斥、无重复、未知 uuid 不建批、deadline 后仍入队/spool），stop 顺序符合要求；vless 日志为 debug、无敏感字段；207 passed / 0 failed / 1 ignored 本机复跑通过；默认值/版本/协议未变。
- **验收脚本：静态可接受。** DNS 夹具、双黑洞路径、解析顺序预检、行为断言、PASS/SKIP 语义、cleanup 与 429 计费断言均正确；不再存在“DNS 未验证却裸 PASS”或“DNS 确定性失败”的问题。
- **唯一待办（验收动作，不是代码缺陷）：** 在 build-host 上实跑一次 `tests/e2e_resilience.sh` 并归档输出。预期为 `RESILIENCE_E2E_PASS dns=pass`（Happy Eyeballs 分级被日志与 ≥250ms 证明），或 `RESILIENCE_E2E_PASS_WITH_SKIP dns=skip reason=...`（属任务允许的诚实 skip，但不得计为 DNS 竞速通过）。在完成该次运行前，DNS 竞速 e2e 的结论应写作“已实现、待执行”，不能写作“已通过”。

## 7. 残余风险

1. 固定版 `e2e_resilience.sh` 尚未在 build-host 执行（M-1）；`dns=pass` 无证据。
2. 脱敏正则对引号 JSON / 空格等号形式不覆盖（M-2）；当前转储来源暂无此类格式，属防御性缺口。
3. DNS 第二次 probe 未证明缓存命中（M-3）；getent 与 getaddrinfo 顺序差异可能导致 false FAIL（M-4）。
4. 被 abort 的 poll 若停在 `apply_users` 中间，被移除用户的残留计数可能无处归属（既有行为，非新增；flush 对未知 uuid 有意丢弃）。
5. spool 未配置时 counters 冲洗只在内存（M-6）；`kill -9`/SIGKILL 不触发清理与最终 flush（M-7）。
6. 性能结论仍缺 Linux 同机 before/after；XHTTP UDP/mux 仍为既有 No-Go；面板对 `X-V2Node-Batch-Id` 的去重仍需真实面板验证。
