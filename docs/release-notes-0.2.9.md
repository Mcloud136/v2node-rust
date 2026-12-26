# v2node-rust v0.2.9

发送端 Hedge（头部阻塞段自适应竞速）版本（2026-12-26）：按 MClash 客户端契约 `MClash/docs/multipath-server-contract.md` §4.7（2026-12-26 修订 2）与详细方案 `docs/multipath-hedge-design-2026-12-26.md` §2–§3，在服务端 `SessionActor` 实现下载方向（目标 → 客户端）的队头段自适应竞速。帧格式与线上字节不变（仍 `ver=1`；Hedge 副本就是同 `offset`、同 payload、`flags=0` 的普通 DATA 帧，接收端现有重叠裁剪天然去重），不改变 command 1/2 与 UDP 行为，无新增配置项，现有 v0.2.8 配置、客户端与旧客户端可直接升级。

## 变更

- **常量（与方案文档 §2 逐字一致）**：`HEDGE_MIN_DELAY=50 ms`、`HEDGE_MAX_DELAY=1500 ms`、`HEDGE_INITIAL_DELAY=300 ms`、`HEDGE_BUDGET_INITIAL=64 KiB`、`HEDGE_BUDGET_DIVISOR=10`、`HEDGE_BUDGET_MAX=512 KiB`、`HEDGE_FACTOR_MIN/MAX=0.5/3.0`、`HEDGE_WIN_FACTOR=0.8`、`HEDGE_LOSS_FACTOR=1.25`、`HEDGE_SUSPEND_WINDOW=16`、`HEDGE_SUSPEND_MIN_SAMPLES=8`、`HEDGE_SUSPEND_WIN_RATE=25%`（`wins*4 < samples`）、`HEDGE_SUSPEND_DURATION=30 s`。
- **每会话状态**：`srtt: Option<Duration>`、`hedge_factor: f32`（初值 1.0）、`hedge_bytes_sent`、`hedge_fired`、`hedge_wins`、`hedge_losses`、`hedge_outcomes: VecDeque<bool>`、`pending_hedge`、`hedge_pause_until`、`hedge_suspend_until`；`OutSegment` 新增 `hedge_lane`、`hedge_sent_at`、`retransmitted`（RTO 重传置 true，Karn 排除）与 sticky `hedged`（RTO 清空副本字段后仍保持「每段最多一次」）。`MultipathStats` 新增 `hedges/hedge_bytes/hedge_wins/hedge_losses` 四个 `AtomicU64`。
- **RTT 采样**：`handle_ack` 在 trim 前对本次新确认覆盖（`end <= ack`）的段取最后一个 `!retransmitted && hedge_lane.is_none() && sent_at.is_some()` 的段，样本 `now - sent_at`；首样本直接赋值，此后 `srtt = (prev*7 + sample)/8`。
- **触发（`check_timers` 内、RTO 判定前调用 `maybe_hedge`）**：满足全部条件才触发——≥2 条 lane 且存在除主 lane 外可用 lane；队头段（`segments` 中第一个 `sent_at.is_some()`）为非空 DATA（不含 FIN）；`hedge_lane.is_none() && !hedged` 且 `pending_hedge.is_none()`；不在暂停/挂起期；`now - sent_at >= H`（`H = clamp(1.5×SRTT×factor, 50 ms, 1500 ms)`，无 SRTT 用 300 ms 基准，RTO 重传改 `sent_at` 后重新计）；预算 `hedge_bytes_sent + len <= min(512 KiB, 64 KiB + acked/10)`。在除主 lane 外按 `in_flight` 升序选第一条（并列按 lane id）`try_send` `DATA(offset, 0, payload)` 副本；成功则副本计入该 lane `in_flight`、写 `hedge_lane/hedge_sent_at`、`hedge_bytes_sent += len`、`hedge_fired += 1`、`pending_hedge = Some{offset_end, sent_at}`，不改变主 `lane/sent_at/rto_anchor/rto`，不计入 `retransmits`。同一 tick 发出副本时把累计 RTO 重传推迟到下次唤醒（副本已覆盖队头段）；其他情况 RTO 语义不变。
- **结果判定（`handle_ack` 中 `ack > ack_offset`，先于 trim 与 RTO 重置）**：`pending_hedge.offset_end <= ack` 时 `elapsed = now - sent_at`，`win = elapsed <= max(prev_rto, 50 ms)`：赢 → `hedge_wins += 1`、`factor = clamp(factor×0.8, 0.5, 3.0)`；未赢 → `hedge_losses += 1`、`factor = clamp(factor×1.25, 0.5, 3.0)`、`hedge_pause_until = now + H`（调整后因子重算）。结果压入 `hedge_outcomes`（>16 丢最旧）；`len >= 8 && wins*4 < len` → `hedge_suspend_until = now + 30 s` 并清空窗口。会话结束仍未覆盖不统计。
- **清理与 `in_flight` 记账**：`trim_segments` 整段弹出/前部裁剪时同时扣减 `seg.lane` 与 `seg.hedge_lane`（整段 `len` / 裁剪字节 `trim`）；RTO 重传置 `retransmitted=true`、先扣减 hedge lane 的 `in_flight` 并清空 `hedge_lane/hedge_sent_at`（`pending_hedge` 不清，等 ACK 判定），主 lane 的 `in_flight` 无论是否换 lane 都正确释放；`LaneClosed` 若 `seg.hedge_lane == Some(closed)` 清空副本字段（lane 已移除不扣 `in_flight`）；`next_deadline` 在队头段满足非时间条件（1–4、6）时 `tighten(sent_at + H)`。
- **可观测**：**不新增任何日志行**；仅在现有唯一一行 `multipath session closed`（info）末尾追加 `hedges/hedge_bytes/hedge_wins/hedge_losses` 字段（同一行，仅追加 key=value）。不新增配置项/HTTP 端点。生产代码零 `unsafe`、无新增 `unwrap/expect`。

## 契约修订引用

- `MClash/docs/multipath-server-contract.md` §4.7「发送端 Hedge（队列头部阻塞段自适应竞速，2026-12-26 修订 2）」。
- `docs/multipath-hedge-design-2026-12-26.md` §2 常量、§3 状态与规则、§5 服务端测试 1–9。

## 实测（2026-12-26 主会话验收）

- **本地隔离栈（v0.2.9 debug 服务端 + MClash beta.8 debug 客户端 + `bridge_ts.py` 注入慢 lane + `tcp_bench_paced.py`）**：
  - 慢主 lane 下行（`--slow-ordinal 1 --slow-delay-ms 400 --slow-after 4`，目标 1.5 MiB/s 节流，16 MiB）：服务端 `conn_id=b553e496` `reason="complete" down_bytes=16777226 hedges=33 hedge_bytes=509902 hedge_wins=33 hedge_losses=0`；预算硬上限 512 KiB 生效（509,902 B ≤ 524,288 B），33 次副本全部在 `max(prev_rto,50ms)` 内被确认（赢）。客户端 info 日志同会话 `lanes=8 hedges=0`（上传方向无慢 lane）。
  - 正常全速 64 MiB 8 lane 下行（`v0.2.9` + `beta.8`，回环）：0.277 s / 231.3 MiB/s，服务端 `hedges=0`、客户端 `hedges=0`——正常链路不误触发、无额外流量、无回归。
  - 慢上行 lane（`--slow-up-ordinal 1 --slow-up-delay-ms 300`，8 MiB 上传）验证客户端对称 hedge：客户端 `lanes=8 hedges=32 hedge_bytes=524288 hedge_wins=25 hedge_losses=7`（额度钉在 512 KiB 上限），服务端同会话 `hedges=1 hedge_bytes=10 hedge_wins=0 hedge_losses=1`（服务端下行仅 10 B 的 FIN 段被 hedge 一次判负）。
  - 单测 30/30（multipath，既有 21 + 新增 9）；本地 debug 栈无 panic、无内存越界。
- **srv85 生产 v0.2.9**（2026-12-26 15:08 UTC 部署，PID 2188862；备份 `v2node-rust.bak-0.2.8-20261226-230649` sha256 `ae8d18b9…`；四服务 active）：
  - beta.8 发布资产（`MClashCore.exe` `15e1ce36…` 之前的 beta.8 内核 21,092,864 B）经本机 7890 对 `speed.cloudflare.com` 2 MiB 下载（31.1 s，约 0.066 MiB/s，慢链路）：客户端 info 日志可见 `multipath session started proxy="HK-9" planned_lanes=8` → `lane joined lane=1 proxy="HK-10" lanes=2` → `lane=3 proxy="HK-2" lanes=3` → `lane=2 proxy="HK-1" lanes=4` → `session ended reason="Clean" lanes=4 bytes_up=697 bytes_down=2106224 hedges=0 duration_ms=29395`；服务端同会话 `conn_id=176358ec reason="complete" up_bytes=697 down_bytes=2106224 hedges=17 hedge_bytes=269583 hedge_wins=16 hedge_losses=1`（预算 64 KiB + 2,106,224/10 ≈ 268.7 KiB，用量 269,583 B 接近该额度；16/17 副本赢）。
  - 自部署至 23:27 本地时间共 52 个会话（complete 37、timeout 14、internal_error 1）：`hedges_sum=17`、`hedge_bytes_sum=269,583`、`down_bytes_sum=10,069,677`（额外流量 2.7%，且仅来自唯一的 2 MiB 慢会话；其余 51 个短会话 hedge 恒为 0）。
- 说明：以上为单次/单链路样本；真实 YouTube 播放期间客户端 lane 可见性（请求页 `HK-x ×N`）需等用户下次播放时验证（验收当时桌面已锁屏，无法操作 GUI 截图）。

## 验证

- 本机 Windows：`cargo fmt --check` 通过；`cargo clippy --all-targets --offline -- -D warnings` 通过；`cargo test --offline --bin v2node-rust multipath::` **30 passed / 0 failed**（既有 21 项 + 新增 9 项）；lib 17 passed。本机全量 `cargo test --offline` 另有 11 项 config/node spool 测试因本机 `%TEMP%` ACL 失败（改动前既有问题，与本次无关）。
- 221 构建机（Linux）门禁与 221 原生测试**本轮未执行**：本机网络在实施期间无法到达 192.168.1.221（ping、22、8089 均超时；路由表仅 192.168.12.0/22 直连且网关不通）。srv85 可达但无 Rust 工具链。
- Linux 制品改由本机 `cargo zigbuild` + zig 0.17.1 交叉构建 `x86_64-unknown-linux-musl`（`RUSTFLAGS="-C relocation-model=pie -C link-arg=-static-pie -C link-arg=-pie"`）；ELF 校验 4 个二进制均 `e_type=3`（DYN）、无 `PT_INTERP`（static-pie，与 v0.2.8 制品形态一致）。二进制在 srv85（x86_64 Linux 5.4）上执行 `--version` 输出 `v2node-rust 0.2.9`、SHA-256 与本地一致（临时文件已清理）。未经 221 原生 `cargo test` 验证，建议 221 可达后补跑 fmt/clippy/test。
- 新增测试（`src/multipath.rs`，覆盖 §5 服务端 1–9）：
  - `hedge_fires_head_segment_copy_on_other_lane_after_delay`：2 lane，队头段在 lane 0；`next_deadline` 为 `t0+300 ms`，299 ms 不触发，300 ms 在 lane 1 收到同 offset/同 payload、`flags=0` DATA 副本，`hedges=1`、`hedge_bytes=len`、主 `lane/sent_at` 不变、`retransmits=0`，`pending_hedge` 阻止第二次。
  - `hedge_win_lowers_delay_and_counts`：副本后 100 ms（≤ RTO 300 ms）ACK → `wins=1`、factor 0.8、无暂停、`hedge_outcomes=[true]`、两 lane `in_flight` 归零、`srtt` 无样本（hedged 段排除）、`H≈240 ms`。
  - `hedge_loss_raises_delay_with_pause`：副本后 350 ms（> RTO 300 ms）ACK → `losses=1`、factor 1.25、`hedge_pause_until=now+375 ms`；暂停期内不触发，暂停结束后触发第二次。
  - `hedge_budget_cap_and_ratio_refill`：预算公式 `64 KiB + acked/10`（10,240 B → +1024 B；4,587,520 B 到 512 KiB 上限）；4×16 KiB 耗尽初始额度后不再 hedge；ACK 字节按 1/10 回补到 160 KiB 时刚好可再 hedge 一次；`ack_offset=10^9` 时预算钉在 512 KiB 且额度用尽不再触发。
  - `hedge_disabled_single_lane_and_fin_and_once_per_segment`：单 lane 不 hedge；FIN 不 hedge；同段 hedge 一次后清 `pending_hedge` 也不再发；2 lane 下 FIN 不 hedge。
  - `hedge_low_win_rate_suspends_30s`：连续 8 次 loss → 窗口清空、`hedge_suspend_until=now+30 s`，29 s 时仍不 hedge，30 s 后恢复（第 9 次 hedge）；2 胜 6 负（≥25%）不暂停。
  - `hedge_lane_close_and_rto_retransmit_accounting`：hedge lane 关闭清空副本字段、不 panic，pending 仍可正常判定；RTO 重传释放 hedge lane `in_flight` 并置 `retransmitted=true`、清空副本字段、保留 `pending_hedge`、RTO 翻倍 600 ms；之后 trim 使两 lane `in_flight` 归零。
  - `hedge_dedup_receiver_delivers_once`：接收端同 offset 收两份 16 KiB DATA（lane 0 主 + lane 1 副本）+ FIN，目标只收到一次、内容一致，`data_dropped=1`。
  - `hedge_closed_log_line_appends_hedge_fields`：捕获 tracing 事件，`multipath session closed` 仍只有 1 行，保留 `conn_id/user/reason/up_bytes/down_bytes` 并追加 `hedges/hedge_bytes/hedge_wins/hedge_losses` 数值正确。

## 升级说明

- 无配置变更、无协议字节变更（仅发送端调度与统计字段）；现有 v0.2.8 配置与客户端可直接升级。
- 新服务端对不支持/不理解 Hedge 的旧客户端：副本就是普通 DATA 帧，旧客户端按现有重叠裁剪丢弃，可互通。
- 旧服务端（v0.2.8）无 Hedge，行为不变；客户端可自行按 §4.3 上传方向 hedge。

## 制品校验

- 本版本提供 **linux-amd64（musl static-pie）**：`v2node-rust-linux-amd64.tar.gz`（10,290,830 B）。
- 压缩包内容：`v2node-rust`、`gen_x25519`、`vless_probe`、`xhttp_gateway`、`config.example.json`。
- 实际 sha256 见 Release 资产 `SHA256SUMS` 与下方：
  - `v2node-rust-linux-amd64.tar.gz` SHA-256：`b60f3c49f9b208f00894eeb63a38c77aa7412788aa7b7bb8a37c07d1a246d647`
  - `v2node-rust` SHA-256：`80b2535092f98cffc8438e16c532e0eb8d2f1d597c76f1dc5f46da8f76e9655e`
- 二进制 `--version`：`v2node-rust 0.2.9`（在 srv85 Linux 上实测）。

## 尚未覆盖

- 221 构建机原生 Linux `cargo fmt --check` / `cargo clippy --all-targets -- -D warnings` / `cargo test --offline` 门禁（本轮 221 不可达，需补跑）。
- 真实 YouTube 播放场景下请求页/最近请求的 `HK-x ×N` lane 可见性截图（需 GUI 解锁时验证）。
- 真实 Cloudflare 前端的空闲 >130 s / GOAWAY / 429 边界与多 CF 域名入口的 lane 分散/整入口回退（同 v0.2.8，尚未验证）。
