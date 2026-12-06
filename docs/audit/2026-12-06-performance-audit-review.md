# v2node-rust 全量性能审计独立复核报告

- 复核日期：2026-12-06
- 复核对象：`docs/audit/2026-12-06-performance-audit.md`（1288 行，AUD-001~AUD-030）
- 代码基线：HEAD `69f1a4e`（`v0.2.4`）；复核开始时 `git status` 仅有两个未跟踪文件：`docs/audit/2026-12-06-performance-audit.md` 与 `get-packet.html`，无源码改动。
- 复核性质：**只读**。未修改 `src/`、`crates/`、`Cargo.toml`、`build.rs`、测试或脚本；未 commit / push / tag。本文件是本复核唯一新增文件。
- 工作区并发说明：复核开始时 `git status` 仅有 `get-packet.html` 与审计报告；复核过程中（11:51–11:57）检测到**另一并发会话**新增了 `docs/test-evidence/*`（含 `baseline-2026-12-06.md`、基准与构建日志、`audit-028/`）。这些文件不是本复核创建或修改的；复核结束时 `git diff --stat` 为空，说明所有**已跟踪**文件未被改动。本文仅把并发的构建/测试日志作为旁证，不把它当作 Linux 验收证据。
- 独立证据：
  - 逐行对照当前源码与 `git show v0.2.3:<file>` 基线；
  - 本机 `tokio-1.54.1/src/net/addr.rs`、`rustls-0.23.46/src/server/{server_conn,tls12,handy}.rs` 源码核对；
  - 在系统临时目录复制 HEAD 源码（不使用仓库 `target/`），对审计建议补丁与本文修正补丁做 `cargo check` / `cargo clippy -D warnings` / `cargo test` 验证；未在仓库内构建。
- 限制（必须与结论一起阅读）：
  1. 未运行 Linux build-host 的 e2e（`e2e_resilience.sh`、`e2e_report.sh`、`interop_xray.sh` 等）与 L1–L3 基准；**所有量化收益仍是估算，不是实测**；
  2. 未获得生产四节点的“每推送窗口活跃用户数”、客户端矩阵、CF/面板实际配置，因此 AUD-002/005/006/016/018 的最终定级仍需这些输入；
  3. 临时编译仅证明语法/类型/现有单测可过，**Windows 结果不作为验收**（`docs/benchmark-spec.md` §8 的既有口径）；
  4. 生产当前仍是 `v0.2.0`，`v0.2.4` 未部署；本报告与审计一样，只描述仓库代码，不能外推线上现状。

---

## 0. 复核方法与总体判断

复核按以下顺序进行：

1. 对 30 条逐条核对“位置→当前代码片段→调用链→触发频率→门控→严重度→补丁”；
2. 对 P1 与审计特别点（AUD-001/002/003/005/007/011/018/025）做调用链级复核；
3. 对每条补丁在临时副本中实际应用；能编译的跑 `cargo check`/`clippy`/`test`，不能编译的定位到具体错误；
4. 对照 `v0.2.3` tag 判断“既有优化回退/副作用/重复报告”；
5. 抽查 §3 既有修复表、§7.3 排除项、§7.5 T1–T14 的可执行性。

总体判断：

- **审计主体可信**：30 条中没有凭空捏造的条目；P1 三条的机制均能在当前源码中复现，P0=0 可辩护。
- **但不是“全部确认”**：8 条为部分确认；其中 AUD-004/008/011/020 的描述或补丁有实质性偏差，AUD-009/010/013/016 的补丁不能按原样采用。
- **“既有 10 项优化无回退”不成立（严格语义）**：AUD-001 与 AUD-002 分别是 `v0.2.4` 的 WS 半关闭改造与 8 批上限改造引入的失败路径/规模边界副作用；`v0.2.3` 对照可证。
- **审计自身报告质量有瑕疵**：§3 至少 7 处 AUD 交叉引用编号错误；§7.6 自检的“15 重点审 / 6 已审 / 3 参考”与实际“13 / 9 / 2”不符；多条行号有 ±3~12 行偏移（不影响结论，但影响可维护性）。

---

## 1. 复核结论总表（覆盖 30 条）

> 结论取值：**确认**＝主要事实、调用链、严重度与补丁方向成立；**部分确认**＝问题存在但机制/数字/补丁至少一项需要修正；**误报**＝事实不成立。本次没有完全虚构的条目（误报 0），但有 8 条部分确认与 1 条“非缺陷观察项”。

| ID | 原严重度 | 复核结论 | 修正严重度 | 一句话依据 |
|---|---|---|---|---|
| AUD-001 | P1 | 确认 | P1 | 失败握手后 `run_ws` 等泵 `drain+1s`，无上层总超时；`v0.2.3` 的泵在首方向结束即终止，故这是 `v0.2.4` 新引入的失败路径放大。理论最坏约 28 s（非加密）/38 s（加密双泵），审计 21–25 s 是低估。 |
| AUD-002 | P1 | 确认（条件性） | P1（需 >4000 活跃用户；否则 P2） | `MAX_SEND_BATCHES_PER_ROUND=8` 与 `NotSent` 永不淘汰均确认；`merge_not_sent` 在“每批 500 唯一用户”下无法合并；`v0.2.3` 无此上限（健康面板会全发），故“健康面板 + >4000 用户”的积压是 `v0.2.4` 副作用；429 风暴下的积压是旧问题。 |
| AUD-003 | P1 | 确认 | P1 | `tokio 1.54.1` 的 `lookup_host` 走 `spawn_blocking`；drop future 只停止等待、不停止 `getaddrinfo`；需要有效账号，但单个账号即可触发。补丁可编译。 |
| AUD-004 | P2 | 部分确认 | P3（T4 实测后可回 P2） | 公式确实漏计 WS staging/加密泵/TLS/UDP；但 224 KiB 未实测且把可选层混算；审计补丁会把现有单测 `connection_estimate_uses_relay_buffer` 从 128 改判为 224，直接失败。 |
| AUD-005 | P2 | 确认 | P2 | `ws_max_message_bytes=1 MiB` + tungstenite 整条消息聚合，鉴权前即可分配；4096×1 MiB=4 GiB 需攻击者实际上传 4 GiB，属条件性内存放大。 |
| AUD-006 | P2 | 确认 | P2（生产若未配 `trusted_x_forwarded_for` 应视为 P1） | `apply_trusted_xff` 的两条 `warn!` 无 `LogLimiter`；Cloudflare 正常流量也会带 XFF，故不只是“攻击者”触发。 |
| AUD-007 | P2 | 部分确认 | P3 | `dirty` 先清零后序列化、失败仅 warn 确认；但 `SpoolFileRef` 均为可序列化 plain struct，`to_vec` 失败基本只对应 OOM；锁内全量序列化的显著成本依赖 AUD-002 积压，应合并处理。 |
| AUD-008 | P3 | 部分确认 | P3 | 每帧 `split_to().freeze()+reserve` 重新分配确认；但审计 B 方案 `Bytes::copy_from_slice` **仍然分配**且多一次拷贝，不能称“零分配/6400 malloc→memcpy”。 |
| AUD-009 | P3 | 确认 | P3 | 缓存命中仍 `String::to_owned` + `Vec::clone` 确认；审计补丁未改返回类型、含 no-op hunk、`return Ok(addrs)` 还会触发 clippy `needless_return`，不能直接编译。 |
| AUD-010 | P3 | 确认 | P3 | WS 心跳每帧 `Mutex<Instant>` 确认；默认 `WsHeartbeatSecs=0`，默认零影响；补丁缺 `AtomicU64` 导入与 `unix_millis()` helper（当前不存在）。 |
| AUD-011 | P3 | 部分确认 | P3 | `up/down` 是**同一个 `relay_tcp` 任务里的两个 future（`select!`）**，不是两个任务；真实伪共享来自同一用户多连接跨 worker、以及分配器把不同用户 16 B 结构塞进同一 64 B 行。补丁方向（align+pad）仍成立。 |
| AUD-012 | P3 | 确认 | P3 | `RateBucket` 每块 `Mutex` 确认；仅 `speed_limit>0` 用户；默认 0 直接返回。 |
| AUD-013 | P3 | 确认 | P3 | 全局 `Mutex` + 线性 size 扫描确认；但审计按 `MAX_POOLED_BUFFERS/4` 分桶会把常见的“单一 size”池从 128 降到 32，反而削弱现有缓冲池。 |
| AUD-014 | P3 | 确认 | P3 | 每窗口 `users.all()` + `take/restore` 确认；约 0.1 ms/分钟量级，属观察项。 |
| AUD-015 | P3 | 确认 | P3 | UDP 每包 `write_all+flush` 确认；属产品/协议取舍，默认不改。 |
| AUD-016 | P3 | 确认 | P3 | 出站目标无 keepalive 确认；审计补丁 `crate::net::apply_tcp_keepalive` **编译失败**（binary crate 没有 `mod net`），应改为 `v2node_rust::net::...`。 |
| AUD-017 | P2 | 部分确认 | P3（实验项） | 两套 AEAD 后端事实确认（`Cargo.lock` 中 rcgen 同时依赖 aws-lc-rs/ring）；但这是优化机会而非缺陷，P2 过高；补丁是带省略号的草稿，不可直接编译。 |
| AUD-018 | P2 | 确认 | P2 | rustls 0.23.46 的 TLS1.2 状态化恢复确实使用 `session_storage`（`tls12.rs:151/888`）；开关只控制 `ticketer`；方案 A 在临时副本编译/测试通过。 |
| AUD-019 | P3 | 确认 | P3 | 16426 > 16384 的算术确认；补丁可编译；`100 MiB/s` 下实际是约 12800→6400 次写/s，审计 6400→3200 差 2×，方向正确。 |
| AUD-020 | P3 | 部分确认 | P3 | 6 次 `read_exact`、client-controlled padding ≤64 KiB 确认；但审计标题写“5 次”，补丁把 1232 字节的 `encrypted_pfs` 写成 1216，并提前读 1232 改变 0-RTT/非法长度错误路径。 |
| AUD-021 | P3 | 确认 | P3 | `IpAddr::to_string`、每请求 `BoxBody`、无 SIGTERM 均确认；建议不改分配。 |
| AUD-022 | P3 | 部分确认 | P3 | ring 组 `clone()` 计入计时确认；但 bench 已有 `W4-NI-ZA/W5-NI-ZA` 零分配对照，问题比描述窄；W7/W8/ML-KEM/WS/网关/DNS 缺口成立。 |
| AUD-023 | P3 | 确认 | P3 | 二次 nonce 锁确认；默认 Off；补丁引用不存在的 `set_nonce_usage_from_atomics`，需重构，不可直接编译。 |
| AUD-024 | P3 | 确认 | P3 | 60 s 同步 `fs::read` + X.509 解析确认；`spawn_blocking` 补丁可编译（`TlsManager: Clone`）。 |
| AUD-025 | P2 | 确认 | P2 | 同步 `File` + 全局 `parking_lot::Mutex`，tracing 在调用线程执行确认；`BufWriter` 补丁可编译，但不解决进程退出 flush/日志可见性，不能单独作为完整修复。 |
| AUD-026 | P3 | 确认 | P3 | reqwest `default-features=false` 未含 `http2` 确认；429/5xx 重试不消费 body 确认；审计“先取 status 再 `bytes()`”补丁可编译。 |
| AUD-027 | P3 | 确认 | P3 | 集合对账/3–6 RPC/无 keepalive 确认；建议保持现状。 |
| AUD-028 | P3 | 确认 | P3 | 缺上界确认；补丁可编译；但 1M 连接/16 MiB 消息仍可 OOM，审计“防 OOM”表述夸大。 |
| AUD-029 | P3 | 确认 | P3 | 串行启动 + 失败回滚确认；不建议本阶段改。 |
| AUD-030 | P3 | 部分确认 | 观察项（非缺陷） | 当前 thin LTO/CGU=1 判断成立，但 fat LTO/target-cpu/panic 属实验项，不是 P3 缺陷；panic=abort 建议正确。 |

**计数**：确认 22；部分确认 8；误报 0。修正后严重度：P1×3（001/002/003，002 条件性）、P2×4（005/006/018/025）、P3×22、观察项×1（030）。

**行号偏移说明**：审计行号整体基于 HEAD `69f1a4e`，但有多处偏移；下表逐条给出主位置核对（“一致”指语义位置一致，偏移 ≤2 行不单列）。偏移不影响语义确认，但会影响实现者定位。

| ID | 审计主位置 | HEAD 实际主位置 | 偏移/说明 |
|---|---|---|---|
| 001 | `listener.rs:313-331`、`vless.rs:97-111` | `listener.rs:304-333`（关键 320-330）、`vless.rs:86-115`（关键 105-112） | −9 / −11；默认值实际在 `config.rs:130/134/141/143`，不在审计所指 listener/vless |
| 002 | `node.rs:660-662,1376,1000-1022,1059-1069,1893` | `node.rs:662,1376,1000-1024,1058-1072,1875-1895` | 基本一致；`report_loop` 实际 1875-1895（审计只写 1893 调用点） |
| 003 | `vless.rs:406-419,452-476` | `vless.rs:416`（lookup）、`424-492`（函数）、`452`（timeout） | 首段 −10；核心行 452 一致 |
| 004 | `node.rs:603-625`、`vless.rs:974,1039`、`listener.rs:50,568-570` | `node.rs:606-625`、`vless.rs:974,1039`、`listener.rs:50,571-573` | −3 / 一致 / +3 |
| 005 | `config.rs:147`、`listener.rs:518-527,584-604` | `config.rs:135`、`listener.rs:527-533,589-624` | −12 / +9 / +5 |
| 006 | `listener.rs:716-737` | `listener.rs:716-736` | 一致 |
| 007 | `node.rs:1128-1151,1404-1428` | `node.rs:1131-1156,1426-1428` | +3~+5；outcome 后调用点实际 1426-1428 |
| 008 | `listener.rs:631-639` | `listener.rs:634-638` | +3 |
| 009 | `vless.rs:338-345,438,443,484` | `vless.rs:338-353,438,443,484` | get 函数尾部到 353；其余一致 |
| 010 | `listener.rs:576-582,615-639,660-662` | `listener.rs:576-582,615-648,660-662` | 中段尾部到 648；其余一致 |
| 011 | `state.rs:78-90`、`vless.rs:790-793` | 同 | 一致 |
| 012 | `state.rs:147-190`、`vless.rs:787-789` | 同 | 一致 |
| 013 | `buffers.rs:10-41` | `buffers.rs:10-41` | 一致 |
| 014 | `node.rs:1881-1888`、`state.rs:70-75` | `node.rs:1875-1886`、`state.rs:70-75` | −6 / 一致 |
| 015 | `vless.rs:1063-1088,988-989` | `vless.rs:1065-1085,988-989` | +2 / 一致 |
| 016 | `vless.rs:636-648`、`net.rs:16-27` | `vless.rs:636-655`（函数尾）、`net.rs:16-27` | 函数尾 +7；net 一致 |
| 017 | `Cargo.toml:62,70`、`proto/Cargo.toml:16`、`Cargo.lock:2147-2159` | `Cargo.toml:62,70`、`proto/Cargo.toml:16`、`Cargo.lock:2147-2155` | 一致；lock 尾部 rcgen 依赖实际到 2155 |
| 018 | `tls.rs:100-113,266-282` | 同 | 一致 |
| 019 | `encryption.rs:988-999` | 同 | 一致 |
| 020 | `encryption.rs:534-645,599-607,643` | `encryption.rs:534-645,599-610,645` | 尾部 +2；正文“六次读”正确，标题“5 次”错误 |
| 021 | `xhttp_gateway.rs:100-127,211-241` | `xhttp_gateway.rs:108-131,184-221,239` | 起点 +8；to_string 实际 239；BoxBody 实际 184-221 |
| 022 | `benches/proto_bench.rs:90-331,188-202` | `benches/proto_bench.rs:1-334,185-202` | ring 组 185-202；文件总长 334；ZA 对照在 202-230 |
| 023 | `capability.rs:533-552` | `capability.rs:533-551` | 一致（尾部 −1） |
| 024 | `tls.rs:290-306`、`node.rs:2036-2058`、`acme.rs:521-549` | `tls.rs:290-307`、`node.rs:2028-2060`、`acme.rs:548+` | −8 / 尾部；ACME `certificate_days_left` 实际 548 起 |
| 025 | `logging.rs:12-33,36-46,48-64`、`main.rs:45` | 同 | 一致 |
| 026 | `Cargo.toml:60`、`panel.rs:631-668` | 同 | 一致 |
| 027 | `xray_runtime.rs:104-202,212-232`、`xray_api.rs:71-84`、`xray_sync.rs:88-165` | `xray_runtime.rs:104-260`、`xray_api.rs:71-84`、`xray_sync.rs:88-205` | 函数边界略偏；核心 RPC 位置一致 |
| 028 | `config.rs:221-232` | `config.rs:221-232` | 一致 |
| 029 | `node.rs:2106-2134,172-207` | `node.rs:2106-2134,166-207` | 一致；`NodeRuntime::start` 实际 166 起 |
| 030 | `Cargo.toml:97-100`、`build.rs:1-26` | `Cargo.toml:97-100`、`build.rs:1-26` | 一致 |

---

## 2. 关键项详述

### 2.1 P1 三项

#### AUD-001（确认，P1）认证失败仍排空 10 s，未认证连接占用被放大

**代码事实（HEAD）**

- `src/listener.rs:304-333` `run_ws`：
  ```rust
  let result = vless::serve(io, early, client_ip, context).await;
  let mut pump = pump;
  let pump_deadline = config.drain_timeout + Duration::from_secs(1);
  if tokio::time::timeout(pump_deadline, &mut pump).await.is_err() {
      pump.abort();
  }
  result
  ```
  对 `Err` 与 `Ok` 一视同仁，均等待 WS pump。
- `src/vless.rs:86-115` `serve_with_options`：加密路径在 `serve_plain` 返回后同样
  `if timeout(drain, &mut pump).await.is_err() { pump.abort(); }`，即加密泵与 WS 泵可能各等一次 `drain_timeout=10s`。
- 默认值：`vless_handshake_timeout_secs=10`、`drain_timeout_secs=10`、`tls/ws_handshake_timeout=4`（`src/config.rs:130-143`）。**没有**连接级总超时；permit 由 accept 循环的 `ConnectionPermit` 持有到 `handle_connection` 整个 future 结束（`src/listener.rs:216-260`、`src/limits.rs:54-77`）。

**调用链与触发**

1. accept → TLS ≤4 s → WS Upgrade ≤4 s；
2. 客户端发送 22 字节非法 VLESS 头（版本/UUID/命令/地址类型任一非法）：`read_vless_request`（`src/vless.rs:214-248`）立即 `bail!`；
3. `serve_plain` 返回 `Err`；WS pump 的 outbound 因 app 端 EOF 结束，inbound 仍在等客户端 WS 帧（客户端不回应 Close）；
4. pump 内部半关闭状态机 `timeout(drain, &mut inbound)` 等 10 s；`run_ws` 外层再等 11 s（实际通常被内层 10 s 先结束）；
5. 认证失败连接占用 permit 约 `TLS + WS + drain ≈ 8~20 s`；若客户端连 22 字节都不发，则再叠加 `vless_handshake=10 s`：非加密节点**理论最坏约 28 s**；启用 VLESS Encryption 且握手已成功时，`serve_with_options` 的加密泵与 `run_ws` 的 WS 泵各等一次 `drain=10 s`，**理论最坏约 38 s**。

**与 v0.2.3 的关系（这是回退/副作用，不是重复报告）**

`git show v0.2.3:src/listener.rs` 的 `ws_to_io` 结尾是：

```rust
tokio::select! {
    () = inbound => {}
    () = outbound => {}
}
```

首方向结束即丢弃另一方向并结束 pump；`run_ws` 的外层 `timeout(drain, &mut pump)` 几乎立即返回。`v0.2.4` 为修复“WS 半关闭丢上传”引入 `select! + timeout(drain, 另一方向)` 状态机（`src/listener.rs:667-677`），把**正常**半关闭语义修对了，但把**失败路径**也纳入 10 s 排空。结论：AUD-001 是 `v0.2.4` 新引入的副作用，审计说“既有优化无回退”不成立。

**严重度**

P1 成立：未认证（WS Upgrade 后即可）触发、每连接 4~38 s、4096 全局 permit 可被持续占满；正常客户端会回 Close，故日常不显现。恶意刷新 4096 连接需要同时维持 4096 个 TLS/WS 连接（对 botnet 可行），属“恶意负载下的显著退化”，不是 P0（无线上故障证据、v0.2.4 未部署）。

**补丁**

审计补丁（提前 `if result.is_err()` 等待 250 ms 后 `pump.abort()`）在临时副本中通过 `cargo check/clippy/test`；与现有 `websocket_origin_fin_does_not_truncate_client_tail` 测试兼容。需要补 e2e：WS Upgrade 后发非法 22 B，断言 <1 s 关闭且 `ConnectionLimiter.active()` 回落（T1）。

#### AUD-002（确认但条件性，P1）8 批上限导致 >4000 活跃用户积压

**代码事实（HEAD）**

- `src/node.rs:657-662`：`MAX_BATCH_USERS=500`、`MAX_SEND_BATCHES_PER_ROUND=8`；
- `src/node.rs:1376`：`for _ in 0..MAX_SEND_BATCHES_PER_ROUND`；
- `src/node.rs:1000-1024` `enqueue_pending`：每 500 用户切批；
- `src/node.rs:1026-1055` `merge_not_sent`：只合并“相邻且并集 ≤500 唯一用户”的 `NotSent`；
- `src/node.rs:1058-1072` `should_drop_batch`：`NotSent => false`，永不淘汰；
- `src/node.rs:1168-1210` `take_next_outgoing`：FIFO 取第一个到期批；
- `src/node.rs:1875-1895` `report_loop`：每 `push_interval` 一次 `deliver_traffic()`（60 s deadline），poll_loop 仅在删除用户产生残留流量时额外调用一次（`src/node.rs:1627-1635`）。

**容量推导复核**

- N=5000：每窗口 10 批；每轮最多发 8 批，净增 2 批/分钟；
- N=10000：每窗口 20 批，净增 12 批/分钟；
- 为何 `merge_not_sent` 不能兜底：每批是 500 个**唯一**用户，相邻两批并集 1000 > 500，不满足合并条件；只有当单批用户数远小于 500 时才会合并。故 >4000 场景的积压推导成立。
- 1 小时后：N=5000 约 120 批、N=10000 约 720 批；按 25–50 KiB/批，spool 3–36 MiB；且每次状态变化都序列化**全部** `batches`（AUD-007），形成近似二次 I/O。

**与 v0.2.3 的关系（副作用，不是旧结论重复）**

`git show v0.2.3:src/node.rs` 的 `deliver()` 是 `while index < self.batches.len()` 全量遍历，没有 8 批上限；`v0.2.4` 为满足旧计划 P1-1 的“单轮请求有界”引入 `MAX_SEND_BATCHES_PER_ROUND`。要区分两种场景：
- **健康面板 + >4000 活跃用户**：v0.2.3 会在每轮发完全部 10/20 批，不会积压；v0.2.4 固定 8 批，产生净增。这是 `v0.2.4` 新引入的规模边界副作用。
- **429/5xx 风暴**：v0.2.3 也会保留 NotSent 并在下轮重试，积压是旧问题；`v0.2.4` 的退避/合并改善了一部分，但没有消除。AUD-002 的新价值在于第一种场景。

**审计把它写成“旧计划 P1-1 的残余”不够准确，应写成“健康面板 + >4000 用户的新规模边界 + 429 旧残余”。**

**严重度**

P1（条件性）：需要“每推送窗口活跃用户 >4000”。审计 §7.5 也承认这是未决问题；若生产数据远低于 4000，应降为 P2 观察。当前无该数据，故保留 P1 但标注条件；实现前先用 5000 用户 mock 复现（T2）。

**补丁**

删除常量、`for` 改 `loop` 在临时副本中编译/测试通过；退避 `next_attempt_unix` 保证同一轮不会重发失败批，deadline 是唯一上界。需同步更新 `src/node.rs:1362-1365` 的文档注释（审计已提示）。风险：如果面板极快且积压极大，一轮 60 s 内可能发出数百批；这正是期望的排空，但需在 5000 用户测试中确认面板压力可接受。

#### AUD-003（确认，P1）阻塞 DNS 不可取消，可耗尽 blocking 池

**代码事实与上游源码**

- `src/vless.rs:391-421` `resolve_targets` → `lookup_host((domain, port))`；
- `src/vless.rs:424-492` `resolve_domain_cached`：缓存命中直接返回；miss 在 `timeout_at(deadline, lookup())` 中等待（`452`）；
- `tokio-1.54.1` 本机源码 `src/net/addr.rs` 明确：
  ```rust
  MaybeReady(sealed::State::Blocking(spawn_blocking(move || {
      std::net::ToSocketAddrs::to_socket_addrs(&s)
  })))
  ```
  `MaybeReady` 被 drop 时 `JoinHandle` 被 drop，**blocking 任务 detach 并继续运行**；`timeout_at` 只停止等待。
- 默认 blocking 池最多 512 线程；攻击者用有效 UUID + 随机唯一域名，每个新 TCP/UDP 会话一次 miss，最多 4096 并发，阻塞线程被打满后，spool fsync/config 读/ACME 文件读等 `spawn_blocking` 全部排队。

**调用链可达性**

`read_vless_request` 先校验 UUID（`src/vless.rs:234-248`），因此需要**有效账号**；但一个有效账号即可发起 4096 个唯一域名连接。DNS TTL 30 s、负缓存 5 s 只能缓解重复域名，不能阻止随机子域。

**严重度**

P1 保留：单账号可让全节点（同一 tokio runtime）的控制面 blocking 工作排队，造成计费 spool 延迟、配置/证书读饥饿；属恶意负载下的显著退化。不是 P0（需有效账号 + 无线上证据）。

**补丁**

审计的 `static DNS_LOOKUPS: Semaphore = Semaphore::const_new(64)` + `timeout_at(deadline, async { acquire; lookup().await })` 在临时副本中编译/测试通过。代价是冷域名并发从 512 降到 64；64 × 20 ms ≈ 3.2k/s，仍高于 4096 连接正常新建速率。实现阶段建议：
- 若 `cargo check` 对 `lookup` 的 move 捕获报错，改为 `let permit = DNS_LOOKUPS.acquire_owned().await`（`Arc<Semaphore>`）再 `lookup()`；
- 压测 T3（iptables DROP 53，4096 唯一域名，观察 `/proc/<pid>/status` 的 Threads 与 spool 延迟）。

### 2.2 部分确认项

#### AUD-004（部分确认，P2→P3）容量估算低估

- 现状：`src/node.rs:606-610` `relay_kib * 3 + 32`（默认 32 KiB → 128 KiB）；`log_connection_capacity` 在 `612-625` 打印 `worst_case_buffer_mib`。
- 审计指出的漏项确实存在：WS 读/写各 16 KiB（`listener.rs:527-531`）、出站 staging 16 KiB（`628-638`）、加密泵 duplex 16 KiB + 2×16448 B（`encryption.rs:916-917,979-980`）、UDP 每会话 65535+65537 B（`vless.rs:974,1039`）、rustls 记录缓冲（未逐字段验证）。
- 但 224 KiB 是“WS + TLS + Encryption + UDP 全部叠加”的混合值，而 `estimate_connection_kib` 只接收 `RuntimeConfig`，不知道节点是否启用 Encryption/TLS、是否是 XHTTP 桥；对普通 WS 无加密节点会高估，对 1 MiB relay 或 UDP 会话仍会不足。**数字未实测（T4 未跑）**。
- **审计补丁有确定性缺陷**：把 `relay_kib*3+32` 改为 `(relay_kib*3+128).max(224)` 后，现有单测 `src/node.rs:2670-2673` `assert_eq!(estimate_connection_kib(&runtime), 32 * 3 + 32)` 失败。已在临时副本实测：`left: 224, right: 128`。
- 结论：问题方向确认，但补丁不能按原样采用；建议降为 P3（日志/运维口径），先做 T4 RSS 实测，或改为“分模式/最坏值”两个字段并同步改单测。

#### AUD-007（部分确认，P2→P3）spool 锁内序列化与 dirty 丢失

- `src/node.rs:1131-1156`：`self.spool_dirty = false` 在 `serde_json::to_vec` 之前；`Err` 分支仅 `warn!`，不恢复 dirty。**审计描述完全正确。**
- 但 `SpoolFileRef` 只含 `version` 与 `&Vec<SpoolBatch>`，字段均为可序列化 plain 类型；`to_vec` 失败基本只对应分配失败/OOM，此时进程也很难继续可靠运行。因此“dirty 丢失”是理论正确性缺陷，不是可观测的常态问题。
- 锁内全量序列化的真实成本来自 AUD-002 的积压：批次数 B 增大时每次状态变化 O(B)，每轮最多 8 次 → O(8B)；修好 AUD-002 后，正常 8 批快照的序列化可忽略。
- 补丁（Err 分支恢复 `spool_dirty=true`）可编译；建议与 AUD-002 同批实施，单独定级 P3。

#### AUD-008（部分确认，P3）WS 每帧分配

- `src/listener.rs:634-638`：`split_to(read).freeze()` 后 `reserve(frame_size)`；剩余 `BytesMut` 与冻结块共享分配，`reserve` 会重新分配。每 16 KiB 帧一次分配确认。
- **审计 B 方案不成立**：`bytes::Bytes::copy_from_slice(&buffer[..read])` 内部仍会分配一个新的 `Bytes`（通常一次 Vec 分配），再加一次 16 KiB memcpy；它把“1 次分配 + 0 次拷贝”变成“1 次分配 + 1 次拷贝”，不是“零分配”。审计“6400 次 malloc → memcpy”的对比错误。
- 导入提示也不准确：使用 `bytes::Bytes::copy_from_slice` 全路径时不需要新增 `use bytes::Bytes`。
- 建议：保留 A 方案（split_to/freeze），用 mimalloc/jemalloc 或 `perf` 决定；若要做 B，需要真正池化 `Bytes`（例如从 `BytesMut` 池取一块并 `freeze`，且不复用同一块），不能是 `copy_from_slice`。

#### AUD-011（部分确认，P3）伪共享机制描述错误，但问题存在

- `src/state.rs:78-90` `TrafficStorage { up, down }` 确认相邻；`src/vless.rs:790-793` 更新确认。
- **审计说“up/down 两个任务”不成立**：`relay_tcp` 里 `up`/`down` 是两个 future，被 `tokio::pin!` 后在**同一个任务**中 `select!`（`vless.rs:685-719`）；UDP 的 `up/down` 同样在同一个任务（`vless.rs:916-950`）。同一任务同一时刻只在一个 worker 上轮询，不存在“两个任务并发写同一行”的直接 ping-pong。
- 真实伪共享来源：
  1. 同一用户的多个连接是不同任务，可能在不同 worker 上同时写同一个 `Arc<TrafficStorage>`；
  2. `TrafficStorage` 只有 16 B，分配器会把多个**不同用户**的结构放进同一 64 B 缓存行，产生跨用户伪共享；
  3. 单连接任务在 work-stealing 迁移时也可能跨核，但非并发。
- `#[repr(align(64))]` + `_pad: [u8;56]` 可同时缓解 (1)(2)，补丁在临时副本编译/测试通过；`TrafficStorage` 仅在 `state.rs` 构造，无外部 literal。P3 合理。

#### AUD-017（部分确认，P2→P3）两套 AEAD 后端

- `Cargo.toml:62/70` 使用 `aws_lc_rs`，`crates/v2node-proto/Cargo.toml:16` 使用 `ring 0.17`，`Cargo.lock:2147-2155` 的 `rcgen` 同时依赖 aws-lc-rs/ring：**事实确认**。
- 但这是“优化机会”，不是缺陷：当前两套后端都能工作，线协议不变；没有证据显示 CPU 已成为瓶颈。P2 过高，建议 P3/实验项。
- 审计补丁只是带 `...` 的草稿，`aws-lc-rs` 的 `Nonce/Aad` 类型与 feature 名称都需重写；必须先用 W4/W5 + ML-KEM bench 证明 ≥5% P99 改善，再考虑切换。

#### AUD-020（部分确认，P3）加密握手读取与 padding

- `crates/v2node-proto/src/encryption.rs:534-645` 实际是 **6 次** `read_exact`：iv(16)、client public(32)、encrypted length(18)、PFS(`length`，正常 1232)、padding length(18)、padding(`padding_length` ≤65535)；标题写“5 次”与正文“六次”不一致。
- padding 长度由对端控制，服务端在 `vec![0u8; padding_length]` 前没有上界校验；4096 连接 × 64 KiB = 256 MiB 瞬时，P3 成立。
- **审计补丁错误**：
  1. 固定前缀把 `encrypted_pfs` 写成 1216 B，但 1-RTT 的 PFS 密文是 1184+32 明文 + 16 tag = **1232 B**；按 1216 读会少 16 B，后续 AEAD open 失败。
  2. 先读固定 1232 再解密 length，会改变 `length==32`（0-RTT，应立即拒绝）和非法 length 的快速失败路径，把立即报错变成等待握手超时。
  3. `encrypted_pfs` 从 `Vec` 变 `&[u8]` 本身可编译，但上述逻辑不成立。
- 正确的最小补丁：保留原读取顺序，只在 `vec![0u8; padding_length]` 前加：
  ```rust
  if padding_length > 8 * 1024 {
      bail!("VLESS encryption padding too large: {padding_length}");
  }
  ```
  已在临时副本编译通过。

#### AUD-022（部分确认，P3）基准口径

- `benches/proto_bench.rs:185-202` ring 组在 `b.iter` 内 `clone()` 确认；但同文件已有 `W4-NI-ZA/W5-NI-ZA`（约 `202-230`）复用缓冲的零分配对照，审计没有提到，导致“ring 组口径与 RustCrypto 不一致”的影响被夸大。
- W7/W8、ML-KEM、WS 帧、网关、DNS 缓存 workload 缺口成立；审计的 `iter_batched` 补丁需要真实补全 `seal_in_place_append_tag` 参数（当前 diff 有 `...`），不能按原样编译。
- P3 保留；建议先补 ML-KEM/WS 帧，再谈 W7/W8（需要把解析抽到 proto crate，属结构性改动）。

#### AUD-030（部分确认，非缺陷）

- `Cargo.toml:96-100` 的 thin LTO/CGU=1/strip、`build.rs:1-26`、CI 无 release 构建均确认；`panic="abort"` 不建议的论证正确。
- 但 fat LTO/target-cpu/feature 清理是实验项，不是“P3 性能缺陷”；建议移出发现计数，作为 §7.4 部署/构建实验清单。若保留 P3，应明确“无证据、无默认收益”。

### 2.3 补丁问题汇总（不能按原样采用）

| ID | 问题 | 证据/修正 |
|---|---|---|
| AUD-009 | 未改 `resolve_domain_cached` 返回类型；第二个 hunk 是 no-op；内层 `return Ok(addrs)` 触发 clippy `needless_return` | 需改成 `Result<Arc<Vec<SocketAddr>>>`，并改 `resolve_targets`/测试；见 §3.2 |
| AUD-010 | 缺 `AtomicU64` 导入；`unix_millis()` 不存在；`heartbeat.as_millis() as u64` 需处理 | 复用 `vless::activity_millis`（改为 `pub(crate)`），见 §3.2 |
| AUD-013 | `MAX_POOLED_BUFFERS/4` 把常见单一 size 池从 128 降到 32 | 用“总量 128”而非“每桶 32”；见 §3.2 |
| AUD-016 | `crate::net::apply_tcp_keepalive` 在 binary crate 不存在（`main.rs` 无 `mod net`） | 改为 `v2node_rust::net::apply_tcp_keepalive`；已在临时副本编译通过 |
| AUD-020 | 1216 vs 1232；提前读 1232 改变错误路径 | 只加 padding 上限；见 §3.2 |
| AUD-004 | 破坏现有单测 `connection_estimate_uses_relay_buffer` | 实测 `left:224, right:128` 失败；需同步单测并分模式 |

---

## 3. 修正后的可编译补丁

### 3.1 已在临时副本验证的补丁集

在 `/tmp/v2node-patched`（HEAD 源码副本）中应用以下补丁后：

- `cargo check --workspace --all-targets --offline` → 通过；
- `cargo clippy --workspace --all-targets --offline -- -D warnings` → 通过；
- `cargo test --workspace --offline` → 主 bin **162 passed / 0 failed / 1 ignored**；与仓库内并发基线日志 `docs/test-evidence/cargo-test-2026-12-06.log` 的 workspace **207 passed / 0 failed / 1 ignored** 一致（含 proto 契约 9、proto lib 11、主 lib 17、gateway 5、doc 3）。

补丁集包含：AUD-001、002、003、006、007、011、013（本文修正版）、016（本文修正版）、018、019、024、025、026、028、010（本文修正版）、020（本文修正版）。

> 说明：这是 Windows 临时副本的编译/单测证据，不是 Linux 验收；`cargo test` 通过不代表 e2e/性能通过。

### 3.2 需修正后采用的补丁

#### AUD-016：列出站 keepalive（修正 `crate::net` 路径）

```diff
--- a/src/vless.rs
+++ b/src/vless.rs
@@ -644,6 +644,13 @@ async fn open_target_connection(
         Ok(stream) => {
             stream.set_nodelay(true).ok();
+            let keepalive = context.runtime.tcp_keepalive_secs;
+            if keepalive > 0
+                && let Err(error) = v2node_rust::net::apply_tcp_keepalive(
+                    &stream,
+                    Duration::from_secs(keepalive),
+                )
+            {
+                debug!(%error, "outbound tcp keepalive partially applied");
+            }
             Ok(stream)
         }
```

注意：`vless.rs` 是 binary crate 的模块，`crate::net` 不存在；`v2node_rust::net` 才是库导出（`src/lib.rs:3-6`）。默认是否开启仍属产品决策。

#### AUD-010：WS 心跳原子化（复用 vless epoch）

```diff
--- a/src/vless.rs
+++ b/src/vless.rs
@@ -45,7 +45,7 @@ static ACTIVITY_EPOCH: OnceLock<Instant> = OnceLock::new();
-fn activity_millis() -> u64 {
+pub(crate) fn activity_millis() -> u64 {
--- a/src/listener.rs
+++ b/src/listener.rs
@@ -12,7 +12,7 @@ use std::{
-        atomic::{AtomicBool, AtomicUsize, Ordering},
+        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
@@ -15,7 +15,7 @@ use std::{
-    time::{Duration, Instant},
+    time::Duration,
@@ -576,7 +576,7 @@ fn ws_to_io<S>(
-        let last_activity = Arc::new(Mutex::new(Instant::now()));
+        let last_activity = Arc::new(AtomicU64::new(crate::vless::activity_millis()));
@@ -582,3 +582,3 @@ fn ws_to_io<S>(
-                    *inbound_activity.lock() = Instant::now();
+                    inbound_activity.store(crate::vless::activity_millis(), Ordering::Relaxed);
@@ -639,1 +639,4 @@ fn ws_to_io<S>(
-                                *outbound_activity.lock() = Instant::now();
+                                outbound_activity.store(
+                                    crate::vless::activity_millis(),
+                                    Ordering::Relaxed,
+                                );
@@ -660,3 +663,5 @@ fn ws_to_io<S>(
-                        let idle = outbound_activity.lock().elapsed();
-                        if idle >= heartbeat.saturating_mul(3) {
+                        let idle_ms = crate::vless::activity_millis()
+                            .saturating_sub(outbound_activity.load(Ordering::Relaxed));
+                        if Duration::from_millis(idle_ms) >= heartbeat.saturating_mul(3) {
```

注意：移除 `Instant` 导入，否则 `-D warnings` 下 unused import；测试里的 `std::time::Instant::now()` 使用全路径，不受影响。默认 `WsHeartbeatSecs=0` 时该补丁无运行时行为变化。

#### AUD-013：缓冲池分桶（保留总容量 128）

```diff
--- a/src/buffers.rs
+++ b/src/buffers.rs
@@ -10,7 +10,7 @@
 struct Pool {
-    buffers: Vec<Vec<u8>>,
+    buffers: std::collections::HashMap<usize, Vec<Vec<u8>>>,
 }
@@ -18,7 +18,7 @@
         Mutex::new(Pool {
-            buffers: Vec::new(),
+            buffers: std::collections::HashMap::new(),
         })
@@ -33,11 +33,9 @@ impl PooledBuffer {
-        let index = guard.buffers.iter().position(|buffer| buffer.len() == size);
-        let buffer = match index {
-            Some(index) => guard.buffers.swap_remove(index),
-            None => vec![0u8; size],
-        };
+        let buffer = guard
+            .buffers
+            .get_mut(&size)
+            .and_then(Vec::pop)
+            .unwrap_or_else(|| vec![0u8; size]);
@@ -65,7 +63,10 @@ impl Drop for PooledBuffer {
             let mut guard = pool().lock();
-            if guard.buffers.len() < MAX_POOLED_BUFFERS {
-                guard.buffers.push(buffer);
+            let total: usize = guard.buffers.values().map(Vec::len).sum();
+            if total < MAX_POOLED_BUFFERS {
+                guard
+                    .buffers
+                    .entry(buffer.len())
+                    .or_default()
+                    .push(buffer);
             }
```

注意：不要用审计的 `MAX_POOLED_BUFFERS / 4`；当前生产几乎单一 relay size，`/4` 会把空闲池 128→32，增加 churn。总量上限版本已编译并通过 `pooled_buffers_are_reused_with_the_requested_size`。

#### AUD-020：只加 padding 上限（不改读取顺序）

```diff
--- a/crates/v2node-proto/src/encryption.rs
+++ b/crates/v2node-proto/src/encryption.rs
@@ -641,6 +641,11 @@ impl EncryptionServer {
         let padding_length =
             u16::from_be_bytes([padding_length_plain[0], padding_length_plain[1]]) as usize;
+        // Client-controlled field: bound before allocating. Otherwise a
+        // failed pre-auth handshake can hold up to 64 KiB per connection.
+        if padding_length > 8 * 1024 {
+            bail!("VLESS encryption padding too large: {padding_length}");
+        }
         let mut encrypted_padding = vec![0u8; padding_length];
```

编译通过；不改变正常 Xray 客户端行为（其 padding 由服务端配置选择，正常 ≤ 配置上界）。若产品允许更大 padding，改为从 `PaddingConfig` 读取上限，而不是硬编码 8 KiB。

#### AUD-009：DNS 命中返回 Arc（示意，需实现阶段编译）

```diff
--- a/src/vless.rs
+++ b/src/vless.rs
@@ async fn resolve_targets(...) -> Result<Arc<Vec<SocketAddr>>> {
-    let targets = resolve_domain_cached(...).await?;
+    let targets = resolve_domain_cached(...).await?;
     ...
@@ async fn resolve_domain_cached<...>(...) -> Result<Arc<Vec<SocketAddr>>> {
-            DnsEntryValue::Resolved(addrs) if !addrs.is_empty() => Ok(addrs.as_ref().clone()),
+            DnsEntryValue::Resolved(addrs) if !addrs.is_empty() => Ok(addrs),
@@
-    let public: Vec<SocketAddr> = addrs.filter(...).collect();
+    let public: Vec<SocketAddr> = addrs.filter(...).collect();
     ...
-            DnsEntryValue::Resolved(Arc::new(public.clone()))
+            DnsEntryValue::Resolved(Arc::clone(&public_arc))
         };
+    let public_arc = Arc::new(public);
     ...
-    Ok(public)
+    Ok(public_arc)
```

实现注意：
- `resolve_targets` 的返回类型、`connect_happy`（`&[SocketAddr]`）与 UDP 的 `targets.iter()` 都要同步；`&Arc<Vec<_>>` 可经两次 deref 强转，但显式 `targets.as_slice()` 更清晰；
- 测试中 `resolve_domain_cached(...).unwrap()` 的 Vec 断言要改 `as_ref()`；
- `return match hit { ... => Ok(addrs), ... }` 不要写内层 `return`，否则 clippy `needless_return` 在 `-D warnings` 下失败。

### 3.3 不可按原样采用的补丁（结论）

- **AUD-004**：`(relay_kib*3+128).max(224)` 会使 `connection_estimate_uses_relay_buffer` 失败（实测 left 224 / right 128）。先做 T4，或改为分模式字段并同步测试。
- **AUD-008 B 方案**：`Bytes::copy_from_slice` 仍分配；不要以“零分配”名义合入。
- **AUD-020 合并读取**：1232 vs 1216 的协议错误；只保留 padding 上限。
- **AUD-025 BufWriter**：可编译，但 `tracing` 全局 subscriber 在进程退出时通常不会 drop，`BufWriter` 的 Drop flush 不保证执行；且日志文件可见性会延迟 8 KiB。若采用，必须在 `main` 的停机路径显式 flush（或改用有界日志通道）。不能把它当作完整修复。
- **AUD-017/AUD-023/AUD-030**：草稿/重构/实验项，必须实现阶段重写并基准。

---

## 4. 对审计覆盖矩阵、排除项与 §7.5 的抽查

### 4.1 覆盖矩阵

- `src/` 24 个 `.rs`（21 个顶层 + 3 个 bin）数量正确；`crates/v2node-proto`、`benches`、`build.rs`、根 `Cargo.toml`、`clippy.toml`、`config.example.json` 均已列入。
- **自检计数错误**：§7.6 写“15 重点审 / 6 已审 / 3 参考”，实际按 §2.1 表格为 **13 / 9 / 2**（重点：node、vless、listener、capability、panel、xray_runtime、tls、state、config、bridge、main、buffers、xhttp_gateway；已审：acme、xray_sync、xray_api、limits、logging、backoff、net、public_ip、lib；参考：gen_x25519、vless_probe）。
- 未审 `tests/`、`script/`、`docs/` 属声明范围，可接受；但 T14/e2e 未跑意味着“验收证据”仍缺。

### 4.2 §7.3 已排除项抽查

逐项核对，主要结论成立：

- 每包 `debug!`：tracing 宏在 disabled 时只做 enabled 检查，字段不求值；默认 `Log.Level=info`，排除成立。注意：`warn!`/`error!` 不受此保护，AUD-006/025 与之互补。
- `format!`/`Context`：启动/错误/每请求路径，非每包；成立。
- `Box::pin` per address：每连接每地址一次，最多 2–4 次；成立。
- `vec![0u8;65535]` UDP：每会话一次，非每包；代码已核对（`udp_up`/`udp_down` 在循环外分配）。
- 每连接 `tokio::spawn`：WS pump、加密泵、UDP watchdog 每会话 1–2 个；受 `MaxConnections`/`TaskTracker` 约束；成立。
- spool 每次 submit 一个 `tokio::spawn`：`scheduled` 原子单飞；成立。
- 网关 `BoxBody`：旧评审已排除；成立。
- prost 编码/解码：控制面；成立。
- `serde_json` 重复序列化：低频，积压时放大，已并入 AUD-007；成立。
- DashMap 全量遍历：停机/每分钟一次；成立。
- `#[allow(dead_code)]`：`xray_sync.rs:8`、`xray_api.rs:7` 确认；不是热点。
- `build.rs` protoc：`rerun-if-changed=proto/xray`；成立。
- 无界 channel：全仓无 `unbounded` 实际用法；成立。
- `std::thread::sleep`：仅 `backoff.rs:119/123` 单测；成立。
- 日志字段“总是求值”：机制正确；但日志 sink 的同步锁（AUD-025）是真问题，不能因此排除。
- `cfg!(debug_assertions)`/const bool：全仓无生产分支；成立；也没有 `#[cfg(feature)]` 代码门控（Cargo feature 本身不构成热路径差异）。

### 4.3 §7.5 T1–T14 可执行性

- T1/T2/T3/T5/T6/T7/T9/T10/T11 与发现一一对应，可执行；但 T3 应断言“blocking 线程绝对 ≤ 基线+64”而不是“≤ 上限预期”，因为 blocking 线程是惰性创建的；T4 的 200–260 KiB/220–280 KiB 目标没有代码依据，必须先测；T5 需要 1000 条真实 1 MiB 上传，注意客户端矩阵；T8/T12 需要新 bench，不能由现有基准替代。
- T13 门禁（fmt/clippy/test）正确，但 Windows 通过不算验收；T14 审计自述未执行，任何“既有优化无回退”结论都不能引用 T14。

### 4.4 与既有文档/修复的关系（抽查）

**§3 “10 项既有优化”逐项复核**（“附带”第 11 项单列）：

| 项 | 审计结论 | 复核结论 | 残余/关系 |
|---|---|---|---|
| 缓冲池（relay/encryption） | 成立 | 成立 | 池上限/线性扫描见 AUD-013；加密池直接 pop 无 size 过滤，但 `reserve` 会兜底 |
| XHTTP 头原地删除 | 成立 | 成立 | 每请求 `BoxBody` 仍存在（旧 P3-4 已排除） |
| TCP/UDP 空闲检测原子化 | 部分成立 | 部分成立 | WS 心跳仍是 `Mutex<Instant>`（AUD-010）；TCP/UDP 确认原子 |
| DNS TTL/LRU/负缓存 + Happy Eyeballs | 成立 | 成立 | blocking 池不可取消（AUD-003）、命中 key/Vec 分配（AUD-009） |
| Xray 集合对账 + 代际同步 | 成立 | 成立 | 5000 email 集合/3–6 RPC/无 keepalive（AUD-027） |
| spool 单飞异步写 | 成立 | 成立 | dirty 失败不重试（AUD-007）；>4000 用户积压（AUD-002） |
| WS 半关闭 | 成立但有放大面 | **成立但引入 P1** | 失败握手被纳入 10 s 排空（AUD-001）；`v0.2.3` 无此行为 |
| VLESS 头单读 | 部分成立 | 部分成立 | 固定 22 B 单读确认；地址仍二次读；加密握手 6 次读（AUD-020） |
| TLS 票证复用 | 1.3 成立/1.2 语义偏差 | 同 | `session_storage` 始终 256（AUD-018） |
| 停机 counters 冲洗 | 成立 | 成立 | SIGKILL/未配置 spool 仍丢当前窗口（既有边界） |
| （附带）每帧 `to_vec` 消除 | 成立但非零成本 | 成立但每帧仍分配 | `split_to/freeze+reserve` 省 memcpy 但仍 malloc（AUD-008） |

结论：**“主目标成立/部分成立”属实；“无一项回退”不属实**——AUD-001 是 WS 半关闭改造的失败路径副作用，AUD-002 是 8 批上限在健康面板 + >4000 用户下的新规模边界；两者都是 `v0.2.4` 引入，不是旧问题重复。若把“回退”严格限定为“吞吐/CPU 回退”，则没有直接证据；但审计原文没有限定口径，且 §3 把可用性/稳定性项与性能项混在同一张“无回退”表里，因此该表述至少不严谨，应改为“吞吐/CPU 未见回退；可用性/规模边界新增两个 P1 副作用”。

**与旧计划逐项关系**：

- **旧计划 P1-1（流量持锁 + NotSent 无界）**：`v0.2.4` 已把发送移出锁、加退避/单飞/合并；但 `MAX_SEND_BATCHES_PER_ROUND` 引入新的 >4000 积压（AUD-002）。审计把它当作“新发现”但未说明是 `v0.2.4` 修复的副作用，且 §7.1“无回退”与之矛盾。
- **旧计划 P2-5（WS 每帧分配）**：`v0.2.4` 用 `split_to().freeze()` 消除 memcpy，但 `reserve` 仍每帧分配；AUD-008 是旧结论的继续，审计未标注继承关系，且新 B 方案错误。
- **旧计划 P2-9（WS 半关闭丢上传）**：`v0.2.4` 已实现半关闭；AUD-001 是该实现的失败路径副作用，不是旧问题重复。
- **旧计划 P2-7（TLS 恢复）**：`v0.2.4` 复用了 ticketer，但 `session_storage` 语义未改；AUD-018 是旧结论的继续。
- **旧计划 P2-3（同步日志锁）**：AUD-025 基本重复旧结论，审计只新增 BufWriter 建议；应标注“旧结论延续”。
- **旧计划 P1-2（DNS）**：`v0.2.4` 已加缓存/Happy Eyeballs；AUD-003 是新发现的 blocking 池耗尽面，不是旧问题重复。
- **旧计划 P2-6（VLESS 头多读）**：固定头已单读，地址仍二次读；AUD-020 是加密握手路径的继续，审计未标注。

### 4.5 §3 交叉引用错误清单（报告质量，非代码缺陷）

| §3 行 | 错误引用 | 应为 |
|---|---|---|
| WS 心跳 | 见 AUD-014 | AUD-010 |
| DNS 残余 | 见 AUD-003/012 | AUD-003/009 |
| Xray 对账残余 | AUD-023 | AUD-027 |
| spool 残余 | AUD-020 | AUD-007 |
| VLESS 加密握手 | AUD-017 | AUD-020 |
| TLS1.2 语义 | AUD-010 | AUD-018 |
| 每帧 to_vec | AUD-011 | AUD-008 |

这些编号错误不影响发现本身，但会把实现者引到错误条目；建议修正后再作为施工依据。

---

## 5. 实现阶段分类清单

### 5.1 建议采纳（按优先级）

1. **AUD-002（P1，条件性）**：先补 5000 用户 mock 测试，确认生产单节点每窗口活跃用户数；若 >4000，下一补丁版修 8 批上限。与 AUD-007 同批。
2. **AUD-001（P1）**：失败路径提前 250 ms abort；补 e2e（T1）。
3. **AUD-003（P1）**：DNS 信号量 64；补 T3 压测。
4. **AUD-006（P2）**：XFF 日志限速；改动小、风险低。
5. **AUD-019（P3）**：`flush_limit + 64`；补计数 `poll_write` 单测。
6. **AUD-024（P3）**：证书 reload 移到 `spawn_blocking`；补 strace。
7. **AUD-026（P3）**：重试前消费 body；H2 需面板/CF 验证后再开。
8. **AUD-028（P3）**：配置上界；明确它不防全部 OOM。
9. **AUD-018（P2）**：优先方案 B（文档明确“开关只关 TLS1.3 ticket，TLS1.2 session-id 始终开”）；若安全评审要求关闭，采用方案 A（已编译/测试通过）。
10. **AUD-011（P3）/AUD-013（P3）/AUD-010（P3）**：有基准/心跳开启且压测显示热点时再做；AUD-013 用总量 128 的修正版。

### 5.2 暂缓/需基准

- **AUD-004**：先 T4 实测 RSS；不要先改公式。
- **AUD-008**：保留现状；mimalloc/jemalloc A/B 或 `perf` 证明后再动；不要用 B 方案。
- **AUD-009**：P3；等有 10k 新建连/秒的真实场景或分配器计数证据。
- **AUD-017**：先加 aws-lc-rs W4/W5 + ML-KEM bench；无 ≥5% P99 改善不切换。
- **AUD-020**：只加 padding 上限；不要合并读取。
- **AUD-022**：先补 ML-KEM/WS 帧 workload；W7/W8 需结构性抽离，暂缓。
- **AUD-023**：二次锁收益 ~20–40 ns/握手；除非 capability 上线且 1k 握手/s，暂缓。
- **AUD-025**：BufWriter 只能算临时缓解；需产品决定是否引入有界异步日志（旧计划已暂缓 tracing-appender）。
- **AUD-030**：fat LTO/target-cpu 需 Linux 同机 5 轮；无 ≥2% 不改；`panic=abort` 保持不建议。

### 5.3 需产品决策

1. **AUD-005**：`WsMaxMessageBytes` 默认是否从 1 MiB 降到 256 KiB；需客户端矩阵（Xray/MClash/Clash Verge）。
2. **AUD-016**：出站 keepalive 是否默认开启（会新增探测流量）。
3. **AUD-018**：`TlsSessionResumption=false` 的语义（只关 1.3 还是也关 1.2 session-id）。
4. **AUD-021**：网关是否要 SIGTERM 排空 H2；当前 systemd 直接杀可接受的话不必改。
5. **AUD-025**：是否接受极端拥塞下丢日志（有界通道）或依赖 journald。
6. **AUD-002**：生产单节点每窗口活跃用户数；决定 P1/P2。
7. **AUD-013**：缓冲池是否按 size 分桶；若分桶，总量上限策略。
8. **AUD-028**：上界数值（1 MiB relay / 64 KiB header / 16 MiB message / 1M conns）是否与产品容量目标一致。
9. **AUD-030**：是否允许 `target-cpu=x86-64-v3` 构建与回退制品。

### 5.4 不建议

- AUD-008 B 方案（copy_from_slice 仍分配）。
- AUD-020 合并读取（协议/错误路径错误）。
- AUD-004 公式按 224 直接替换（测试失败/混合可选层）。
- AUD-013 `/4` 分桶（削弱缓冲池）。
- AUD-025 仅 BufWriter（不解决退出 flush/可见性）。
- AUD-030 `panic="abort"`（降低可用性）。
- AUD-015 UDP 批量（改变低延迟语义，需客户端矩阵）。

---

## 6. 最终结论

1. **30 条全部有结论**：确认 22、部分确认 8、误报 0；P0=0 可辩护（无线上故障/无条件中断/可直接利用证据；`v0.2.4` 未部署）。
2. **P1 三条均成立**：AUD-001、AUD-002（条件性）、AUD-003。其中 AUD-001/002 是 `v0.2.4` 改造引入的失败路径/规模边界副作用，审计“既有 10 项无回退”不成立；应改为“主目标成立，但 WS 半关闭与 8 批上限各引入一个 P1 副作用”。
3. **补丁可编译性分层**：AUD-001/002/003/006/007/011/018/019/024/026/028 及本文修正的 AUD-010/013/016/020 在临时副本通过 check/clippy/test；AUD-009/017/023/030 需实现阶段重写；AUD-004 补丁会破坏现有单测；AUD-025 仅 BufWriter 不完整。
4. **量化收益均未实测**：审计的 6400 次/s、0.1–0.3 核、224 KiB 等数字是模型估算；T4/T8/T10/T12 未跑，T14 未执行。实现阶段必须先建 Linux 同机基线。
5. **报告质量**：§3 有 7 处 AUD 交叉引用错误；§7.6 覆盖计数 15/6/3 与实际 13/9/2 不符；多条行号有 ±3–12 行偏移；建议修正后再作为施工依据。

**遗留阻塞项（按顺序）**

1. 生产规模数据（每窗口活跃用户数）→ AUD-002 定级；
2. Linux build-host e2e/bench（T1/T2/T3/T4/T10/T12/T13/T14）；
3. 产品决策：AUD-005/016/018/021/025；
4. 补丁修正：AUD-009/010/013/016/020、AUD-004 单测、AUD-025 flush；
5. `v0.2.4` 未部署；线上仍 `v0.2.0`，所有结论不能外推生产。

---

*复核报告结束。未实施任何优化；未修改生产代码；未 commit/push。*
