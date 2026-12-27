# 更新日志

> 版本策略：功能/优化发布使用正式语义版本号；`-rc` 仅用于漏洞/缺陷修复的候选版本。

## v0.2.10 - 2026-12-28

多路径内存效率优化版本：服务端 command 3 数据路径改为零拷贝出站帧/零拷贝目标读/按需 lane 读缓冲，并在 Linux 构建启用 mimalloc（立即归还）；不改变线格式、流控、调度、配置字段与 command 1/2/UDP 行为，现有 v0.2.9 配置与客户端可直接升级。

### 变更

- `6e5b645 perf(multipath): zero-copy outbound frames and target reads`（`src/multipath.rs`）：
  - lane 出站通道改为 `OutFrame`（`Data { offset, flags, payload: Bytes }` / `Control(Bytes)`）；DATA 直接引用会话 `OutSegment` 重传缓存里的同一 `Bytes` 分配，Hedge 副本同样共享；`lane_writer` 用栈上 20 字节帧头 + vectored I/O 写帧（不支持 vectored 的写端如加密流回退为顺序写）。
  - 目标 TCP 读改为读入可复用 `BytesMut` 后 `split().freeze()` 直接成为 `OutSegment.data`（`on_target_bytes`），去掉每帧 16 KiB 栈缓冲拷贝。
  - `serve_lane` 初始读缓冲从 `20+64 KiB` 降为 `20+16 KiB`（协商 DATA 载荷），收到更大帧头才按声明长度增长（`reserve_frame_space`）。
  - `try_send_data` / `send_ack_now` 用固定栈数组选 lane，去掉每帧 `Vec` 堆分配。
  - 新增 5 个单测：排队 DATA 与 segment 共享同一 payload 指针、vectored/非 vectored 写字节一致、控制帧原样写出、lane 缓冲按声明长度增长、零拷贝目标读。
- `bd9ac0b perf(allocator): use mimalloc on Linux with immediate purge`（`Cargo.toml`、`src/main.rs`）：
  - 仅 Linux 构建引入 `mimalloc 3.7.3` 作为全局分配器，并在 `main()` 设置 `mi_option_purge_delay=0`，空闲时把已释放页归还操作系统（Windows 构建不变，无 mimalloc 依赖）。
  - 修复了 v0.2.9 期间发现的空闲 RSS 高水位滞留（16×4×16 MiB 并发 soak 后 musl 分配器停留在 ~63 MB）。

### 实测（2026-12-27/28，srv85 隔离栈 1 vCPU，不触碰生产）

| 版本 | 16×4×16 MiB 并发 soak 峰值 RSS | soak 后空闲 RSS | 顺序 10×16 MiB 下载 / 上传中位 | 16 MiB echo SHA-256 |
|---|---:|---:|---:|---|
| v0.2.9 基线（musl） | 64.9 MB | 63.5 MB | 7.65 / 8.65 MiB/s | 一致 |
| + P1 零拷贝（musl） | 51.2 MB | 51.9 MB | 7.66 / 8.90 MiB/s | 一致 |
| + P2 mimalloc 立即归还（v0.2.10 形态） | 49.8–59.8 MB | **15.1–15.9 MB** | **8.08 / 9.38 MiB/s** | 一致 |

- 每轮 16 并发全部 `ok=16/16`、全部会话 `reason="complete"`（86/86）；无 ERROR/panic。
- 本机 Windows：`cargo fmt --check`、`cargo clippy --all-targets --offline -- -D warnings` 通过（默认构建不含 mimalloc）；`cargo test --offline --bin v2node-rust multipath::` 35 passed。
- 221 Linux 原生门禁（2026-12-28 补跑）：`cargo fmt -- --check`、`cargo clippy --all-targets -- -D warnings` 通过；`cargo test` **211 passed / 0 failed / 1 ignored**；221 musl release 构建成功（`983211f3…`，行为与 Release 制品 `834f0fde…` 一致）。Linux Release 制品由本机 cargo zigbuild + zig 0.17.1 交叉构建（static-pie）。

### 升级说明

- 无配置变更、无协议字节变更；现有 v0.2.9 配置与客户端可直接升级。
- Linux 二进制体积因 mimalloc 增加约 0.4 MB；Windows 构建不链接 mimalloc。
- 实测数据来自 srv85 隔离栈（单核）；多核节点只会在多路径吞吐上受益更多。

### 尚未覆盖

- 四节点生产灰度上线与线上观察（见发布记录）。
- 真实 Cloudflare 前端边界与多 CF 域名入口 lane 分散（同 v0.2.7–v0.2.9 未覆盖项）。

## v0.2.9 - 2026-12-26

发送端 Hedge（头部阻塞段自适应竞速）版本：按 `MClash/docs/multipath-server-contract.md` §4.7（2026-12-26 修订 2）与 `docs/multipath-hedge-design-2026-12-26.md` §2–§3 在服务端 `SessionActor` 实现下载方向（目标 → 客户端）的队头段自适应竞速。帧格式与线上字节不变（仍 ver=1，Hedge 副本就是同 offset、同 payload、`flags=0` 的普通 DATA 帧），不改变 command 1/2 与 UDP 行为，无新增配置项，v0.2.8 配置、客户端与旧客户端可直接升级。

### 变更（`src/multipath.rs`）

- **常量**：`HEDGE_MIN_DELAY=50 ms`、`HEDGE_MAX_DELAY=1500 ms`、`HEDGE_INITIAL_DELAY=300 ms`、`HEDGE_BUDGET_INITIAL=64 KiB`、`HEDGE_BUDGET_DIVISOR=10`、`HEDGE_BUDGET_MAX=512 KiB`、`HEDGE_FACTOR_MIN/MAX=0.5/3.0`、`HEDGE_WIN_FACTOR=0.8`、`HEDGE_LOSS_FACTOR=1.25`、`HEDGE_SUSPEND_WINDOW=16`、`HEDGE_SUSPEND_MIN_SAMPLES=8`、`HEDGE_SUSPEND_WIN_RATE=25%`、`HEDGE_SUSPEND_DURATION=30 s`。
- **状态**：`OutSegment` 新增 `hedge_lane`、`hedge_sent_at`、`retransmitted`、`hedged`；`SessionActor` 新增 `srtt`、`hedge_factor`、`hedge_bytes_sent`、`hedge_fired`、`hedge_wins`、`hedge_losses`、`hedge_outcomes`、`pending_hedge`、`hedge_pause_until`、`hedge_suspend_until`；`MultipathStats` 新增 `hedges/hedge_bytes/hedge_wins/hedge_losses` 四个 `AtomicU64`。
- **RTT 采样**：`handle_ack` 在 trim 前取本次新确认段中最后一个 `!retransmitted && hedge_lane.is_none() && sent_at.is_some()` 的段做 Karn 式采样，`srtt = (srtt*7 + sample)/8`，首样本直接赋值。
- **触发（`check_timers` 内，RTO 判定前）**：`maybe_hedge` 仅在 ≥2 条 lane、队头段为非空 DATA、未 hedge 过且无 `pending_hedge`、未处于暂停/挂起、等待 ≥ `H = clamp(1.5*SRTT*factor, 50 ms, 1500 ms)`（无样本用 300 ms 基准）且 `hedge_bytes_sent + len <= min(512 KiB, 64 KiB + acked/10)` 时，在除主 lane 外 `in_flight` 最小的 lane 上 `try_send` 同 offset 副本；副本计入该 lane `in_flight`，不改变主 `lane/sent_at/rto_anchor/rto`，不计入 `retransmits`；同一 tick 发送副本时把累计 RTO 重传推迟到下次唤醒。
- **结果判定（`handle_ack`，trim 与 RTO 重置之前）**：`pending_hedge.offset_end <= ack` 时，`elapsed <= max(prev_rto, 50 ms)` 判赢（`wins+1`、`factor ×0.8`），否则判输（`losses+1`、`factor ×1.25` 并暂停 `H`）；结果压入 16 样本滚动窗口，样本 ≥8 且 `wins*4 < samples` 时暂停 30 s 并清空窗口。
- **清理与记账**：`trim_segments` 整段弹出/前部裁剪时同时扣减主 lane 与 hedge lane 的 `in_flight`（整段 `len` / 裁剪 `trim`）；RTO 重传置 `retransmitted=true`、先扣减 hedge lane 并清空 `hedge_lane/hedge_sent_at`（`pending_hedge` 保留待 ACK 判定；主 lane 的 `in_flight` 同 lane 重传也正确扣减）；`LaneClosed` 若 `seg.hedge_lane == Some(closed)` 清空副本字段；`next_deadline` 在队头段满足非时间条件时收紧到 `sent_at + H`。
- **可观测**：不新增日志行；仅现有唯一一行 `multipath session closed`（info）追加 `hedges/hedge_bytes/hedge_wins/hedge_losses` 四个字段。不新增配置项/HTTP 端点。生产代码零 `unsafe`、无新增 `unwrap/expect`。

### 测试

- 新增 9 项（`src/multipath.rs`，覆盖设计文档 §5 服务端 1–9）：`hedge_fires_head_segment_copy_on_other_lane_after_delay`、`hedge_win_lowers_delay_and_counts`、`hedge_loss_raises_delay_with_pause`、`hedge_budget_cap_and_ratio_refill`、`hedge_disabled_single_lane_and_fin_and_once_per_segment`、`hedge_low_win_rate_suspends_30s`、`hedge_lane_close_and_rto_retransmit_accounting`、`hedge_dedup_receiver_delivers_once`、`hedge_closed_log_line_appends_hedge_fields`。
- 本机 Windows：`cargo fmt --check` 通过；`cargo clippy --all-targets --offline -- -D warnings` 通过；`cargo test --offline --bin v2node-rust multipath::` **30 passed / 0 failed**（既有 21 项 + 新增 9 项）。本机全量 `cargo test --offline` 中 11 项 config/node spool 测试因本机 `%TEMP%` ACL 失败（与改动无关，既有问题）；lib 17 passed。
- 221 Linux 门禁与 221 制品构建**未执行**：本轮本机网络无法到达 192.168.1.221（ping/22/8089 均超时，路由 192.168.12.0/22 不通）。Linux amd64 static-pie 制品改由本机 `cargo zigbuild`（zig 0.17.1，musl，`RUSTFLAGS="-C relocation-model=pie -C link-arg=-static-pie -C link-arg=-pie"`）交叉构建，ELF 校验 `e_type=3`、无 PT_INTERP，形态与 v0.2.8 一致。
- 实测（2026-12-26 主会话验收）：本地隔离栈（v0.2.9 debug 服务端 + MClash beta.8 debug 客户端 + `bridge_ts.py` 慢 lane 注入）——慢主 lane 16 MiB 下行 `hedges=33 hedge_bytes=509902 hedge_wins=33 hedge_losses=0`（512 KiB 预算上限生效）、正常 64 MiB 8 lane 下行 0.277 s / 231.3 MiB/s 且 `hedges=0`（不误触发）；慢上行 lane 8 MiB 上传客户端 `hedges=32 hedge_bytes=524288 hedge_wins=25 hedge_losses=7`（对称性）。srv85 生产 v0.2.9（2026-12-26 15:08 UTC 部署，备份 `*.bak-0.2.8-20261226-230649`）：经 beta.8 2 MiB 慢链路下载客户端 `lanes=4`、服务端 `hedges=17 hedge_bytes=269583 hedge_wins=16 hedge_losses=1`（约 2.7% 额外流量）；部署后 52 个会话合计 `hedges_sum=17`（仅来自该 2 MiB 会话，其余短会话恒 0）。221 原生 Linux 门禁待补跑（本轮 221 不可达，Linux 制品由本机 zigbuild 交叉构建并在 srv85 校验 `--version`/sha256）。

### 已知限制

- 契约 §4.6 未变部分继续有效；仅 XHTTP stream-up；v1 仅 TCP；真实 Cloudflare 前端边界与多入口 lane 分散尚未验证。
- 221 上的 Linux 门禁（fmt/clippy/test）待 221 可达后补跑；本版 Linux 制品为 Windows 交叉构建（未经 221 原生测试）。

## v0.2.8 - 2026-12-26

资源上限修订版本：按 `MClash/docs/multipath-server-contract.md` 2026-12-26 修订，把每会话 lane 上限从 4 提升到 8，并重算每会话预留与进程预算；空闲会话最后一条 lane 关闭后 TTL 从 45 s 缩短到 5 s，加快内存回收。帧格式与线上字节不变（仍 ver=1），不改变 command 1/2 与 UDP 行为，无新增配置项，v0.2.7 配置与客户端可直接升级。

### 变更（`src/multipath.rs`）

- `MAX_LANES` 4 → 8（主 lane 0 + 最多 7 条 JOIN）；第 9 条 JOIN（lane_id 8）仍以 `REJECT code=5` 拒绝，不影响已有 lane。
- 新增每 lane 预留 `PER_LANE_RESERVE = 256 KiB`（lane_out 队列/读缓冲/元数据估计）；`SESSION_RESERVATION = MAX_RECV_WINDOW(4 MiB) + MAX_RETRANS_BYTES(4 MiB) + MAX_LANES * PER_LANE_RESERVE(2 MiB) = 10 MiB`（10,485,760 B）；`SESSION_MEMORY_BUDGET = MAX_SESSIONS(32) * SESSION_RESERVATION = 320 MiB`（335,544,320 B），`MAX_SESSIONS = 32` 不变。30 并发会话（300 MiB）仍在预算内。
- 新增 `MultipathLimits.last_lane_idle_ttl = LAST_LANE_IDLE_TTL = 5 s`，保留 `LAST_LANE_TTL = 45 s`：最后一条 lane 关闭后，若会话**完全空闲**（`!stalled()`、无 `client_fin_offset`、无半关闭状态，即无在途未确认数据、无乱序重组 gap、无待写目标字节、无 FIN）按 5 s 回收；否则仍按 45 s 等待客户端 `JOIN` 重连/排空。`check_timers` 与 `next_deadline` 使用同一规则，`lanes_empty_since` 语义不变。
- 启动日志 `multipath session quota` 随新值打印 `max_lanes=8`、`memory_budget=335544320`，并新增 `last_lane_ttl=45`、`last_lane_idle_ttl=5`。

### 契约修订引用

- `MClash/docs/multipath-server-contract.md` §4.6（2026-12-26 修订）：每会话 lane 上限 8、预留 ~10 MiB/会话、32 会话/320 MiB、最后 lane 关闭 TTL 45 s（有在途/半关闭）/ 5 s（完全空闲）；§4.2 第 3 条上限 8；§4.5 回收条款同步。

### 测试

- 新增 `resource_limits_match_contract_revision`：断言 `MAX_LANES=8`、`PER_LANE_RESERVE=256 KiB`、`SESSION_RESERVATION=10,485,760`、`SESSION_MEMORY_BUDGET=335,544,320`、`last_lane_ttl=45 s`、`last_lane_idle_ttl=5 s`。
- 新增 `eight_lanes_join_and_ninth_join_rejected_with_quota`：主 lane HELLO 后依次 JOIN lane_id 1..=7 均 `ACCEPT`（lanes=8、`join_ok=7`），第 9 条（lane_id 8）JOIN → `REJECT code=5`（`quota_rejects=1`），会话仍有 8 lane 存活且已有 lane 仍能收发帧（PING/PONG 校验）。
- 新增 `idle_last_lane_frees_in_5s_while_busy_keeps_45s`（缩短 limits：`last_lane_idle_ttl=200 ms`、`last_lane_ttl=2 s`）：①空闲会话最后 lane 断开后在 ~200 ms 级回收、`reserved_bytes` 归零；非最后 lane 断开不触发 TTL；②有在途未确认数据（乱序 gap）的会话最后 lane 断开后不被 idle TTL 回收，在 busy TTL 内可被 `JOIN` 重连恢复并完成；③半关闭（已收客户端 FIN）会话最后 lane 断开后同样保留到 busy TTL，最终回收且 `reserved_bytes` 归零。
- 现有 `all_lanes_gone_reclaims_after_ttl` 为完全空闲会话显式设置 `last_lane_idle_ttl=200 ms`；`thirty_concurrent_sessions_within_quota_and_cleanup` 断言 `30 * SESSION_RESERVATION`（300 MiB ≤ 320 MiB）；`quota_rejects_extra_sessions`（max_sessions=1）行为不变。
- 221 构建机（Linux 32 vCPU）：`cargo fmt -- --check` 通过；`RUSTFLAGS="-C link-arg=-lstdc++" cargo clippy --all-targets --offline -- -D warnings` 通过；`RUSTFLAGS="-C link-arg=-lstdc++" cargo test --offline` 通过——主二进制 **197 passed / 0 failed / 1 ignored**（v0.2.7 为 194，+3 项新增），lib 17 passed，xhttp_gateway 5 passed；multipath 模块 21 项测试全绿。本机 Windows：`cargo fmt --check`、`cargo clippy --all-targets --offline -- -D warnings` 通过。
- 实测（2026-12-26 主会话验收）：本地隔离栈（v0.2.8 debug + MClash beta.7 debug）64 MiB 下行 0.258 s / 248.1 MiB/s（复测 0.232 s / 276.2 MiB/s），客户端 `lane joined lane=1..7` 共 8 lane、服务端 7 次 `lane joined` 至 `lanes=8`，`reason="complete" down_bytes=67108874`；空闲会话 lane 断开后客户端 5.000 s `reason=Some(Timeout)`、服务端 `reason="timeout" up_bytes=0 down_bytes=0`；8/16 MiB 亦完整。srv85 生产 v0.2.8：beta.7 发布资产 8 MiB Range 完整（206，15.33 s，0.52 MiB/s，客户端 7 lane，服务端 `complete` `down_bytes=8405473`）；24 MiB Range 客户端分阶段 JOIN 到 8 lane、服务端 `down_bytes=16,386,331` 后 `timeout`（链路 0.02–0.5 MiB/s 未在 120 s 内完成，curl 283 s 终止）；启动日志 `max_lanes=8 memory_budget=335544320 last_lane_ttl=45 last_lane_idle_ttl=5`。真实 WAN 的 8 vs 4 吞吐对比当日未能取得（详见 `docs/release-notes-0.2.8.md`）。

### 已知限制

- 契约 §4.6 未变部分继续有效：仅 XHTTP stream-up；v1 仅 TCP；单核节点多路径吞吐可能低于 command 1 单连接；真实 Cloudflare 前端边界与多入口 lane 分散尚未验证。

## v0.2.7 - 2026-12-26

新增功能版本：实现 MClash 客户端多路径隧道的服务端部分（VLESS `command 3`，契约 `MClash/docs/multipath-server-contract.md` FROZEN，2026-12-25）。不改变 command 1/2 与 UDP 行为，无新增配置项，现有 v0.2.6 配置与旧客户端可直接升级。

### 新增：VLESS command 3 多路径隧道（`63e9da7`）

- `src/multipath.rs`：20 字节定长帧头（大端）+ `HELLO/JOIN/ACCEPT/REJECT/DATA/ACK/PING/PONG/RST` 全套帧；`target_hash`（域分隔 SHA-256 前 8 字节）与 target 逐字节校验；进程内 `conn_id -> Session` 会话表。
- 主 lane `HELLO` 建会话并建立唯一目标 TCP 连接，`JOIN` 附加 lane（lane 0 + 最多 3 条，lane_id 非 0 且不重复）；`ACCEPT`/`REJECT` 均先回 `[0,0]` 再进帧流；`REJECT` 1/3/4/5/6 与 `RST` 0/1/2/3 按契约冻结语义实现；`HELLO` 目标 TCP 连接失败直接 FIN 关闭 lane、不发 `REJECT`；`conn_id` 冲突 → `REJECT code=6`。
- 数据面：上行按 offset 乱序重组、重复/越界裁剪后按序写目标 TCP，累计 `ACK(ack_offset, window)`；下行按在途量跨健康 lane 均衡发送（每 lane 在途 ≤ 会话窗口/ lane 数），保留 `[ack_offset, send_next)` 重传缓存，RTO 300 ms 起指数退避上限 5 s 并可换 lane 重传；`DATA(FIN)` 半关闭，FIN 后越界 DATA → `RST code=1`。
- 回收：双向 FIN 排空；`RST`；最后 lane 关闭后 TTL 45 s 等 `JOIN`；无进展 60 s（仅在有在途未确认数据/未交付乱序 gap/半关闭态时计时，完全空闲不误杀）；半关闭 TTL 120 s。
- 配额：32 会话/256 MiB 预算（先到者 `REJECT code=5`，不做 LRU 抢占）、每会话 lane ≤4、`recv_window = min(客户端通告, 4 MiB)`、重传缓存 4 MiB；启动日志打印 `multipath session quota`；进程级 `AtomicU64` 计数（活跃会话/lane、HELLO/JOIN 成功、各 REJECT/RST code、重传、配额拒绝）；会话开始/关闭 `info` 日志。**不新增配置项/HTTP 端点**。
- `src/vless.rs` 仅在命令分派新增 command 3 分支；command 1/2、未知 command（4..255 直接关闭不回字节）、UDP 与非 XHTTP 路径行为不变。

### 联调修复（`420f32b`、`01f5ae6`、`fbe1682`、`99bb9c4`）

- `420f32b`：重传改为**累计 ACK 锚点**（距上次 ACK 推进或空闲后首发满一个 RTO 才触发），且只重传最老的未确认段（队头）；修复流水线发送时按每段 `sent_at` 计时导致的大量虚假重传（srv85 单核实测 16 MiB 下载重传 600+ → 0–1，吞吐 4 → 9.4 MiB/s）。
- `01f5ae6`：上行 DATA 的接收裁剪上界改用会话 `recv_window`（`[deliver_offset, deliver_offset + recv_window)`，契约 §4.3），不再用随乱序到达动态收缩的通告 `ack_window()`；修复在途帧被静默丢弃造成的 0.2–0.6 MiB/s 慢轮。
- `fbe1682`：半关闭 TTL 在收到 DATA 或 ACK 推进时刷新 `half_closed_since`，120 s TTL 只在真正无进展时触发，不再截断 FIN 后仍在流动的长单向传输。
- `99bb9c4`：空闲会话（无在途数据、不跑卡死计时）在目标端首次推送新数据（`on_target_data`）或目标 EOF（新增 `on_target_eof`）时刷新 `last_progress`；修复空闲 >60 s 后目标端推送数据/EOF 被 `check_timers` 立即判 `progress_timeout` 并 `RST(3)` 的缺陷（与客户端 `8a7fdb1` 对称）。

### 测试

- 新增 multipath 集成测试 18 项（`src/multipath.rs` 内），覆盖契约 §6 验收 1–10、30 并发会话与配额回收、command 1/2 与未知命令回归、`out_of_order_data_beyond_shrunk_ack_window_still_accepted`、`half_close_ttl_refreshes_while_peer_keeps_progressing`、`target_data_after_long_idle_resets_stall_timer`、`target_eof_after_long_idle_resets_stall_timer`、`idle_session_survives_target_data_and_eof_after_progress_timeout`（后三项去掉修复即失败）。
- 221 Linux（32 vCPU，`99bb9c4`）：`cargo fmt -- --check`、`cargo clippy --all-targets -- -D warnings` 通过；`cargo test` **194 passed / 0 failed / 1 ignored**（主二进制，其余 17+5 也通过）。
- 联调：221 多核回环 L=4 下载中位 201.16 MiB/s（command 1 TLS 单连接 97.05，约 2.07×）、上传 177.68 vs 109.86（约 1.62×）；srv85 单核 L=4 9.4 MiB/s（L=1/2/4 持平，比 command 1 慢约 30%，为单核 CPU 瓶颈）；真实 WAN（srv85 隔离栈直连 `:32012` TLS）100 MiB 下载 SHA-256 一致、8.31 MiB/s、complete；空闲 135 s/125 s 后目标端首次推 256 KiB 完整；具体见发布说明。

### 已知限制

- 仅 XHTTP stream-up；v1 仅 TCP；单核节点多路径吞吐可能低于 command 1 单连接。
- 真实 Cloudflare 前端的空闲 >130 s / GOAWAY / 429 边界与多 CF 域名入口的 lane 分散/整入口回退尚未验证（需 command 3 源站部署在 CF 前端之后；当前只有本地模拟与直连 WAN 验证）。

## v0.2.6 - 2026-12-22

服务端数据面性能优化版本。在无 AES-NI 的 1 vCPU 节点（srv85）和有 AES-NI 的节点（HK1）上实测后，优化加密流实现与 XHTTP 网关回环 TLS/H2 链路；不改变协议字节与配置格式，无新增配置项，现有 0.2.5 配置可直接升级。

### 性能

- VLESS Encryption 流改为直接包装底层流（`EncryptedStream<S>`），删除每连接的 pump 后台任务与 `tokio::io::duplex(16384)` 中转，每个转发方向少一次任务唤醒和一次内存拷贝；单次写合并上限提升到 32 KiB（4 条 8 KiB 记录）；保留半关闭排空与 `xor_mode=2` 的 header XOR 状态。
- `xhttp_gateway`：入站 TLS 套接字与上游 hyper 连接启用 `TCP_NODELAY`；服务端与客户端 H2 启用自适应窗口；无 AES-NI 主机（`/proc/cpuinfo` 无 `aes` 标志）优先 ChaCha20-Poly1305 套件并由服务端决定套件顺序，有 AES-NI 主机保持 rustls 默认 AES 顺序。

### 实测收益（srv85，1 vCPU QEMU，无 AES-NI，64 MiB 单连接）

- Xray → Rust 直连下载：28.3 → 31.0 MiB/s（+9.5%）；上传 22.4 → 22.8 MiB/s（噪声内）。
- Xray → gateway TLS/H2 → Xray → Rust：下载 8.2 → 18.8 MiB/s（+129%）；上传 6.5 → 17.4 MiB/s（+168%）。

### 算法与硬件

- ring AES-256-GCM 8 KiB：srv85 37.1 MiB/s，HK1（Xeon Gold 5218）1017 MiB/s；ring ChaCha20-Poly1305：srv85 198.9 MiB/s，HK1 545 MiB/s。无 AES-NI 主机 ChaCha 快 5.4×，有 AES-NI 主机 AES 快 1.87×，故套件偏好仅在检测到无 AES-NI 时切换。
- HK1 端到端 gateway 路径 AES/ChaCha 实测均在 36–47 MiB/s（1 vCPU 调度噪声内持平），默认 AES 顺序无需更改。

### 验证

- Linux（221 构建机）：`cargo test --workspace --lib --tests` **219 passed / 0 failed / 1 ignored**；`cargo fmt --check`、`cargo clippy --workspace --all-targets -- -D warnings` 通过。
- srv85 与 HK1 的隔离压测栈实测；两机生产服务与二进制未变更。

## v0.2.5 - 2026-12-06

审计修复版本。汇总 2026-12-06 全量性能审计复核后采纳的 10 项修复；其中 AUD-001（认证失败/握手错误路径仍排空 10 s）与 AUD-002（>4000 活跃用户时固定 8 批上报上限）是 v0.2.4 引入的 P1 副作用。版本号按正式 semver 推进为 `0.2.5`。

### 修复

- AUD-001：认证失败/握手超时等错误路径不再等待完整 `DrainTimeoutSecs`，最多 250 ms 尝试关闭后立即取消 pump；正常 WS 半关闭排空语义保持不变。
- AUD-002：删除每轮固定 8 批上限，健康面板按 deadline 排空全部 due 批；遇到首个 429/连接失败或 5xx/unknown 立即结束本轮，避免大 backlog 下放大面板故障。
- AUD-003：目标 DNS 解析增加进程级 64 并发信号量，许可随 `spawn_blocking` 任务持有到 `getaddrinfo` 返回，唯一域名风暴不再耗尽 blocking 池。
- AUD-006：`X-Forwarded-For` 告警接入 `LogLimiter`（5 s 窗口），限速但保留首条并统计被抑制数量。
- AUD-007：spool 快照序列化/写盘移到 blocking 池；`spool_dirty` 仅在写盘成功后清除，失败可重试；配置 spool 时发送前校验 generation ack，写盘失败不发送。
- AUD-019：加密泵 flush 阈值调整为 `capacity + 64`，16 KiB 明文（两个 8 KiB 帧）一次写出，协议字节不变。
- AUD-024：证书每分钟 `fs::read` + X.509 解析移到 `spawn_blocking`，周期、错误处理与取消语义保持。
- AUD-026：面板 429/5xx 重试前消费响应体，恢复 HTTP/1.1 连接复用；HTTP/2 仍未启用。
- AUD-028：配置校验增加上界（见下）；超界配置将被拒绝。
- AUD-018（方案 A）：`TlsSessionResumption` 现在是恢复总开关——`true` 同时启用 TLS1.3 ticket 与 TLS1.2 session-id 缓存，`false` 同时关闭两者。

### 升级说明（重要）

- **`TlsSessionResumption=false` 的语义已变化**：v0.2.4 中 false 只关闭 TLS1.3 ticket，TLS1.2 session-id 恢复仍开启；v0.2.5 中 false 会同时关闭 TLS1.3 ticket 与 TLS1.2 session-id 恢复。需要会话恢复的节点请显式设为 `true`。
- `cert_mode=none`（由 Cloudflare 等上游终止 TLS）**不受影响**。
- `cert_mode=file/self/remote/dns/http` 等由本进程终止 TLS 的节点，默认配置下 TLS1.2 客户端将每次完整握手，握手 CPU/延迟会上升；不会导致连接失败。TLS1.3 0-RTT 也随 ticket 一起关闭，客户端会回退到完整握手。
- 该开关是“开关”而非“吊销”：运行中从 false 切到 true 后，之前缓存的会话/票据可能重新可用；如需强制失效请重启进程。

### 配置上界（AUD-028，2026-12-06 产品确认）

| 字段 | 上界 |
|---|---:|
| `Runtime.RelayBufferSize` | 1 MiB（1048576） |
| `Runtime.WsMaxHeaderBytes` | 64 KiB（65536） |
| `Runtime.WsMaxMessageBytes` | 16 MiB（16777216） |
| `Runtime.MaxConnections` | 1,000,000（`0` 仍为不限制） |

超界配置在启动或热更新时会被拒绝；升级前请核对现网配置。

### 暂缓项

- AUD-005（WS 消息默认值）、AUD-016（出站 keepalive 默认值）、AUD-021（网关 SIGTERM 排空 H2）、AUD-025（有界日志通道）、AUD-030（fat LTO/target-cpu 实验）按 2026-12-06 决策**暂缓**，未包含在本版本。

### 验证

- Windows 质量门禁：**220 passed / 0 failed / 1 ignored**；Linux（sops 构建机）：**222 passed / 0 failed / 1 ignored**（+2 个 `cfg(unix)` 测试）。
- e2e **14/14** 通过；T1（AUD-001）、T2（AUD-002 健康 + 全 429）、T3（AUD-003）、AUD-018 TLS1.2/1.3 复用、AUD-024 strace、AUD-019 L2 A/B 均有 Linux 证据。
- 证据：[最终验收报告](docs/test-evidence/final-acceptance-2026-12-06.md)、[Linux 最终验收](docs/test-evidence/linux-final-2026-12-06.md)。

## v0.2.4 - 2026-12-04

服务端热路径优化的正式版本。版本号从 `0.2.3-rc1` 推进为 `0.2.4`；按版本策略，功能/优化版本直接使用正式版本号，`-rc` 仅用于漏洞/缺陷修复候选。现有 `v0.2.3` Release 与标签保持不变。

### 性能

- VLESS Encryption 网络读取直接写入复用的 `BytesMut`，删除每连接的 16KB 临时缓冲和一次拷贝。
- XHTTP 网关请求/响应头改为原地删除固定头名，不再为每个请求重建整张 `HeaderMap`。
- 用户表 diff 改为单次 `DashMap::retain`，去掉全量用户拷贝和二次 `contains_key` 扫描。
- TCP/UDP 空闲检测改为原子毫秒时间戳，去掉每包 `Mutex` 加锁。

### 修复与稳定性（2026-12-04 第二轮评审）

- 流量上报合并批次时按 uid 饱和累加（此前重复 uid 会在面板请求体中被覆盖，导致少计）；`report_traffic` 也做防御性聚合。
- 连接上限改为 `ConnectionLimiter`（active/max + RAII permit）：缩容立即限制新接入、已有连接不断、释放后严格收敛到新上限；`MaxConnections=0` 仍为不限制。
- 停机严格有界：停接入 → 中止 poll → `disable_all` 受排水预算约束 → 会话排水 → 强制取消 → 在有界 deadline 内排水流量（每批 `timeout_at`，超时批转为可重试状态）→ 有界 spool flush；多节点并发停止。**SIGTERM 后最长等待 `DrainTimeoutSecs` + 约 2 秒**。
- 停机前把仍留在内存的 per-user 流量 counters 冲洗进 reporter/spool，关闭“最后一个推送窗口”的计费丢失（`kill -9` 仍可能丢失当前窗口）。
- 配置热更新中止上报任务时，in-flight `Sending` 批转为 `Unknown` 并按幂等规则同 id 重放（`PushIdempotency=false` 时维持不重放语义）。
- spool 临时文件从创建起即 0600、rename 后 fsync 父目录、flush 受超时约束。
- DNS 负缓存区分解析失败与私网拒绝；Xray 用户集对账改为集合比较（同数不同集也会重建）；WS 收到 Close 立即回 Close 并快速收敛；Bridge 热更新不再重绑即可应用 keepalive/上限。
- 默认值决策：`TcpKeepaliveSecs=60`（0 关闭）与 `DnsCacheTtlSecs=30`（0 关闭）默认开启，均可配置回退；`WsHeartbeatSecs`/`ConnectionIdleTimeoutSecs`/`MaxConnections`/`RelayBufferSize`/`UdpIdleTimeoutSecs` 默认值不变。

### 验证

- `cargo fmt --all`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace` 通过。
- L3 回环对照：HEAD `0.98 ms / 1023 MiB/s`，当前 `1.01 ms / 993.7 MiB/s`，差异在噪声内；本批收益需结合高并发/WAN 继续验证。

## v0.2.3 - 2026-12-03

可安装发布版本。汇总 v0.2.2 之后的 XHTTP 入口、Xray 控制面和数据面性能优化；v0.2.1 / v0.2.2 仅为内部 tag，没有独立版本号或 Release 制品。

### 新增

- XHTTP stream-up 入口：Xray 仅负责传输，Rust Bridge 继续负责 VLESS 鉴权、用户同步、限速和流量记账。
- `xhttp_gateway`：loopback TLS/H2 网关，清洗转发头并从 `CF-Connecting-IP` 生成可信 `X-Forwarded-For`；Xray 使用 PROXY v2 把真实客户端地址传给 Rust。
- `script/install.sh --with-gateway` 与 `xhttp-gateway.service`，发布包同时提供 `xhttp_gateway`。
- WS Upgrade 能力令牌保留，默认 `off`；现有客户端和现有配置不受影响。

### 性能

- VLESS Encryption 泵改为原地 AEAD 解密、复用输出缓冲，并按流缓冲容量限制合并写；加密握手 padding 改为单次分配。
- TCP 转发去掉重复流量计数器查询；默认关闭空闲超时时不再为每块数据加锁。
- UDP 下行把长度与载荷合并为一次写；DNS 解析改为单次分配。
- XHTTP 网关 header 改为移动保留，避免逐项克隆；WebSocket/TLS/panel 路径去掉重复分配。
- Xray 用户同步缓存已解析的 wanted 映射，用户列表未变化的轮询不再克隆全量用户或重复解析 UUID。
- 在线表、链路表和流量计数器回收空状态，避免历史用户长期占用内存和每轮扫描。
- 同机 L3 加密数据面基准（1 MiB，HEAD 对比）：单会话约 `791 → 1316 MiB/s`，32 会话约 `1474 → 1978 MiB/s`；L2 单会话基本持平。

### 兼容性

- 面板 API、VLESS 数据面和现有 WS 加密配置保持兼容；XHTTP 为新增入口，未启用时行为不变。
- 现有 `0.2.0` 配置可直接升级；`xhttp_gateway` 仅在显式使用 `--with-gateway` 和对应服务时启用。
- 发布二进制报告 `v2node-rust 0.2.3`。

### 升级

```bash
sudo bash script/install.sh 0.2.3
# 或
sudo v2node-rust update 0.2.3
```

### 验证

- `cargo fmt --all -- --check`、`cargo clippy --all-targets -- -D warnings`、`cargo test --all` 通过（148 个测试通过，1 个 ignored）。
- `tests/e2e.sh`、`tests/e2e_encryption.sh` 通过。
- 官方 Xray 26.11.9 互通通过：native / xorpub / random，Rust↔Xray 双向 TCP/UDP。
- 制品：ELF 64-bit static-pie，x86_64 musl，已 strip。

### 资产

- `v2node-rust-linux-amd64.tar.gz`：static-pie musl x86_64，包含 `v2node-rust`、`gen_x25519`、`vless_probe`、`xhttp_gateway`、`config.example.json`。
- 压缩包 SHA256：`4a5b38304271f2792183cda93939f9da810b3ea2aeefdeb483c2f0499b5905bc`
- `v2node-rust` SHA256：`6596c111cbe0063bb82605b3a12c661f5668888dcf1029972665e569d67e322b`
- `xhttp_gateway` SHA256：`871da025c5bc368538e5ba80b443ded690247ba8d5dc85cd242c1c9db82fcf5b`

## v0.2.0 - 2026-11-11

功能版本。新增可配置 listen backlog、配置原位热更新、流量上报可靠性改造，并把质量门禁固化到 CI。

### 新增

- `Runtime.ListenBacklog`（默认 4096，范围 128–65535）：监听改用 `TcpSocket` + `listen(backlog)`，突发连接不再受限固定的 128 全连接队列。
- `Runtime.PushIdempotency` 与 `X-V2Node-Batch-Id`：流量推送重试复用同一批次 ID，配合面板侧 300 秒去重，避免「响应丢失 + 重试」造成的重复计费。
- `Runtime.TrafficSpoolPath`：待上报流量以 tmp + fsync + rename 原子落盘，重启后可重放；`NotSent` 永久重放，`Unknown` 仅在幂等开启且 240 秒内重放。
- 证书到期告警：`cert_mode` 为 `file` / `self` / `dns` / `http` 时周期检查本地证书，剩余 ≤14 天 WARN、≤7 天 ERROR、已过期 ERROR；同一自然日只报一次，避免每轮检查刷屏。
- ACME 连续失败升级：连续失败 3 次后转为 ERROR 并每 3 轮提示一次，成功一次即清零。

### 变更

- 配置热更新改为按节点差异原位应用：`Runtime` 与 `Acme` 变更不再重建 `NodeManager`，进程与现有连接保持；只有 bind / path / TLS / backlog 变化才重绑该节点的 listener，重绑失败自动恢复旧监听。
- 流量批次按 500 用户分片；HTTP 4xx（429 除外）判定为永久失败并丢弃，429 安全重试，5xx 与超时判定为结果未知。
- 流量推送失败日志不再输出带 `token=` 的完整 URL。
- 停机时按 `DrainTimeoutSecs` 做有限排空，残余 pending 记录字节数并保留在 spool。
- 版本号由 0.1.1 升至 0.2.0。

### 工程质量

- 新增 `rustfmt.toml`、`clippy.toml`、`Makefile`、`.pre-commit-config.yaml`，`Cargo.toml` 增加 `[lints]` 段（`unsafe_code`、`unused_must_use`、`dbg_macro`、`todo`、`unimplemented`、`mem_forget`、`ignored_unit_patterns`、`manual_let_else` 为 deny）。
- CI 改为 `quality` 硬门禁（`fmt --check`、`clippy -D warnings`、`build`、`test`）加非阻断的 `strict-report`（pedantic + nursery）。
- pedantic/nursery 严格基线由 351 降至 248；`ignored_unit_patterns`（78 处）与 `manual_let_else`（9 处）已清零并锁定。

### 兼容性

- 面板 API 与 VLESS 数据面未变。未配置 `ListenBacklog` / `PushIdempotency` / `TrafficSpoolPath` 时行为与 0.1.1 一致（默认 4096 / false / 空）。
- 面板需支持 `X-V2Node-Batch-Id` 才会真正去重；面板未部署对应补丁时请保持 `PushIdempotency=false`。
- 启用 spool 需保证目录可写（建议 `/var/lib/v2node-rust/`，属主与运行用户一致）。

### 升级

```bash
sudo bash script/install.sh 0.2.0
# 或
sudo v2node-rust update 0.2.0
```

### 资产

- `v2node-rust-linux-amd64.tar.gz`：static-pie musl x86_64，包含 `v2node-rust`、`gen_x25519`、`vless_probe`、`config.example.json`。
- 压缩包 SHA256：`524c08c37072ab667ba00053335eac73babcc75e0e6e0df615ad1c5e20ae6cc7`
- `v2node-rust`（musl）SHA256：`5d719c0700c68eb0c5e68be6d578cbd56424daf26406495856a7f910b0e061fe`
- `v2node-rust`（gnu）SHA256：`edaf172e201f898472aae4343936b82c2c63dfb06a1657a87150a9f07af23ac6`

### 验证

- Linux 单元测试：65 个通过，0 失败；探针测试：9 个通过，0 失败。
- `cargo fmt -- --check`、`cargo clippy --all-targets -- -D warnings` 通过。
- GitHub Actions `Rust / quality` 与 `strict-report` 通过（`a866bfd`）。
- 制品类型：ELF 64-bit static-pie，已 strip。

## v0.1.1 - 2026-11-11

安装与部署修复版本。节点协议、面板接口和数据面行为与 v0.1.0 一致，二进制功能无变化，仅版本号递增。

### 变更

- 安装器和管理命令的默认配置路径改为 `/etc/v2node-rust/config.json`，与 Go 版 `/etc/v2node/config.json` 分离，避免迁移期间互相覆盖。
- 安装时对已存在的配置文件补 `chmod 600`；`v2node-rust config` 编辑后再次收紧权限。
- systemd 单元新增 `TasksMax=65536`、`LimitNPROC=65536`，避免连接上限被 systemd 默认任务数压住。
- README 同步新的配置路径、权限和迁移说明。

### 兼容性

- 节点协议、面板 API、VLESS 数据面和热更新逻辑与 v0.1.0 相同，本版本不包含协议或性能改动。
- 升级会保留新路径下的现有配置；仍使用 `/etc/v2node/config.json` 的节点，需要先复制配置到新路径，或安装时通过 `--config` 指定原路径。
- 同一面板节点不要同时运行 Go 版和 Rust 版，否则会重复上报流量和在线数据。

### 升级

```bash
sudo bash script/install.sh 0.1.1
# 或
sudo v2node-rust update 0.1.1
```

### 资产

- `v2node-rust-linux-amd64.tar.gz`：static-pie musl x86_64，包含 `v2node-rust`、`gen_x25519`、`vless_probe`、`config.example.json`。
- 压缩包 SHA256：`f7af077a536ab104d4197a61cb60080ae9a448454df08a82c66b42fd69a61bd4`
- `v2node-rust` 二进制 SHA256：`a28a5a22078960a5bbb28648425f4d08f938b36c24d77e40549bf53ec3d4ff5f`

### 验证

- Linux 单元测试：60 个通过，0 失败。
- 探针测试：9 个通过，0 失败。
- 制品类型：ELF 64-bit static-pie，已 strip。

## v0.1.0 - 2026-11-11

Rust 版 v2node 节点端首版，不依赖 Go / xray-core。

### 功能

- VLESS + WebSocket，支持 TCP、UDP、early data 和 X-Forwarded-For。
- TLS 终止：`none`、`file`、`self`、`remote`。
- ACME：Let's Encrypt + Cloudflare，支持 HTTP-01 和 DNS-01。
- VLESS Encryption：`mlkem768x25519plus`，支持 native、xorpub、random。
- 面板接口：config、user、alivelist、push、alive。
- 用户热增删、限速、设备数、在线 IP、全局连接上限、配置与证书热更新。
- 安装器和管理脚本支持 systemd / OpenRC、Release 下载、本地安装和原子更新。

### 质量与修复

- 面板流量上报区分“确定未送达”和“结果未知”；在线数据按活跃链路持续上报。
- WebSocket 和加密层支持排水，避免关闭时截断响应尾部。
- `MaxConnections` 改为进程级共享信号量，热更新不重绑监听、不重复计数。
- `ws_heartbeat_secs`、`ws_max_header_bytes` 等配置真正生效。
- ACME 账户创建和 HTTP-01 端口绑定进程级互斥。
- 通过 60 个单元测试、9 个探针测试、8 套端到端测试，以及与官方 Xray 26.11.9 的双向互通验证。

### 资产

- `v2node-rust-linux-amd64.tar.gz`：static-pie musl x86_64。
- 压缩包 SHA256：`8c6362e7168d491e8512f6260e8f41e8e26589ab33403f6e3c16281204d8668f`

### 已知边界

- 不包含 REALITY、routes 和 0-RTT。
- WebSocket 无 TCP 半关闭语义。
- `PprofPort`、`Log.Access` 仅做兼容解析并在启动时告警。
