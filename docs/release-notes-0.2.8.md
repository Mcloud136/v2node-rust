# v2node-rust v0.2.8

资源上限修订版本（2026-12-26）：按 MClash 客户端契约 `MClash/docs/multipath-server-contract.md` 的 2026-12-26 修订，把 VLESS command 3 多路径隧道的每会话 lane 上限从 4 提升到 8，重算每会话内存预留与进程预算，并把空闲会话最后一条 lane 关闭后的回收 TTL 从 45 s 缩短到 5 s。帧格式与线上字节不变（仍 `ver=1`），不改变 command 1/2 与 UDP 行为，无新增配置项，现有 v0.2.7 配置、客户端与旧客户端可直接升级。

## 变更

- **lane 上限 4 → 8**：`MAX_LANES = 8`（主 lane 0 + 最多 7 条 JOIN）；第 9 条 JOIN（`lane_id=8`）仍以 `REJECT code=5` 拒绝，不影响已有 lane。
- **每会话预留 8 → 10 MiB**：新增 `PER_LANE_RESERVE = 256 KiB`（lane_out 队列/读缓冲/元数据估计）；`SESSION_RESERVATION = MAX_RECV_WINDOW(4 MiB) + MAX_RETRANS_BYTES(4 MiB) + MAX_LANES × PER_LANE_RESERVE(2 MiB) = 10 MiB`（10,485,760 B）。
- **进程预算 256 → 320 MiB**：`SESSION_MEMORY_BUDGET = MAX_SESSIONS(32) × SESSION_RESERVATION = 320 MiB`（335,544,320 B），`MAX_SESSIONS = 32` 不变；30 并发会话（300 MiB）仍在预算内。
- **空闲会话最后 lane 关闭 TTL 45 s → 5 s**：新增 `MultipathLimits.last_lane_idle_ttl = LAST_LANE_IDLE_TTL = 5 s`，保留 `LAST_LANE_TTL = 45 s`。最后一条 lane 关闭后：
  - 会话**完全空闲**（`!stalled()`、无 `client_fin_offset`、无半关闭状态：无在途未确认数据、无乱序重组 gap、无待写目标字节、无 FIN）→ **5 s** 回收；
  - 仍有在途未确认数据 / 乱序 gap / 半关闭 → **45 s** 等待客户端 `JOIN` 重连/排空。
  - `check_timers` 与 `next_deadline` 使用同一规则，`lanes_empty_since` 语义不变。
- **启动日志**：`multipath session quota` 随新值打印 `max_lanes=8`、`memory_budget=335544320`，并新增 `last_lane_ttl=45`、`last_lane_idle_ttl=5`。

## 契约修订引用

- `MClash/docs/multipath-server-contract.md` §4.6（2026-12-26 修订）：每会话 lane 上限 8、预留 ~10 MiB/会话、32 会话/320 MiB（取先到者）、最后 lane 关闭 TTL 45 s（有在途/半关闭）/ 5 s（完全空闲）、无进展 60 s、半关闭 TTL 120 s。
- §4.2 第 3 条：会话 lane 数上限 8，超限 `REJECT code=5`；§4.5 回收条款同步。

## 实测（2026-12-26，主会话验收）

- **本地隔离栈 8 lane 端到端**（本机 Windows，`target/mp-local`：v0.2.8 debug 服务端 + MClash beta.7 debug 客户端，回环）：64 MiB 下行 0.258 s（248.1 MiB/s），客户端 `lane joined lane=1..7` 共 8 lane（分阶段：128 KiB→2、1 MiB→4、4 MiB→8），服务端同 `conn_id` 记录 7 次 `lane joined` 至 `lanes=8`，会话 `reason="complete"`、`down_bytes=67108874`。同栈 8 MiB（0.059 s，136.3 MiB/s，完成前扩到 4 lane）、16 MiB（0.094 s，170.8 MiB/s，扩到 8 lane）、64 MiB（复测 0.232 s，276.2 MiB/s，8 lane）均完整收到（`got == size`）。回环数字仅证明功能与无回归，不代表 WAN 吞吐。
- **空闲 5 s 回收**：本地栈经故障分流器（`fault_term.py --drop-all --drop-after 2.0`，空闲建连、无数据）在 lane 断开后：客户端 `lane closed lane=0 lanes=0` → 5.000 s 后 `actor closing reason=Some(Timeout)`；服务端同 `conn_id` `reason="timeout" up_bytes=0 down_bytes=0`，会话与预留立即释放。完全空闲会话由 45 s 降到 5 s。
- **第 9 条 lane `REJECT code=5`**：由 `eight_lanes_join_and_ninth_join_rejected_with_quota` 单测覆盖（JOIN lane_id 1..=7 ACCEPT，lane_id 8 → REJECT code=5，已有 8 lane 仍可 PING/PONG）；本地/生产链路中客户端最多只 JOIN 到 lane 7，不触发第 9 条。
- **srv85 生产 v0.2.8（单核 1 vCPU/1 GB，HK 负载组 → CF → cloudflared → xhttp_gateway → xray-xhttp → v2node-rust）**：
  - 启动日志 `max_sessions=32 max_lanes=8 max_payload=65536 recv_window=4194304 retrans_limit=4194304 memory_budget=335544320 last_lane_ttl=45 last_lane_idle_ttl=5`；四服务 active，`v2node-rust 0.2.8` sha256 `ae8d18b9…`；会话开始日志 `client_window=4194304`。
  - 服务端生产日志级别为 `info`，只在 `debug` 级别记录 `lane joined`/`lane closed`，因此生产侧 lane 数以客户端日志（beta.7 发布资产 `MClashCore.exe` `15e1ce36…`，debug 日志开启）为准，服务端侧以会话字节数/关闭原因佐证：
    - 8 MiB Range 下载（YouTube 4K 401，`206` 完整 8,388,608 B，15.33 s，0.52 MiB/s）：客户端 `lane joined lane=1,2,3,4,5,7` 共 7 条 lane（lane 6 的 JOIN 失败未记录 joined）；服务端同会话 `complete`、`down_bytes=8,405,473`。
    - 24 MiB Range 下载（`-r 0-25165823`）：客户端在 30 s 内分阶段 JOIN 到 8 lane（`lane joined lane=1..7 lanes=8`），之后链路变慢、两条 lane 被 liveness 判死（`xhttp ping timed out` / `xhttp liveness`），服务端同会话 `conn_id=b660e10f` 累计 `down_bytes=16,386,331` 后 `reason="timeout"`（120 s 内未下完 24 MiB）；客户端 curl 在 283 s 时被主会话终止（已收 13,860,768 B）。**生产 srv85 已实际接受并承载 8 条 lane**。
  - 生产 srv85 09:15–09:30 会话（`journalctl` 聚合）：`complete` 22 个（下行 187 B–12 KiB，时长中位 1.65 s），`timeout` 9 个（下行最大 5,108,218 B，时长 70.9–144.9 s；均为慢链路下 CF 先断 lane、客户端重连/半包未排空等场景，超时回收后 `reserved_bytes` 归零）。
  - 进程 RSS 约 25.1 MiB（25,672 KiB，启动 25 min 后、5 线程，期间多为小请求/短会话）——RSS 随活跃会话数增长，空闲会话 5 s 回收直接降低稳态占用；320 MiB 为准入**预算上限**而非常驻。
- **内存账本收益口径**：单会话预留 10 MiB（4 MiB recv_window + 4 MiB retrans + 8×256 KiB lane 预留）；32 会话预算 320 MiB。空闲会话从 45 s 缩短到 5 s 后，客户端异常断线/CF 关闭 lane 而无在途数据的会话在 5 s 后释放 10 MiB 预留，避免 40 s 窗口内新会话被预算拒绝。
- **未在本次取得**：真实 CF 链路上的 8 lane 相对 4 lane 吞吐对比（当日本机→HK→srv85 链路 0.02–0.5 MiB/s 且频繁断 lane，不足以区分 4/8 lane 差异）；单核 srv85 8 lane 吞吐上限（本地回环单核瓶颈结论沿用 v0.2.7，见下）。

## 验证

- 221 构建机（Linux，32 vCPU）：`cargo fmt -- --check` 通过；`RUSTFLAGS="-C link-arg=-lstdc++" cargo clippy --all-targets --offline -- -D warnings` 通过；`RUSTFLAGS="-C link-arg=-lstdc++" cargo test --offline` 通过——主二进制 **197 passed / 0 failed / 1 ignored**（v0.2.7 为 194，+3 项新增），lib 17 passed，xhttp_gateway 5 passed，其余 0。multipath 模块共 21 项测试全绿。
- 本机 Windows：`cargo fmt --check`、`cargo clippy --all-targets --offline -- -D warnings` 通过；multipath 21 项全绿。
- 新增测试（`src/multipath.rs`）：
  - `resource_limits_match_contract_revision`：常量与默认 limits 数值（`MAX_LANES=8`、`PER_LANE_RESERVE=256 KiB`、`SESSION_RESERVATION=10,485,760`、`SESSION_MEMORY_BUDGET=335,544,320`、`last_lane_ttl=45 s`、`last_lane_idle_ttl=5 s`）。
  - `eight_lanes_join_and_ninth_join_rejected_with_quota`：主 lane HELLO 后 JOIN `lane_id` 1..=7 均 `ACCEPT`（lanes=8、`join_ok=7`），第 9 条 JOIN（`lane_id=8`）→ `REJECT code=5`（`quota_rejects=1`）；会话保持 8 lane，已有 lane 仍能收发 PING/PONG。
  - `idle_last_lane_frees_in_5s_while_busy_keeps_45s`（缩短 limits：`last_lane_idle_ttl=200 ms`、`last_lane_ttl=2 s`）：①空闲会话最后 lane 断开后在 ~200 ms 级回收、`reserved_bytes` 归零，非最后 lane 断开不触发 TTL；②有在途未确认数据（乱序 gap）的会话最后 lane 断开后不被 idle TTL 回收，busy TTL 内 `JOIN` 重连成功并排空；③半关闭（已收客户端 FIN）会话最后 lane 断开后同样保留到 busy TTL，最终回收且 `reserved_bytes` 归零。
  - 现有 `all_lanes_gone_reclaims_after_ttl` 为完全空闲会话显式设置 `last_lane_idle_ttl=200 ms`；`thirty_concurrent_sessions_within_quota_and_cleanup` 断言 `30 × SESSION_RESERVATION`（300 MiB ≤ 320 MiB）；`quota_rejects_extra_sessions`（`max_sessions=1`）行为不变。

## 升级说明

- 无配置变更、无协议字节变更（仅上限数值与空闲回收 TTL）；现有 v0.2.7 配置与客户端可直接升级。
- 新版本服务端接受最多 8 条 lane；旧客户端仍可按自己的 lane 数使用（≤4 或 ≤8 均可）。
- 旧服务端（v0.2.7）仍把 lane 上限限制在 4，客户端发起第 5 条及以后 JOIN 会收到 `REJECT code=5` 并丢弃该 lane；如客户端依赖 8 lane，需先升级服务端。

## 制品校验

- 本版本提供 **linux-amd64（musl static-pie）**：`v2node-rust-linux-amd64.tar.gz`（10,509,126 B）。
- 压缩包内容：`v2node-rust`、`gen_x25519`、`vless_probe`、`xhttp_gateway`、`config.example.json`。
- 实际 sha256 见 Release 资产 `SHA256SUMS` 与下方（打包后补充）：
  - `v2node-rust-linux-amd64.tar.gz` SHA-256：`55313eca19fc2c92cdd4c75a2fa7923c57c9c10e11addf252c8824c2288bebfa`
  - `v2node-rust` SHA-256：`ae8d18b951e73a8eafc75450f0e1af8eb58cea7261f0152272a7317d2740da64`
- 二进制 `--version`：`v2node-rust 0.2.8`。

## 尚未覆盖

- 真实 Cloudflare 前端的空闲 >130 s / GOAWAY / 429 边界与多 CF 域名入口的 lane 分散/整入口回退（同 v0.2.7，尚未验证）。
- 8 lane 的真实 WAN 吞吐增益（当日生产链路带宽 0.02–0.5 MiB/s 且断 lane 频繁，未能与 4 lane 做同条件对比）；单核节点 8 lane 相对 command 1 的 CPU 代价沿用本地回环结论。
