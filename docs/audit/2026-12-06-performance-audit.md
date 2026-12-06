# v2node-rust 全量性能与架构审计（网络协议 + 服务器硬件）

> 2026-12-06 复核后勘误：结论以 docs/audit/2026-12-06-performance-audit-review.md 为准。

- 审计日期：2026-12-06
- 审计对象：`D:\wxmuma\v2node-rust`，HEAD `69f1a4e`，`Cargo.toml version = "0.2.4"`
- 事实基线：生产四节点仍运行 `v0.2.0`，v0.2.4 **未部署**；本报告全部结论只针对仓库代码，不代表线上现状。
- 审计性质：**只读**。未修改 `src/`、`crates/`、`Cargo.toml`、测试或脚本；唯一新增文件为本报告。未执行 commit / push / tag / Release。
- **行号基线**：本报告行号基于 HEAD `69f1a4e`。复核后工作区存在并发实现改动，当前工作树部分文件行号已后移；定位请以 `git show 69f1a4e:<file>` 为准。
- 输入基线：`docs/improvement-plan.md`、`docs/optimization-plan-2026-12-04.md`、`docs/review-final-2026-12-04.md`、`docs/review-round2-2026-12-04.md`、`docs/benchmark-spec.md` v1.0、`CHANGELOG.md`、`docs/audit/2026-12-01-xhttp-node-contract.md`、`config.example.json`、`README.md`。
- 报告分节落盘状态：第 1 节（骨架/摘要占位/覆盖矩阵/既有修复复核）✅；第 2 节（核心热路径）✅；第 3 节（协议/加密/能力层）✅；第 4 节（控制面与外围）✅；第 5 节（汇总/部署建议/实测清单）✅。执行摘要最终数字以第 5 节为准。

---

## 1. 执行摘要（复核后定稿见 §7.1）

> 本节在第 7 节完成后回填。为避免中断导致报告不可用，先给出骨架：发现总数、P0–P3 分布、前 10 项索引已在 §7.1 定稿（30 项：P0 0 / P1 3 / P2 7 / P3 20）。

**结论预览（2026-12-06 复核后）**：未发现 P0；确认 3 项 P1（未认证连接占用上限可被放大、流量上报每轮批次数上限导致 >4000 活跃用户时积压无界、DNS 阻塞解析不可取消可耗尽 blocking 池）；P2/P3 以协议系统调用、内存核算、加密后端与可观测性为主。复核结论为 22 条确认、8 条部分确认、0 条误报；既有 10 项优化**主目标成立**，但 AUD-001/002 是 v0.2.4 引入的 P1 副作用，不能表述为“无回退”。所有 P0–P3 均**未**在本阶段实施。

---

## 2. 覆盖矩阵

状态定义：**重点审**＝逐行阅读并做调用链/频率分析；**已审**＝完整阅读、无热点或仅外围结论；**参考**＝非生产路径，只做行为/风险确认。

### 2.1 `src/`（24 个 `.rs`，含 3 个 bin）

| 文件 | 行数 | 状态 | 说明 |
|---|---:|---|---|
| `src/node.rs` | 3112 | 重点审 | 启动/热更新/停机、用户对账、流量批次、spool、后台循环；P1 上报批次数上限在此 |
| `src/vless.rs` | 2412 | 重点审 | VLESS 头解析、DNS 缓存/Happy Eyeballs、TCP/UDP relay、Activity、限速接入；P1 握手失败排空在此 |
| `src/listener.rs` | 2229 | 重点审 | WS/TLS 入口、连接上限、early data、XFF、WS 半关闭、心跳、每帧分配 |
| `src/capability.rs` | 1407 | 重点审 | HMAC 能力令牌、nonce 存储、指标；默认 `off`，只在握手期生效 |
| `src/panel.rs` | 1288 | 重点审 | 面板 HTTP 客户端、ETag/body hash、msgpack/JSON、流量/在线上报、429 分类 |
| `src/xray_runtime.rs` | 810 | 重点审 | Xray 用户集对账、代际并发、disable_all、5000 用户重建 |
| `src/acme.rs` | 708 | 已审 | ACME HTTP-01/DNS-01、Cloudflare、证书轮换；仅低频控制面 |
| `src/xray_sync.rs` | 660 | 已审 | 纯状态机；含 `#![allow(dead_code)]`，无运行时热路径 |
| `src/tls.rs` | 611 | 重点审 | rustls 配置、证书热载、SNI resolver、session_storage/ticketer；TLS1.2 恢复语义在此 |
| `src/xray_api.rs` | 583 | 已审 | tonic gRPC 客户端、6 RPC/用户冷启动、inbound 全量列举 |
| `src/state.rs` | 548 | 重点审 | DashMap 用户表/计数器、RateBucket、Limiter、LinkManager；伪共享点在此 |
| `src/config.rs` | 486 | 重点审 | 默认值/校验、watcher（mtime+size + SHA-256）、spawn_blocking 读取 |
| `src/bridge.rs` | 407 | 重点审 | XHTTP loopback 桥、PROXY v2、fallback 在线统计、连接上限 |
| `src/limits.rs` | 171 | 已审 | ConnectionLimiter CAS + RAII permit；无阻塞 |
| `src/main.rs` | 191 | 重点审 | 运行时组装、配置热更新编排、信号退出；tokio 默认线程配置 |
| `src/logging.rs` | 107 | 已审 | tracing fmt + 同步 `File` 写入 + reload；日志风暴风险 |
| `src/backoff.rs` | 126 | 已审 | accept 退避与 5 s 窗口日志限速；正确 |
| `src/buffers.rs` | 87 | 重点审 | 全局 relay 缓冲池（128×，按精确 size 线性匹配） |
| `src/net.rs` | 45 | 已审 | TCP keepalive 封装；3 个 setsockopt/连接 |
| `src/public_ip.rs` | 86 | 已审 | 公网 IP 判定；纯函数 |
| `src/lib.rs` | 6 | 已审 | 仅 4 个 pub module，无逻辑 |
| `src/bin/gen_x25519.rs` | 10 | 参考 | 密钥生成小工具，非服务进程 |
| `src/bin/vless_probe.rs` | 438 | 参考 | 测试/探针客户端，非生产节点路径 |
| `src/bin/xhttp_gateway.rs` | 495 | 重点审 | 独立进程：loopback TLS/H2 网关、XFF 清洗、H2C 回源 |

### 2.2 `crates/v2node-proto`、benches、构建配置

| 对象 | 行数/规模 | 状态 | 说明 |
|---|---:|---|---|
| `crates/v2node-proto/src/encryption.rs` | 1427 | 重点审 | VLESS Encryption 1-RTT 握手、AeadState(ring)、帧泵、BUF_POOL、BLAKE3 自实现 |
| `crates/v2node-proto/src/lib.rs` | 11 | 已审 | 仅导出 `encryption` |
| `crates/v2node-proto/Cargo.toml` | — | 已审 | 生产依赖含 `ring 0.17`、`ml-kem 0.3.4`；与主包 aws-lc-rs 并存 |
| `benches/proto_bench.rs` | 334 | 重点审 | W1–W6 + ring/ChaCha 对照；缺 W7/W8、ML-KEM、帧泵与网关 |
| `build.rs` | 26 | 已审 | `rerun-if-changed=proto/xray`；protoc vendored；`build_server(false)` |
| `Cargo.toml`（workspace/包/profile） | 100 | 重点审 | profile thin LTO/CGU=1/strip；未设 allocator、panic、target-cpu；reqwest 未启 http2 |
| `clippy.toml` | — | 已审 | 阈值仅影响 pedantic 观测，不影响运行时 |
| `config.example.json` | 66 | 重点审 | 默认值与 `RuntimeConfig::default` 一致；作为部署基线 |
| `examples/bench_l2_pump.rs` / `bench_l3_loopback.rs` | 198/423 | 参考 | 基准规范 L2/L3，非生产代码；用于验证方法建议 |
| `tests/`、`script/`、`docs/` | — | 参考 | 按任务约定不做逐行性能审计 |

**只读验证**：`cargo clippy --workspace --all-targets --offline -- -D warnings` → 退出码 0（2026-12-06 本机）。`cargo tree -e normal -i ring/aws-lc-rs` 确认两种加密后端同时在正常依赖图。未运行 `cargo bench`（Task 禁止改动；Windows 数字不作验收，见 `benchmark-spec.md` §8）。

---

## 3. 既有修复复核表（v0.2.3/v0.2.4，不重复计为新发现）

| 旧项/提交 | 当前实现位置 | 结论 | 复核说明与残余风险 |
|---|---|---|---|
| 缓冲池（relay / encryption） | `src/buffers.rs:10-68`；`crates/v2node-proto/src/encryption.rs:20-37` | **成立** | 两个独立池（relay 按 size 线性匹配、encryption 直接 pop）；稳态不再每连接 2×16 KiB 零初始化。池上限 128，RSS 高水位约 4 MiB(relay)+2 MiB(enc)，不会回落；非回退。 |
| XHTTP 头原地删除（网关） | `src/bin/xhttp_gateway.rs:211-228`, `231-243` | **成立** | `*upstream_request.headers_mut() = parts.headers`，无 HeaderMap 重建；仍有每请求 `BoxBody` 动态分发（旧 P3-4 已排除）。 |
| TCP/UDP 空闲检测原子化 | `src/vless.rs:43-71`, `784-786`, `1056` | **部分成立** | TCP/UDP relay 已用 `AtomicU64` 毫秒时间戳；**WS 心跳仍用 `Mutex<Instant>` 每帧加锁**（`src/listener.rs:582,639,661`），属范围外残留，见 AUD-010。 |
| DNS TTL/LRU/负缓存 + Happy Eyeballs | `src/vless.rs:273-492`, `494-604` | **成立** | TTL 30 s/负缓存 5 s/LRU 4096/300 ms 竞速/失败失效均存在。残余：阻塞解析不可取消、key `String` 每次分配、命中仍 clone Vec、O(capacity) 淘汰，见 AUD-003/009。 |
| Xray 集合对账 + 代际同步 | `src/xray_runtime.rs:104-260` | **成立** | 全 email 集合比较（同数不同集也重建）、`add_only` 重启快速路径、`generation` 旧代不落库、`sync_lock` 串行化。残余：每轮 5000 email 字符串分配、stale 串行移除（AUD-027）。 |
| spool 单飞异步写 | `src/node.rs:829-921`, `1131-1156` | **成立** | `pending` 覆盖 + `scheduled` 原子单飞 + `spawn_blocking`；提交前只在锁内序列化。残余：整快照序列化在 reporter 锁内、序列化失败时 `spool_dirty` 已清零不重试（AUD-007）。 |
| WS 半关闭 | `src/listener.rs:680-694`, `576-677` | **成立但有放大面** | 首方向结束后按 `drain_timeout` 等另一方向，Close/EOF 处理正确；但**认证失败也执行 10 s 排空**，把未认证连接的 permit 持有时间放大到 21–25 s，见 AUD-001。 |
| VLESS 头单读 | `src/vless.rs:214-246` | **部分成立** | 固定 22 B 已一次 `read_exact`；地址（domain 长度+字节）仍是第二次读。加密握手仍为 6 次 `read_exact`（AUD-020），不影响线上协议。 |
| TLS 票证复用 | `src/tls.rs:266-282` | **成立（1.3）/语义偏差（1.2）** | ticketer 跨 `apply_node` 重建复用；但 `session_storage` 始终为 `ServerSessionMemoryCache::new(256)`，TLS1.2 session-id 恢复实际开启，与“`TlsSessionResumption=false` 即关闭恢复”的文档口径不一致，见 AUD-018。 |
| 停机 counters 冲洗 | `src/node.rs:459-467`, `1488-1528`, `541-599` | **成立** | `take_all` swap 每个计数器、未知 uid 丢弃、spool 即时入队；SIGKILL/未配置 spool 仍会丢当前窗口（既有边界，非回退）。 |
| （附带）每帧 `to_vec` 消除 | `src/listener.rs:634-638` | **成立但非零成本** | `split_to().freeze()` 省掉 16 KiB memcpy，但 `reserve(frame_size)` 在拆分后每次仍分配新 16 KiB（AUD-008）。建议以基准决定是否换回“复用缓冲+copy”。 |

**总体结论（按 2026-12-06 复核）**：10 项既有优化的**主目标成立**；但 **AUD-001（WS 半关闭在失败路径的执行）与 AUD-002（每轮 8 批上限）是 v0.2.4 改造引入的 P1 副作用**，因此不能表述为“全部成立、无回退”。其余项无回退；AUD-018 属 TLS 票证复用的语义偏差而非性能回退。复核确认 22 条、部分确认 8 条、误报 0 条。

---

## 4. 发现清单（第 2 节：核心热路径）

> 编号规则：AUD-001 起递增。旧项关联在“关联”字段标注。所有补丁为**建议**，本阶段未实施；标注“需实现阶段验证”的补丁需在 Linux 构建机跑 `cargo fmt/clippy/test` 与对应 e2e。

### AUD-001 [P1][并发/可用性] 认证失败连接仍执行 10 s 排空，未认证连接占用上限被放大 2 倍

- 位置：
  - `src/listener.rs:304-333`（`run_ws`，关键 320-330：`vless::serve(...).await` 后无条件等待 pump）
  - `src/vless.rs:86-115`（加密路径，关键 105-112：同样在 `serve_plain` 返回后等待 pump 10 s）
  - `src/config.rs:132-133,141,146`（`WsHandshakeTimeoutSecs=4`、`VlessHandshakeTimeoutSecs=10`、`DrainTimeoutSecs=10`、`TlsHandshakeTimeoutSecs=4`）
- 严重度：**P1**（高负载/恶意连接下全局 `MaxConnections` 被快速耗尽）
- 类别：并发 / 连接生命周期
- 根因：WS 半关闭排水逻辑（v0.2.4 新行为）对所有结果一视同仁。认证失败、VLESS 头超时、device limit 拒绝时 `serve` 立即返回 `Err`，但 `run_ws` 仍执行 `timeout(drain_timeout + 1s, pump)`；此时对端只要不回 WS Close，pump 的 inbound 方向会一直等，直到 11 s 超时才 `abort`。
- 调用链与频率：
  1. accept → TLS（≤4 s）→ WS Upgrade（≤4 s）→ `vless::serve`；
  2. 客户端发送 22 字节非法头或什么都不发 → `read_vless_request` 立即报错/10 s 超时；
  3. `serve` 返回 Err → `run_ws` 等 pump ≤11 s；
  4. permit 在整个链路期间持有 -> 单连接占用 4+4+10+11 ≈ **21–25 s**。
  未认证攻击者每 11 s 刷新 4096 个连接即可持续占满上限；每连接约 128–224 KiB 缓冲，约 0.5–0.9 GiB。正常客户端会回 Close，因此日常不显现；这是“失败路径”而非稳态热路径，但触发成本极低。
- 建议补丁：
```diff
--- a/src/listener.rs
+++ b/src/listener.rs
@@ -317,8 +317,17 @@ async fn run_ws<S>(
     );
     let result = vless::serve(io, early, client_ip, context).await;
     let mut pump = pump;
+    // 认证/握手失败没有业务尾部可排空：先给 250 ms 发送 Close，
+    // 随后立即取消泵，避免未认证连接把 permit 持有 10 s 以上。
+    if result.is_err() {
+        let _ = tokio::time::timeout(Duration::from_millis(250), &mut pump).await;
+        pump.abort();
+        return result;
+    }
     // The pump task already bounds its own half-close drain; this outer wait is
```
```diff
--- a/src/vless.rs
+++ b/src/vless.rs
@@ -104,6 +104,13 @@ pub async fn serve_with_options<S>(
         let result = serve_plain(app, client_ip, context.clone(), allow_udp, report_online).await;
         let drain = Duration::from_secs(context.runtime.drain_timeout_secs.max(1));
         let mut pump = pump;
+        if result.is_err() {
+            // 同上：错误路径无需等待对端 Close。
+            let _ = timeout(Duration::from_millis(250), &mut pump).await;
+            pump.abort();
+            return result;
+        }
         if timeout(drain, &mut pump).await.is_err() {
```
- 编译注意：`pump` 在 `if` 内被 move 后分支必定 `return`，NLL 允许后续使用；`Duration`/`timeout` 已在两个文件导入。**需实现阶段验证**（clippy `needless_return` 可能建议去掉 `return`，但此处必须保留）。
- 量化收益：失败连接占用从 ~21 s 降到 ~14 s（TLS/WS/握手本身）以内，恶意刷新速率需求提高约 1.5–2 倍；更关键的是把“失败即释放”恢复为直觉语义。适用于所有 WS/TLS 节点，默认配置即生效。
- 信心：**高**（代码路径直接可见）。
- 验证：`tests/e2e_limits.sh` 基础上增加用例：完成 WS Upgrade 后发送非法 VLESS 头，断言服务端在 <1 s 内关闭 TCP 且 `ConnectionLimiter.active()` 回落；用 `ss -tn state established '( sport = :<port> )'` 计数。

---

### AUD-002 [P1][IO/计费] 每轮最多 8 个流量批次：>4000 活跃用户时 NotSent 积压无界

- 位置：
  - `src/node.rs:662`（`MAX_SEND_BATCHES_PER_ROUND: usize = 8`）
  - `src/node.rs:1376`（`for _ in 0..MAX_SEND_BATCHES_PER_ROUND`）
  - `src/node.rs:1000-1024`（`enqueue_pending` 每 500 用户切一批）
  - `src/node.rs:1058-1072`（`NotSent` 永不丢弃；只有 Unknown/Sending 会过期）
  - `src/node.rs:1875-1895`（`report_loop` 每轮只调用一次 `deliver_traffic`）
- 严重度：**P1**（规模超过 8×500=4000 活跃用户/推送窗口后，账务延迟线性增长、spool 与内存无界增长）
- 类别：IO / 计费 / 背压
- 根因：`report_loop` 每个 `push_interval` 把全部有流量用户切成 `ceil(N/500)` 个批次，但发送阶段每轮硬上限 8 批。丢弃规则对 `NotSent` 永不生效，因此第 9 批起永远留在队尾；下一轮又追加新批次，积压只增不减。`poll_loop` 仅在“删除用户产生残留流量”时额外调用一次 deliver，不构成常规排空路径。
- 调用链与频率：`report_loop`（默认 60 s）→ `traffic.lock()` 收集所有用户 counters → `enqueue_pending()` 切批 → `deliver_traffic()` → `deliver_traffic_until(now+60s)` → 8 次后退出。N=5000 时每窗口新增 10 批、发 8 批，净增 2 批/分钟；N=10000 时净增 12 批/分钟。每批 JSON 约 25–50 KiB（500 用户），积压 1 小时后 120–720 批、3–36 MiB spool；且每次状态变化都序列化**整份** spool（见 AUD-007），呈近似二次增长。
- 建议补丁（用 deadline 取代固定批次数；退避已阻止 429 风暴在同一轮内重试）：
```diff
--- a/src/node.rs
+++ b/src/node.rs
@@ -657,9 +657,6 @@ const MAX_BATCH_USERS: usize = 500;
 const UNKNOWN_REPLAY_SECS: u64 = 240;
 const SPOOL_VERSION: u32 = 1;
-/// Upper bound on panel requests per deliver pass: a 429/5xx storm must not turn
-/// one report cycle into an unbounded retry loop.
-const MAX_SEND_BATCHES_PER_ROUND: usize = 8;
@@ -1373,7 +1370,10 @@ async fn deliver_traffic_until(traffic: &Mutex<TrafficReporter>, deadline: tokio
     let Ok(_single_sender) = tokio::time::timeout_at(deadline, deliver_lock.lock()).await else {
         return;
     };
-    for _ in 0..MAX_SEND_BATCHES_PER_ROUND {
+    // 退避时间保证同一轮不会重发失败批次；deadline（默认 60 s）是唯一上界。
+    // 固定 8 批会在 >4000 活跃用户/窗口时造成 NotSent 永久积压。
+    loop {
         if tokio::time::Instant::now() >= deadline {
             break;
         }
```
- 编译注意：删除常量后同步更新 `src/node.rs:1365` 的文档注释（否则 `-D warnings` 只会在文档上过时，不会报错）；`loop` 的退出条件依赖 `take_next_outgoing` 返回 `None` 或 deadline。**需实现阶段验证**。
- 量化收益：N=5000 时每轮 10 次请求（约 1–2 s，RTT 100 ms 量级）即可清零；积压不再增长。对 429/5xx 无放大：失败批次的 `next_attempt_unix` 已按 2→60 s 退避，同一轮不会再次选中。适用于所有节点；默认值不变。
- 信心：**高**（常量与循环直接可见；合并/丢弃规则已核对）。
- 验证：单测构造 5000 个用户 × 1 分钟流量，调用一次 `deliver_traffic_until`，断言 `batches.is_empty()`；或 mock panel 记录请求数 = 10。e2e：`tests/e2e_report.sh` 扩展 5000 用户用例。

---

### AUD-003 [P1][并发/可用性] DNS 使用阻塞 `lookup_host` 且不可取消，可耗尽 512 个 blocking 线程

- 位置：
  - `src/vless.rs:416`（`lookup_host((domain, port))`；函数体 424-492）
  - `src/vless.rs:452`（`timeout_at(deadline, lookup())`；后续 453-491 处理过滤/缓存）
  - 依赖事实：tokio 1.54.1 `lookup_host` 内部通过 `spawn_blocking` 调 `to_socket_addrs`（本机 `tokio-1.54.1/src/net/addr.rs` 的 `MaybeReady::Blocking`）；future 被 drop 时 JoinHandle detach，**getaddrinfo 线程继续运行到系统解析超时**。
- 严重度：**P1**（持有有效 VLESS 账号的用户即可触发；影响新连接目标解析与同进程所有 `spawn_blocking` 工作）
- 类别：并发 / DNS
- 根因：DNS 缓存只缓解重复域名；攻击者可用随机子域（或大量不同目标）制造唯一 key。每个 miss 占一个 blocking 线程，默认池 512；`tcp_connect_timeout_secs=10` 的超时只停止等待，不停止线程。512 个卡住的解析会让 spool fsync、config 读、ACME 文件读等 `spawn_blocking` 排队；数据面新连接解析也全部排队。
- 调用链与频率：VLESS TCP/UDP 目标为域名 → `resolve_targets` → cache miss → `lookup_host`；每次新连接最多 1 次。4096 连接上限内可同时产生 4096 个请求；实际阻塞线程上限 512。正常业务域名集中，缓存命中后无成本；风险只在 miss 风暴。
- 建议补丁（最小改动：信号量封顶 64 个并发阻塞解析；根治方案 hickory-resolver 已在旧计划 §6 暂缓）：
```diff
--- a/src/vless.rs
+++ b/src/vless.rs
@@ -15,7 +15,7 @@ use tokio::{
     io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, ReadBuf},
     net::{TcpStream, UdpSocket, lookup_host},
+    sync::Semaphore,
     time::{sleep, timeout, timeout_at},
 };
@@ -273,6 +273,10 @@ const DNS_CACHE_CAPACITY: usize = 4096;
 /// Default capacity of the process-local DNS cache.
 const DNS_NEGATIVE_TTL: Duration = Duration::from_secs(5);
+/// Bound the number of OS getaddrinfo threads a single node can create.
+/// 64 × ~20 ms ≈ 3.2k lookups/s, far above expected new-connection rates.
+static DNS_LOOKUPS: Semaphore = Semaphore::const_new(64);
@@ -452,7 +456,15 @@ async fn resolve_domain_cached<F, Fut, I>(
-    let addrs = match timeout_at(deadline, lookup()).await {
+    let addrs = match timeout_at(
+        deadline,
+        async {
+            let _permit = DNS_LOOKUPS
+                .acquire()
+                .await
+                .expect("DNS lookup semaphore is never closed");
+            lookup().await
+        },
+    )
+    .await
+    {
```
- 编译注意：`Semaphore::const_new` 为 const，可放 static；`acquire()` 返回 `Result<SemaphorePermit, AcquireError>`，`expect` 不会触发（无 close 调用）。**需实现阶段验证**：`lookup()` 是 `FnOnce() -> Fut`，move 进 async block 后类型仍满足；若借用检查报错，改为先 `acquire_owned` 再 `lookup()`。
- 量化收益：blocking 线程上限从 512 降到 64；最坏情况下其余 448 个线程仍可服务 spool/config。代价是冷域名解析并发降到 64（20 ms/次时约 3.2k/s），对 4096 连接上限不构成瓶颈。负面：若 64 个解析同时卡 10 s，排队请求会在 deadline 处失败（与现状一样返回错误，但不再拖垮全局池）。
- 信心：**高**（tokio 源码机制 + 代码路径确认）；收益量级中。
- 验证：在 Linux 构建机用 iptables DROP 出站 53 端口，脚本用有效用户并发请求 4096 个唯一域名，观察 `tokio` blocking 线程数（`/proc/<pid>/status` Threads）与 spool 写入延迟；补丁前后对比。

---

### AUD-004 [P2][内存] 连接容量估算低估实际占用：UDP 每会话 128 KiB、TLS/WS/加密泵未计入

- 位置：
  - `src/node.rs:606-625`（`estimate_connection_kib = relay_kib * 3 + 32`；注释明确“TLS 不计”）
  - `src/vless.rs:974`（`udp_up`：`vec![0u8; u16::MAX as usize]` = 64 KiB/会话）
  - `src/vless.rs:1039`（`udp_down`：`vec![0u8; 65537]` ≈ 64 KiB/会话）
  - `src/listener.rs:50,571-573`（WS 读写各 16 KiB；`frame_size=16 KiB`）
  - `crates/v2node-proto/src/encryption.rs:918-919,979-980`（加密泵 duplex 16 KiB + 2×BytesMut）
- 严重度：**P2**（容量规划误导；默认 4096 上限时实际 worst-case 约 0.9–1.0 GiB 而非日志中的 512 MiB）
- 类别：内存
- 根因：估算只覆盖 relay 双向 + 一个 duplex + 两个 WS 缓冲；遗漏 WS 出站 staging（16 KiB）、加密泵（约 48 KiB）、rustls 记录缓冲（约 32 KiB），UDP 会话还额外持有 128 KiB 且不使用 relay 池。`log_connection_capacity` 是运维唯一的容量提示，低估会导致小内存节点 OOM。
- 调用链与频率：每个 TCP/WS 连接常驻；每个 UDP VLESS 会话常驻 128 KiB 直到 idle 60 s/关闭。4096 × (224 KiB TCP 或 240 KiB UDP) ≈ 896–960 MiB。
- 建议补丁（仅修正估算，不改变行为）：
```diff
--- a/src/node.rs
+++ b/src/node.rs
@@ -604,8 +604,10 @@ fn estimate_connection_kib(runtime: &RuntimeConfig) -> usize {
     let relay_kib = runtime.relay_buffer_size / 1024;
-    // Two relay directions + one duplex + two WS-internal buffers (16 KiB).
-    relay_kib * 3 + 32
+    // relay×2 + duplex + WS r/w (32) + WS staging (16) + encryption pump (48)
+    // + rustls record buffers (~32). UDP sessions additionally hold 128 KiB
+    // and do not use the relay pool, so treat 224 KiB as the floor.
+    (relay_kib * 3 + 128).max(224)
 }
```
- 编译注意：无；`max` 对 usize。**需实现阶段验证**仅限文档口径（README/plan 中“~350 KiB/连接”需统一）。
- 量化收益：日志从 128 KiB/连接变为 224 KiB/连接，4096 上限提示从 512 MiB 修正为 896 MiB；避免按 1 GiB 内存部署 4096 上限导致 OOM。无运行时收益。
- 信心：**中高**（各缓冲大小有代码依据；TLS 内部缓冲未逐字段展开，保守取 32 KiB）。
- 验证：Linux 上用 `heaptrack`/`/proc/<pid>/smaps_rollup` 在 1000 个空闲 WS 连接下测 RSS 增量 ÷ 1000，校准常数；UDP 用 1000 个 `vless_probe --mode udp` 会话重复。

---

### AUD-005 [P2][内存/安全] 单条 WS 消息 1 MiB × max_connections 的未认证内存放大

- 位置：`src/config.rs:135`（`ws_max_message_bytes: 1048576`）；`src/listener.rs:527-533`（tungstenite `max_message_size`/`max_frame_size` 设为该值）；`src/listener.rs:589-624`（`Message::Binary(data)` 整条缓冲后才写入 duplex）
- 严重度：**P2**（需完成 WS Upgrade，未认证即可发送；4096×1 MiB=4 GiB 瞬时峰值）
- 类别：内存 / 输入边界
- 根因：tungstenite 的读路径按完整消息聚合，`Message::Binary` 在回调前已分配整条消息。服务端把 `max_message_size` 直接设为 1 MiB；VLESS 正常分片只有 8–32 KiB，1 MiB 是为兼容性留的余量。
- 调用链与频率：WS Upgrade 成功 → 发送 1 MiB Binary → 服务端分配 1 MiB → inbound 写入 duplex（32 KiB 背压）→ `serve` 只读 22 B 后鉴权失败 → 消息/缓冲随任务结束释放。攻击者需真实发送 1 MiB 数据（网络放大 1×），但同时 4096 条可造成 4 GiB 峰值。
- 建议补丁：**不建议本阶段改默认值**（会改变兼容边界，且 `WsMaxMessageBytes` 是公开配置）。替代方案：产品确认后把默认降到 262144，并在 `config.example.json`/README 标注；代码侧可加启动警告：
```diff
--- a/src/node.rs
+++ b/src/node.rs
@@ -612,6 +612,13 @@ fn log_connection_capacity(node_id: &i32, runtime: &RuntimeConfig) {
     let total_mib = runtime
         .max_connections
         .saturating_mul(per_conn_kib)
         .div_ceil(1024);
+    let message_mib = runtime
+        .max_connections
+        .saturating_mul(runtime.ws_max_message_bytes)
+        .div_ceil(1024 * 1024);
+    if message_mib > 1024 {
+        warn!(node_id, message_mib, "WS max-message × max-connections exceeds 1 GiB transient risk");
+    }
     info!(
```
- 量化收益：默认 256 KiB 时峰值从 4 GiB 降到 1 GiB；Xray/MClash 的 WS 分片通常 ≤64 KiB，兼容风险低但需客户端矩阵验证。**默认值变更需产品决策**。
- 信心：**高**（tungstenite 聚合语义与配置直接可见）；收益条件明确。
- 验证：Linux 上以 1000 条 WS 连接各发 1 MiB Binary，记录 RSS 峰值；再用 256 KiB 配置复测。客户端矩阵：Xray 26.11.9、MClash、Clash Verge。

---

### AUD-006 [P2][可观测性] `X-Forwarded-For` 告警按连接无限速，构成日志放大

- 位置：`src/listener.rs:716-736`（`apply_trusted_xff`：trusted 未命中或为空时每次连接 `warn!`）
- 严重度：**P2**（未认证连接即可触发；同步文件写 + 全局锁，日志风暴会拖慢所有 worker）
- 类别：可观测性 / 可用性
- 根因：accept 路径的错误日志用了 `LogLimiter`，但握手回调里的 XFF 告警没有。攻击者完成 WS Upgrade 时附带 `X-Forwarded-For`，在 `TrustedXForwardedFor` 为空或名称不匹配时每连接产生 1 条 warn；`logging.rs` 的 `LogWriter` 每次写持有全局 `parking_lot::Mutex` 并同步 `write(2)`。
- 调用链与频率：WS 握手回调（每连接 1 次）→ `apply_trusted_xff` → `warn!`。4096 连接/分钟即 4096 条；10k/s 握手即 10k 条/s，足以打满磁盘/CPU。
- 建议补丁：
```diff
--- a/src/listener.rs
+++ b/src/listener.rs
@@ -52,6 +52,7 @@ const WS_INTERNAL_BUFFER: usize = 16 * 1024;
 static ACCEPT_LOG: LogLimiter = LogLimiter::new(Duration::from_secs(5));
 static LIMIT_LOG: LogLimiter = LogLimiter::new(Duration::from_secs(5));
+static XFF_LOG: LogLimiter = LogLimiter::new(Duration::from_secs(5));
@@ -724,11 +725,13 @@ fn apply_trusted_xff(headers: &HeaderMap, trusted: &[String], peer_ip: IpAddr) ->
     if headers.contains_key("x-forwarded-for") {
         if trusted.is_empty() {
-            warn!(
-                "received X-Forwarded-For but trusted_x_forwarded_for is not configured; ignoring"
-            );
+            if let Some(suppressed) = XFF_LOG.allow() {
+                warn!(suppressed,
+                    "received X-Forwarded-For but trusted_x_forwarded_for is not configured; ignoring");
+            }
         } else {
-            warn!("ignored potentially forged X-Forwarded-For");
+            if let Some(suppressed) = XFF_LOG.allow() {
+                warn!(suppressed, "ignored potentially forged X-Forwarded-For");
+            }
         }
     }
```
- 编译注意：`LogLimiter` 已在 `use v2node_rust::backoff::{AcceptBackoff, LogLimiter};` 导入；static 需 `LogLimiter::new` 为 const（已是）。**需实现阶段验证**：两条告警共用同一窗口会合并计数，可接受。
- 量化收益：日志从“每连接 1 条”降到“每 5 s 1 条 + 抑制计数”，风暴下磁盘/锁开销近似归零；诊断信息仍保留。
- 信心：**高**。
- 验证：用 1000 个带 XFF 的 WS 握手，断言日志行数 ≤ 2；`strace -c -p <pid>` 观察 write 次数。

---

### AUD-007 [P2][IO/计费] spool 整快照在 reporter 锁内序列化；序列化失败后 dirty 丢失重试

- 位置：`src/node.rs:1131-1156`（`write_spool_if_dirty`）；`src/node.rs:1426-1428`（每批 outcome 后再次调用）
- 严重度：**P2**（稳态 8 批/分钟可接受；与 AUD-002 叠加时快照大小随积压线性增长，写入量近似二次）
- 类别：IO / 锁
- 根因：`serde_json::to_vec` 在持有 `tokio::Mutex<TrafficReporter>` 时执行，序列化对象是全部 `batches`；每轮最多 8 次状态变更 → 8 次全量序列化。`self.spool_dirty = false` 在序列化前设置，失败分支只 `warn`，不恢复 dirty，导致该状态变更直到下一次变更才重试。
- 调用链与频率：`deliver_traffic_until` 每批 `take_next_outgoing`/`apply_outcome` → `write_spool_if_dirty`；`report_loop` 每分钟一次，正常 8 批 × 500 用户 ≈ 0.2–0.4 MB JSON/分钟。异常积压 100 批时每次 2.5 MB × 8/分钟 ≈ 20 MB/分钟，且随积压继续增大。
- 建议补丁（先修正确性；序列化移出锁可作为后续）：
```diff
--- a/src/node.rs
+++ b/src/node.rs
@@ -1144,7 +1144,10 @@ impl TrafficReporter {
         };
         match serde_json::to_vec(&data) {
             Ok(bytes) => self.writer.submit(SpoolJob::Write { path, bytes }),
-            Err(error) => warn!(error = %error, "serialize traffic spool failed"),
+            Err(error) => {
+                self.spool_dirty = true;
+                warn!(error = %error, "serialize traffic spool failed");
+            }
         }
     }
```
- 编译注意：无。**需实现阶段验证**：加单测注入不可序列化状态较难（`SpoolBatch` 均可序列化），可只做代码审查。
- 量化收益：正确性优先（避免 spool 与内存不一致直到下次变更）；性能上无直接提升，配合 AUD-002 消除二次增长。
- 信心：**高**（dirty 语义直接可见）。
- 验证：静态审查 + `cargo test spool_*`；构造 `serde_json::to_vec` 失败需临时改造（不建议测试注入）。

---

### AUD-008 [P3][内存/CPU] WS 出站每 16 KiB 帧仍分配一次 `BytesMut`

- 位置：`src/listener.rs:634-638`（`split_to(read).freeze()` 后 `buffer.reserve(frame_size)`）
- 严重度：**P3**
- 类别：内存 / 分配器
- 根因：v0.2.4 用 `BytesMut::split_to().freeze()` 消除了每帧 16 KiB memcpy；但拆分后剩余 `BytesMut` 与冻结块共享同一分配，`reserve(frame_size)` 必然重新分配。即“零拷贝”换来“每帧一次 16 KiB 分配”。稳态分配次数：每 16 KiB 下游数据 1 次；100 MiB/s 单节点 ≈ 6400 次/s。
- 调用链与频率：`ws_to_io` outbound → `app_reader.read_buf`（≤16 KiB）→ `split_to().freeze()` → `reserve` → `send`。仅下行业务流量。
- 建议补丁：**无明确更优方案**。可选 A（保留零拷贝，依赖分配器）：引入 mimalloc 后复测；可选 B（复用缓冲 + copy）：
```diff
--- a/src/listener.rs
+++ b/src/listener.rs
@@ -631,9 +631,11 @@ fn ws_to_io<S>(
                             }
                             Ok(read) => {
-                                let chunk = buffer.split_to(read).freeze();
-                                buffer.reserve(frame_size);
-                                if ws_sink.send(Message::Binary(chunk)).await.is_err() {
+                                // B 方案：16 KiB 栈/池缓冲 + 一次 copy，换取零分配。
+                                // 需 L2 基准对比，默认不启用。
+                                let chunk = bytes::Bytes::copy_from_slice(&buffer[..read]);
+                                buffer.clear();
+                                if ws_sink.send(Message::Binary(chunk)).await.is_err() {
                                     break;
                                 }
```
- 编译注意：`Bytes::copy_from_slice` 需要 `bytes::Bytes`；当前 `use bytes::BytesMut;` 可改为 `use bytes::{Bytes, BytesMut};`。**需实现阶段验证 + 基准**。
- 量化收益：B 方案把 6400 次/s 的 16 KiB malloc 换成 100 MiB/s memcpy（约 0.02–0.05 核），在 glibc/musl 下可能净胜；在 mimalloc 下 A 方案可能更好。无通用结论，必须 L2/L3 基准（`bench_l2_pump`/`bench_l3_loopback`）。
- 信心：**中**（分配次数确定；净收益依赖分配器与硬件）。
- 验证：Linux 构建机 `perf stat -e kmem:kmalloc` 或 DHAT，对比 A/B 的 alloc 次数与 P99；按 `benchmark-spec.md` 同机交替 5 轮。

---

### AUD-009 [P3][内存/CPU] DNS 缓存命中仍分配 key String 并 clone Vec；miss 时二次 clone

- 位置：`src/vless.rs:338-353`（`get`），`438`（`(domain.to_owned(), port)`），`443`（`addrs.as_ref().clone()`），`484`（`Arc::new(public.clone())`）
- 严重度：**P3**（每次新建连接 1–2 次小分配；相对 TCP 建连可忽略）
- 类别：内存 / DNS
- 根因：缓存 key 为 `(String,u16)`，查询被迫构造 owned key；`DnsEntryValue::Resolved(Arc<Vec<_>>)` 已用 Arc，但命中返回 `Vec` 克隆，Arc 只用于缓存内部；miss 时 `public.clone()` 再复制一份进 Arc。
- 调用链与频率：每条 VLESS TCP/UDP 新连接一次 `resolve_targets`；缓存命中时 1 次 String + 1 次 Vec 分配，miss 时额外 DNS 成本掩盖。
- 建议补丁（返回 Arc，命中零拷贝；需改三处签名）：
```diff
--- a/src/vless.rs
+++ b/src/vless.rs
@@ -440,7 +440,7 @@ async fn resolve_domain_cached<F, Fut, I>(
-    if ttl.is_some()
-        && let Some(hit) = cache.get(&key, Instant::now())
-    {
-        return match hit {
-            DnsEntryValue::Resolved(addrs) if !addrs.is_empty() => Ok(addrs.as_ref().clone()),
+    if ttl.is_some()
+        && let Some(hit) = cache.get(&key, Instant::now())
+    {
+        return match hit {
+            DnsEntryValue::Resolved(addrs) if !addrs.is_empty() => return Ok(addrs),
@@ -480,7 +480,10 @@ async fn resolve_domain_cached<F, Fut, I>(
     if let Some(ttl) = ttl {
         let value = if public.is_empty() {
             DnsEntryValue::PrivateOnly
         } else {
-            DnsEntryValue::Resolved(Arc::new(public.clone()))
+            DnsEntryValue::Resolved(Arc::new(public.clone()))
         };
```
> 说明：上面对 `Resolved` 分支的 `return Ok(addrs)` 需要把 `resolve_domain_cached` 返回类型改为 `Result<Arc<Vec<SocketAddr>>>`，并让 `resolve_targets`/`connect_happy` 接受 `&[SocketAddr]`（`targets.as_slice()`）。其余错误分支用 `bail!` 不变。**需实现阶段验证**（生命周期简单，但跨 4 个函数签名）。
- 量化收益：缓存命中路径从 2 次分配降到 0 次；10k 新连接/s 时省约 20k 次小分配/s（约 0.1–0.3 核，视分配器）。不含 DNS 本身。
- 信心：**高**（机制确定）；收益量级小。
- 验证：`cargo bench` 增加 W11“DNS cache hit”或单测用计数分配器；`perf stat` 对比。

---

### AUD-010 [P3][CPU] WS 心跳每帧对 `Mutex<Instant>` 加锁；与 v0.2.4 的原子化方向不一致

- 位置：`src/listener.rs:576-582`（inbound 每消息 `lock()`），`615-648`（outbound 每帧 `lock()`），`660-662`（心跳读取）
- 严重度：**P3**（默认 `WsHeartbeatSecs=0`，心跳关闭；仅开启时每帧 1–2 次短锁）
- 类别：CPU / 锁
- 根因：WS 活动时间仍用共享 `parking_lot::Mutex<Instant>`；inbound/outbound 两个任务在不同 worker 上更新同一缓存行，造成 ping-pong。vless.rs 的 TCP/UDP idle 已改为 `AtomicU64` 毫秒。
- 调用链与频率：每条 WS Binary 消息 inbound 1 次；每帧 outbound 1 次；心跳开启时读取间隔 `ws_heartbeat_secs`。高吞吐 + 心跳开启时可达数万锁/秒/连接。
- 建议补丁（复用 `vless::Activity` 的模式，抽公共 `net::ActivityClock`）：
```diff
--- a/src/listener.rs
+++ b/src/listener.rs
@@ operator
-        let last_activity = Arc::new(Mutex::new(Instant::now()));
+        let last_activity = Arc::new(AtomicU64::new(unix_millis()));
...
-                    *inbound_activity.lock() = Instant::now();
+                    inbound_activity.store(unix_millis(), Ordering::Relaxed);
...
-                                *outbound_activity.lock() = Instant::now();
+                                outbound_activity.store(unix_millis(), Ordering::Relaxed);
...
-                        let idle = outbound_activity.lock().elapsed();
-                        if idle >= heartbeat.saturating_mul(3) {
+                        let idle_ms = unix_millis()
+                            .saturating_sub(outbound_activity.load(Ordering::Relaxed));
+                        if idle_ms >= heartbeat.as_millis() as u64 * 3 {
```
- 编译注意：`AtomicU64`/`Ordering` 已导入；需新增 `unix_millis()`（或复用 `state::Activity` 的 epoch）。`heartbeat` 为 `Duration`，`as_millis` 转换注意 u128→u64（可 `u64::try_from`）。**需实现阶段验证**。
- 量化收益：默认关闭时 0；开启心跳且 100 MiB/s 下游时，每 16 KiB 帧 1 次锁（6400/s）→ 原子 store（约 5–10 ns），省约 0.05–0.1 核。顺手修复 inbound/outbound 共享缓存行竞争。
- 信心：**高**（锁点明确）；收益小。
- 验证：`perf c2c` 在心跳=30 s、1000 连接的压测下观察 `last_activity` 行争用；补丁前后对比。

---

### AUD-011 [P3][CPU/硬件] `TrafficStorage.up/down` 同缓存行，上下行泵任务互相失效缓存

- 位置：`src/state.rs:78-90`（`up: AtomicU64, down: AtomicU64` 相邻）；`src/vless.rs:790-793`（up 泵写 `up`，down 泵写 `down`）
- 严重度：**P3**（每 32 KiB 一次原子加；高吞吐多核下有可测量争用）
- 类别：CPU / 内存布局（伪共享）
- 根因：同一个 `TrafficStorage` 被 up/down 两个任务共享；两个计数器位于同一 64 B 缓存行。即使逻辑上独立，写 `up` 会让另一核的 `down` 缓存行失效，产生跨核总线流量。同一用户的多个连接还会共享这两个计数器，放大争用。
- 调用链与频率：`relay_tcp` → `storage.up.fetch_add(read)`（up 泵，每读取块一次）；`storage.down.fetch_add(read)`（down 泵）。100 MiB/s 单连接、32 KiB 块 → 约 3200 次/秒/方向；4096 连接聚合可达数百万次/秒（受总带宽约束）。
- 建议补丁：
```diff
--- a/src/state.rs
+++ b/src/state.rs
@@ -75,10 +75,13 @@ impl UserStore {
 }
 
+#[repr(align(64))]
 pub struct TrafficStorage {
     pub up: AtomicU64,
+    _pad: [u8; 56],
     pub down: AtomicU64,
 }
 
 impl TrafficStorage {
     fn new() -> Self {
-        Self { up: AtomicU64::new(0), down: AtomicU64::new(0) }
+        Self { up: AtomicU64::new(0), _pad: [0; 56], down: AtomicU64::new(0) }
     }
 }
```
- 编译注意：`TrafficStorage` 仅在 `state.rs` 构造（已 grep 确认）；`#[repr(align(64))]` 使每个结构 128 B（up 行 + down 行）。**需实现阶段验证**：`-D warnings` 下 `_pad` 未读不报（字段有下划线前缀）。
- 量化收益：每用户多 56 B（5000 用户约 280 KiB，可忽略）；消除 up/down 行争用。按 `perf c2c` 经验，多核高吞吐下原子计数争用可占 1–5% CPU；具体收益需实测。低并发（1–2 vCPU）可能无可测差异。
- 信心：**中**（伪共享机制确定；收益依负载/核数）。
- 验证：Linux 32 vCPU 构建机，`perf c2c record` 观察 `TrafficStorage` 行的 HITM；L3 回环 16 并发 × 1 MiB 对比补丁前后 CPU%。

---

### AUD-012 [P3][CPU] 限速用户每个读取块获取 `RateBucket` 互斥锁

- 位置：`src/state.rs:147-190`（`Mutex<BucketState>` + 每秒最多 1 s sleep）；`src/vless.rs:787-789`（每个 read 后 `bucket.acquire(read)`）
- 严重度：**P3**（仅 `speed_limit > 0` 用户；锁持有时间极短）
- 类别：CPU / 锁
- 根因：令牌桶用 `parking_lot::Mutex`；同一用户的多个连接共享 bucket，跨 worker 争用。每秒每连接 32 KiB 块约 32 次锁，100 conns 同用户 ≈ 3200 锁/s，仍属低量级。
- 调用链与频率：仅限速用户；默认 `speed_limit=0` 直接返回 `None`。
- 建议补丁：**不建议现在改**。若压测显示热点，可换 GCRA/原子令牌（`AtomicU64` 纳秒时间戳 + CAS），但语义（突发容量 64 KiB）需保持。观察项。
- 量化收益：预期 <0.5% CPU；无证据不投入。
- 信心：**中**（机制确定；收益低）。
- 验证：`perf top` 在 1000 个限速用户压测下看 `parking_lot` 占比；若 <1% 则关闭该发现。

---

### AUD-013 [P3][CPU] relay 缓冲池是全局 `Mutex` + 按 size 线性扫描

- 位置：`src/buffers.rs:10-41`（`MAX_POOLED_BUFFERS=128`，`position(|b| b.len()==size)`）
- 严重度：**P3**（每 TCP 会话 4 次池操作；稳态低）
- 类别：CPU / 锁
- 根因：所有连接共享一个 `OnceLock<Mutex<Pool>>`；`acquire` 在池中线性查找精确 size。正常情况下池内同 size，`position` 第一次即命中；配置热更新后可能出现 2–3 种 size，扫描仍 ≤128。
- 调用链与频率：`relay_tcp` 每方向 acquire/drop 一次（2 连接方向 × 2 = 4 次/会话）；10k 新连接/s 时 40k 锁/s，跨 32 核竞争同一行。
- 建议补丁（按 size 分桶，O(1)）：
```diff
--- a/src/buffers.rs
+++ b/src/buffers.rs
@@ -10,13 +10,15 @@ const MAX_POOLED_BUFFERS: usize = 128;
 
 struct Pool {
-    buffers: Vec<Vec<u8>>,
+    buffers: std::collections::HashMap<usize, Vec<Vec<u8>>>,
 }
@@ -18,7 +20,7 @@ fn pool() -> &'static Mutex<Pool> {
     POOL.get_or_init(|| {
         Mutex::new(Pool {
-            buffers: Vec::new(),
+            buffers: std::collections::HashMap::new(),
         })
     })
 }
@@ -33,11 +35,9 @@ impl PooledBuffer {
         let size = size.max(1024);
         let mut guard = pool().lock();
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
@@
         if let Some(buffer) = self.buf.take() {
             let mut guard = pool().lock();
-            if guard.buffers.len() < MAX_POOLED_BUFFERS {
-                guard.buffers.push(buffer);
+            let bucket = guard.buffers.entry(buffer.len()).or_default();
+            if bucket.len() < MAX_POOLED_BUFFERS / 4 {
+                bucket.push(buffer);
             }
         }
```
- 编译注意：`MAX_POOLED_BUFFERS/4` 保持总上限近似（4 种 size）；若只允许一种 size，可直接用 `HashMap` 单桶。**需实现阶段验证**：`Vec::pop` 作为函数指针需要 `|v| v.pop()` 或 `and_then(|v| v.pop())`（当前写法 `and_then(Vec::pop)` 对 `&mut Vec` 可用）。
- 量化收益：锁外扫描从 O(128) 降到 O(1)；10k 连接/s 时省约 4×10k×~50 ns ≈ 2 ms/s，几乎不可测；主要收益是代码更可预测。若压测无热点，可保持现状。
- 信心：**中**。
- 验证：`perf top` 看 `buffers::pool`；10k 连接 churn 的 L2 基准。

---

### AUD-014 [P3][CPU] 上报循环每窗口扫描全部用户并逐用户 DashMap 查询

- 位置：`src/node.rs:1875-1886`（`state.users.all()` + 每用户 `counters.take` / `restore`）；`src/state.rs:70-75`（`all()` 分配 Vec）
- 严重度：**P3**（5000 用户 × 2 次 DashMap 查询/分钟；约 0.1 ms/分钟）
- 类别：CPU / 数据结构
- 根因：即使绝大多数用户本窗口无流量，也为每个用户做 `take`，再对零值 `restore`（`storage()` entry + Arc clone + 2 次 fetch_add）。`TrafficCounters::take_all` 已存在且只返回非零项，但需要 uid 映射与未知用户处理。
- 调用链与频率：`report_loop` 每 `push_interval`（默认 60 s）一次。
- 建议补丁：**观察项，不建议为省 0.1 ms/分钟改动计费路径**。若用户数升到 5 万，可改为 `take_all()` + `users.get(uuid)`，未知 uuid 直接丢弃（与 shutdown 语义一致），但需补测试覆盖“已删除用户残留计数”。
- 量化收益：可忽略；避免在计费关键路径引入新竞态。
- 信心：**高**（成本极低）。
- 验证：criterion/微基准 5000 用户空转；预期 <1 ms。

---

### AUD-015 [P3][协议] UDP 每包一次 `write_all + flush`，下行未批量

- 位置：`src/vless.rs:1065-1085`（每包 `write_all(&buffer[..2+read])` + `flush()`）；`src/vless.rs:988-989`（每包 debug 字段）
- 严重度：**P3**（UDP 业务量通常远低于 TCP；默认 `udp_idle_timeout=60 s`）
- 类别：协议 / 系统调用
- 根因：每个 UDP 包封装为 VLESS 长度前缀帧后立即 flush，保证低延迟；代价是每包 1–2 次 syscall（经 WS/TLS 层还会放大）。批量写会引入排队延迟，且需要改变 flush 语义。
- 调用链与频率：每个下行 UDP 包；DNS（1–2 包/查询）无感；QUIC/游戏类高包率场景可达 1k–10k pps。
- 建议补丁：**不改**。如确有 UDP 高吞吐需求，建议在 `udp_down` 内累积 ≤N 包或 ≤4 KiB 后一次 `write_all`，并保留 10 ms 上限；属产品/协议取舍，需与客户端矩阵验证。
- 量化收益：10k pps 时省约 10k syscall/s（约 5–15 ms/s CPU），延迟增加 ≤10 ms；仅在高包率场景显著。
- 信心：**中**。
- 验证：`vless_probe --mode udp` 以 5k pps 回环压测，`perf stat -e syscalls:sys_enter_write` 对比。

---

### AUD-016 [P3][协议/部署] 出站目标连接未启用 TCP keepalive

- 位置：`src/vless.rs:636-655`（`TcpStream::connect` 后只 `set_nodelay(true)`）；`src/net.rs:16-27`（keepalive 仅用于 accept 侧）
- 严重度：**P3**（长空闲目标连接可能被 NAT/防火墙静默丢弃，依赖上层超时）
- 类别：协议 / 部署
- 根因：`tcp_keepalive_secs` 语义只覆盖入站连接；出站目标没有 keepalive，也没有默认应用层心跳（`connection_idle_timeout_secs=0`）。移动网络/NAT 空闲 5–30 分钟会丢映射，表现为“连接在但无数据”。
- 调用链与频率：每条 TCP relay 的目标 socket；空闲长连接。
- 建议补丁（复用现有配置，默认 60 s；需产品确认是否把入站语义扩展到出站）：
```diff
--- a/src/vless.rs
+++ b/src/vless.rs
@@ -644,7 +644,13 @@ async fn open_target_connection(
     match connect_happy(&targets, deadline).await {
         Ok(stream) => {
             stream.set_nodelay(true).ok();
+            let keepalive = context.runtime.tcp_keepalive_secs;
+            if keepalive > 0
+                && let Err(error) = crate::net::apply_tcp_keepalive(
+                    &stream,
+                    Duration::from_secs(keepalive),
+                )
+            {
+                debug!(%error, "outbound tcp keepalive partially applied");
+            }
             Ok(stream)
         }
```
- 编译注意：`crate::net::apply_tcp_keepalive` 接受 `&tokio::net::TcpStream`；`debug` 已导入；`if let` chain 版本 Rust 2024 支持。**需实现变更评审**（改变线上 socket 行为，默认开启会新增探测流量）。
- 量化收益：死链在约 2 分钟内释放（60 s idle + 15 s×4），降低“假在线”连接；不提升吞吐。
- 信心：**高**（机制）；是否该默认启用属产品决策。
- 验证：目标端 `iptables DROP` 静默丢包，观察 relay 在 ≤2 min 内结束且 permit 释放；抓包确认 keepalive。

---

### 第 2 节小结（核心热路径）

- P1 三项全部落在“失败/规模/资源边界”，不是稳态每包成本；说明 v0.2.3/v0.2.4 的稳态优化方向正确，剩余高风险在**异常路径与容量上限**。
- 稳态每包成本已较低：TCP relay 每 32 KiB 一次 read+write+2 次原子；WS 每 16 KiB 一次分配+一次 send；加密每 8 KiB 一帧 AEAD。进一步优化必须先按 `benchmark-spec.md` 建立同机基线，避免无证据改动。
- 内存核算（AUD-004）与 WS 消息上限（AUD-005）应作为部署前置项，而不是代码“优化”。

## 5. 发现清单（第 3 节：协议 / 加密 / 能力层）

### 协议维度总评（先给结论，再列发现）

| 协议面 | 当前实现 | 性能/兼容判断 | 是否建议改线上协议 |
|---|---|---|---|
| VLESS 头 | 22 B 固定头单读 + 地址二次读（`vless.rs:214-246`） | 解析成本可忽略；无多余拷贝 | 否 |
| VLESS Encryption | ML-KEM768+X25519 1-RTT，服务端 6 次 `read_exact`、ring AEAD（`encryption.rs:449-673`） | 握手每连接 1 次；帧泵 8 KiB/帧；无协议缺陷 | 否（只改实现/基准） |
| WebSocket | tungstenite 0.30，16 KiB 读写缓冲，二进制帧透传，半关闭（`listener.rs:50,568-694`） | 每 16 KiB 一次分配；帧大小属实现细节，不改语义 | 否 |
| TLS | rustls 0.23 + aws-lc-rs，TLS1.2/1.3，ALPN 默认 http/1.1，ticket 可选（`tls.rs:242-306`） | AES-NI/AVX 已用；1.2 session-id 恢复语义偏差（AUD-018） | 否 |
| XHTTP stream-up | 网关清洗 XFF→Xray H2C→PROXY v2→Rust 桥（`xhttp_gateway.rs:100-253`、`bridge.rs:213-259`） | 每请求 1 次 `IpAddr::to_string`；长 GET 无超时（设计使然）；契约未变 | 否 |
| Xray gRPC 同步 | tonic 0.14 + 用户集合对账 + 32 并发（`xray_runtime.rs:104-260`） | 冷启动 3–6 RPC/用户；稳态 1 次列举/分钟 | 否 |
| 面板上报 | HTTP/1.1（reqwest 未启 http2）、gzip 响应、ETag/body hash、msgpack 用户表（`panel.rs:594-709`） | 控制面小流量；H1 keepalive 足够 | 否 |
| ACME | instant-acme 0.8 + HTTP-01/DNS-01（`acme.rs`） | 低频；同步 fs 读（AUD-024） | 否 |
| DNS | 进程内 TTL/LRU/负缓存 + Happy Eyeballs 300 ms（`vless.rs:273-604`） | 阻塞解析是主要风险（AUD-003） | 否 |
| UDP relay | 每包长度前缀 + 每包 flush（`vless.rs:961-1090`） | 每包 1–2 syscall；低包率无感（AUD-015） | 否 |

---

### AUD-017 [P2][CPU/构建] 两套 AEAD 后端并存（TLS=aws-lc-rs，VLESS Encryption=ring），未做同机对照

- 位置：
  - `Cargo.toml:62`（`rustls ... features = ["std","tls12","aws_lc_rs","logging"]`），`Cargo.toml:70`（tokio-rustls 同）
  - `crates/v2node-proto/Cargo.toml:16`（`ring = "0.17"`），`crates/v2node-proto/src/encryption.rs:231-260`（`AeadState` 用 `ring::aead::LessSafeKey`）
  - `Cargo.lock:2147-2155`（rcgen 同时依赖 `aws-lc-rs` 与 `ring`；`instant-acme` 也带 aws-lc-rs）
  - `crates/v2node-proto/src/encryption.rs:585-587`（服务端每连接 `EncapsulationKey::encapsulate()`，`ml-kem 0.3.4` 纯 Rust）
- 严重度：**P2**（加密数据面 CPU 路径未统一；生产若所有节点启用 Encryption，收益随吞吐线性）
- 类别：CPU / 加密后端 / 构建
- 根因：TLS 记录层由 rustls 走 aws-lc-rs（AES-NI/AVX 优化）；VLESS Encryption 帧层由 ring 走 AES-256-GCM/ChaCha20-Poly1305。ring 与 aws-lc-rs 同源但优化代际不同；两套都在二进制中（rcgen 还同时带两者，因此**不能通过迁移 proto 完全移除 ring**）。ML-KEM 使用纯 Rust crate，每连接一次 encapsulate；未纳入基准，无法判断是否值得换优化实现。
- 调用链与频率：每个启用 Encryption 的连接：握手一次 ML-KEM encapsulate + 每 8 KiB 帧一次 ring AEAD seal/open。100 MiB/s 单节点 ≈ 12.8k 帧/s（双向），即 12.8k 次 AEAD；aws-lc-rs 在同 CPU 上通常比 ring 快 10–30%（需实测确认，不可直接引用）。
- 建议补丁（先加基准，后决定是否切换；切换不改线协议）：
```diff
--- a/crates/v2node-proto/Cargo.toml
+++ b/crates/v2node-proto/Cargo.toml
@@
-ring = "0.17"
+aws-lc-rs = { version = "1.19", default-features = false, features = ["aws-lc-sys"] }
```
```diff
--- a/crates/v2node-proto/src/encryption.rs
+++ b/crates/v2node-proto/src/encryption.rs
@@ -1,4 +1,5 @@
 use aes::cipher::{KeyIvInit, StreamCipher};
+use aws_lc_rs::aead;
@@
-                let unbound = ring::aead::UnboundKey::new(&ring::aead::AES_256_GCM, &key)
+                let unbound = aead::UnboundKey::new(&aead::AES_256_GCM, &key)
                     .map_err(|_| anyhow!("AES-NI key init"))?;
-                AeadCipher::Aes(Box::new(ring::aead::LessSafeKey::new(unbound)))
+                AeadCipher::Aes(Box::new(aead::LessSafeKey::new(unbound)))
```
- 编译注意：`aws-lc-rs` 的 `aead` API 与 ring 高度相似，但 `Nonce`/`Aad` 类型路径不同，需要逐处替换（`seal_in_place_separate_tag`/`open_in_place` 名称一致）；`aws-lc-rs` feature 名称需按 1.19 实际 Cargo.toml 确认。**需实现阶段验证 + W4/W5 基准**。若切换后无 ≥5% P99 改善，不建议改（引入依赖变更风险）。
- 量化收益：假设 100 MiB/s 双向、AEAD 占 0.2–0.4 核，10–30% 差异约 0.02–0.12 核/节点；ML-KEM 每连接 30–100 µs，在 100 新连接/s 时 3–10 ms/s（0.3–1% 单核）。对 32 vCPU 节点不构成瓶颈，对小节点/高新建连率有意义。
- 信心：**中**（后端差异机制确定；具体百分比必须实测）。
- 验证：在 `benches/proto_bench.rs` 增加 aws-lc-rs 版 W4/W5（需 dev-dependency）与 ML-KEM encapsulate/decapsulate workload；Linux 构建机同机 5 轮交替；按 `benchmark-spec.md` 报 P50/P99。生产开关不做灰度，先确认再改。

---

### AUD-018 [P2][配置/协议] `TlsSessionResumption=false` 只关闭 TLS1.3 ticket，TLS1.2 session-id 恢复仍开启

- 位置：`src/tls.rs:100-113`（`session_storage: ServerSessionMemoryCache::new(256)` 无条件创建）；`src/tls.rs:266-282`（仅 `ticketer` 受 `runtime.tls_session_resumption` 控制）；`config.example.json:46`（默认 false）
- 严重度：**P2**（配置语义与文档决策不一致；TLS1.2 客户端实际可恢复，CPU 反而更低，但“关闭”承诺不成立）
- 类别：配置 / 协议 / 安全语义
- 根因：rustls 0.23 的 `ServerConfig::session_storage` 默认即存 256 条（本机 rustls-0.23.46 源码 `server/server_conn.rs:257` 文档确认；`NoServerSessionStorage` 才表示禁用）。项目把 `session_storage` 固定为 256，无论开关；`tls_session_resumption` 只决定 TLS1.3 ticketer。
- 调用链与频率：每个 TLS 连接握手；TLS1.2 客户端带 session id 时 rustls 会命中 256 条缓存，跳过完整握手。生产当前 `cert_mode=none`（多数节点），TLS 由 Cloudflare 终止时该路径不经过本服务；直连 TLS 节点会受影响。
- 建议补丁（二选一，需产品确认）：
  - 方案 A（让开关名副其实，TLS1.2 恢复也关闭）：
```diff
--- a/src/tls.rs
+++ b/src/tls.rs
@@ -265,7 +265,11 @@ impl TlsManager {
         // Reuse the per-node session store across rebuilds.
         config.session_storage = self.session_storage.clone();
         if runtime.tls_session_resumption {
+            // keep the 256-entry store for TLS1.2 + ticket for TLS1.3
             let mut cached = self.ticketer.lock();
@@
             config.ticketer = cached
                 .clone()
                 .ok_or_else(|| anyhow!("TLS session ticketer is unavailable"))?;
+        } else {
+            // Match the documented default: no resumption at all.
+            config.session_storage = Arc::new(rustls::server::NoServerSessionStorage {});
         }
```
  - 方案 B（保留 1.2 恢复，修正文档/配置注释）：在 `Runtime.TlsSessionResumption` 的 README/config 注释写明“仅控制 TLS1.3 ticket；TLS1.2 session-id 始终开启”，并把默认决策从“关闭恢复”改为“TLS1.2 开启、TLS1.3 ticket 关闭”。
- 编译注意：`rustls::server::NoServerSessionStorage` 在 rustls 0.23.46 中由 `server::handy` 重导出（`src/lib.rs:643`），路径可用；`Arc` 已导入。**需实现阶段验证**：`ServerConfig::session_storage` 类型为 `Arc<dyn StoresServerSessions>`，赋 `Arc<NoServerSessionStorage>` 可自动 unsize。
- 量化收益：方案 A 对 TLS1.2 客户端每连接多 1 次完整握手（约 1 RTT + CPU），属性能回退；方案 B 无性能变化。**这不是性能优化项，是语义修正项**；建议优先方案 B（更符合“恢复能省 CPU”的目标），除非安全评审要求关闭。
- 信心：**高**（rustls 默认值已在本机源码核对）。
- 验证：`openssl s_client -tls1_2 -reconnect` 观察 `Reused`；开关 false 时若仍 `Reused`，即复现。方案 A 后应为 `New`。

---

### AUD-019 [P3][CPU/系统调用] 加密泵 `flush_limit` 恰好容不下一帧 8 KiB 的第二帧，16 KiB 数据写两次

- 位置：`crates/v2node-proto/src/encryption.rs:988-999`（`flush_limit = capacity.max(1024)` = 16384；`frame_tmp` 池容量为 `capacity+64` = 16448；单帧 5+8192+16 = 8213；两帧 16426）
- 严重度：**P3**（每 16 KiB 下游数据多 1 次 `write_all`；100 MiB/s 时约 6400→3200 次/s）
- 类别：CPU / 系统调用 / 协议实现
- 根因：`app_tmp` 一次最多读 16 KiB，`chunks(8192)` 产生两个 8 KiB 帧；第二条帧加入时 `16384` 阈值已超（16426 > 16384），于是先 flush 第一帧、再写第二帧。池本身已按 16448 预留，差 64 字节即可合并。
- 调用链与频率：`app_to_net`（服务端下行/客户端上行）每 16 KiB 明文一次；Encryption 启用时全部数据面。
- 建议补丁：
```diff
--- a/crates/v2node-proto/src/encryption.rs
+++ b/crates/v2node-proto/src/encryption.rs
@@ -986,7 +986,9 @@ fn run_pump<R, W>(
                 };
                 frame_tmp.clear();
-                let flush_limit = capacity.max(1024);
+                // capacity = 16 KiB plaintext; two 8 KiB frames need
+                // 2*(5+8192+16) = 16426 <= capacity + 64.
+                let flush_limit = capacity.max(1024) + 64;
                 let mut failed = false;
```
- 编译注意：无；`pool_take(capacity+64)` 已保证容量。**需实现阶段验证**：若 `capacity` 来自测试 1024，flush_limit 变 1088，单帧 8213 直接 flush，行为不变（只是阈值大于单帧）。
- 量化收益：下行/上行各减少约 50% 的 `write_all` 调用；100 MiB/s 时省约 3200 次/s（每次 ~1–3 µs，约 3–10 ms/s CPU）。对延迟无影响（同一次 read 内已可合并）。线上协议字节流不变（只是 TCP 分段变化）。
- 信心：**高**（算术与代码路径直接）。
- 验证：单测用 `duplex` 包装 `AsyncWrite` 计数 `poll_write` 次数，发送 16 KiB，断言补丁前 2 次、补丁后 1 次；L2 pump 基准对比 syscalls。

---

### AUD-020 [P3][CPU] VLESS Encryption 服务端握手 6 次 `read_exact` + 每连接多次 Vec 分配

- 位置：`crates/v2node-proto/src/encryption.rs:534-645`（16/32/18/1216/18/padding 六次读取）；`599-610`（`pfs_key.clone()`、`united_key`、`server_pfs_public`、`server_hello` 等 Vec）；`645`（`vec![0u8; padding_length]`，长度由对端控制 ≤65535）
- 严重度：**P3**（每连接一次；相对 TLS/WS 握手成本很小）
- 类别：CPU / 内存 / 协议实现
- 根因：握手按字段逐次 `read_exact`；在 WS 层，一次 Binary 消息已把整个 client hello 放进 duplex，后续读取可立即完成，不产生额外 syscall，但每字段一次 `poll`/`await` 和若干小 Vec 分配仍存在。服务端 `padding_length` 未按自身配置上限校验，最大可分配 64 KiB（受连接上限约束）。
- 调用链与频率：每个启用 Encryption 的新连接一次；10–100 连接/s 量级。
- 建议补丁（合并固定长度读取，并把 padding 限幅到配置上界）：
```diff
--- a/crates/v2node-proto/src/encryption.rs
+++ b/crates/v2node-proto/src/encryption.rs
@@ -531,15 +531,13 @@ impl EncryptionServer {
-        let mut iv = [0u8; 16];
-        stream.read_exact(&mut iv).await...;
-        let mut client_public = [0u8; 32];
-        stream.read_exact(&mut client_public).await...;
-        let mut encrypted_length = [0u8; 18];
-        stream.read_exact(&mut encrypted_length).await...;
-        let mut encrypted_pfs = vec![0u8; 1216];
-        stream.read_exact(&mut encrypted_pfs).await...;
+        // client hello fixed prefix: iv(16) + pub(32) + len(18) + pfs(1216)
+        let mut prefix = [0u8; 16 + 32 + 18 + 1216];
+        stream.read_exact(&mut prefix).await.context("read VLESS encryption hello")?;
+        let mut iv = [0u8; 16];
+        iv.copy_from_slice(&prefix[..16]);
+        let mut client_public = [0u8; 32];
+        client_public.copy_from_slice(&prefix[16..48]);
+        let mut encrypted_length = [0u8; 18];
+        encrypted_length.copy_from_slice(&prefix[48..66]);
+        let encrypted_pfs = &prefix[66..];
@@
-        let mut encrypted_padding = vec![0u8; padding_length];
+        // Padding is server-config bounded in normal operation; reject absurd
+        // lengths early instead of allocating up to 64 KiB per attempt.
+        let max_padding = 8 * 1024;
+        if padding_length > max_padding { bail!("VLESS encryption padding too large"); }
+        let mut encrypted_padding = vec![0u8; padding_length];
```
- 编译注意：`encrypted_pfs` 从 `Vec<u8>` 变为 `&[u8]`，下游 `nfs_aead.open(&encrypted_pfs,...)` 仍可用；`read_exact` 的 `prefix` 长度 1282，栈上可接受。**需实现阶段验证**：服务端真实客户端 hello 是否严格按该顺序连续发送（代码/Fixture 已如此；Xray 客户端也如此）；若担心分段，`read_exact` 本身会等满，无协议风险。
- 量化收益：每连接少 4 次 `poll_read` 与 3 个小 Vec 分配，约 2–5 µs；10–100 连接/s 时 0.02–0.5 ms/s，几乎不可测。主要价值是防止异常 padding 的 64 KiB 分配。
- 信心：**高**（协议顺序确定）；收益小。
- 验证：现有 `server_client_handshake_*` 测试 + 与 Xray 26.11.9 互通；加恶意 65535 padding 用例断言拒绝。

---

### AUD-021 [P3][协议/运维] XHTTP 网关每请求一次 `IpAddr` 字符串分配；长 GET 无超时；无优雅停机

- 位置：`src/bin/xhttp_gateway.rs:239`（`client_ip.to_string()` + `HeaderValue::from_str`）；`184-221`（`BoxBody` 每请求 / 上游请求构造）；`217-220`（上游请求无响应超时）；`108-131`（accept loop 无取消/信号处理）
- 严重度：**P3**（每 XHTTP 请求一次小分配；`stream-up` 的 GET 故意长活，不能加统一超时；网关由 systemd 管理，SIGTERM 直接杀进程）
- 类别：协议 / 运维
- 根因：`HeaderValue` 没有 `From<IpAddr>`，`to_string` 是标准做法；`BoxBody` 是 hyper 泛型擦除的常规写法（旧评审 P3-4 已排除）；上游 Xray 是 loopback，超时风险低；网关没有监听 SIGTERM，无法排空 H2 连接。
- 调用链与频率：每个 XHTTP POST/GET；MClash 95 MiB 上传约 95 个 1 MiB POST + 1 个长 GET，约 96 次分配/95 MiB，可忽略。
- 建议补丁：**不优化分配**（收益低于 H2 转发成本）。仅建议运维层为网关配置 `TimeoutStopSec` 并接受连接被切断；若要代码级优雅停机，可加 CancellationToken + `hyper::server::graceful`，但会引入每连接状态跟踪，收益低。**无代码补丁**。
- 量化收益：无；避免噪声改动。
- 信心：**高**（旧评审已判定；本次复核无回退）。
- 验证：`perf top` 在 10k 请求/s 下看 `to_string`；预期 <0.1%。

---

### AUD-022 [P3][可观测性/基准] 基准覆盖缺口：无 W7/W8、无 ML-KEM/WS 帧/网关/DNS 缓存；ring 组把 `clone()` 计入计时

- 位置：`benches/proto_bench.rs:1-334`（W1–W6 + ring/ChaCha 对照）；`benches/proto_bench.rs:185-202`（ring W4/W5 在 `b.iter` 内 `f.plaintext.clone()`/`ciphertext.clone()`）；规范 `docs/benchmark-spec.md` §1（W7/W8 已定义）
- 严重度：**P3**（不影响运行时代码；影响本报告后续优化的可验证性）
- 类别：可观测性 / 基准方法
- 根因：W7（VLESS 头解析）与 W8（规则匹配）在 `vless.rs`/预留 routes 中未抽到 proto，无法在 proto bench 直接调用；ML-KEM 握手、WS 帧封装、网关头处理、DNS 缓存命中均无 workload。ring 组在计时循环内 clone，测到的是 “alloc+copy+AEAD”，与 RustCrypto 组口径不一致。
- 调用链与频率：仅基准运行时。
- 建议补丁（先修口径，再补 workload）：
```diff
--- a/benches/proto_bench.rs
+++ b/benches/proto_bench.rs
@@ -185,10 +185,14 @@ fn bench_l1(c: &mut Criterion) {
-    c.bench_function("W4-NI AES-256-GCM seal 8192B (ring)", |b| {
-        b.iter(|| {
-            let mut buf = f.plaintext.clone();
-            ring_key.seal_in_place_append_tag(...).expect(...);
-            black_box(buf)
-        })
-    });
+    c.bench_function("W4-NI AES-256-GCM seal 8192B (ring)", |b| {
+        b.iter_batched(
+            || f.plaintext.clone(),
+            |mut buf| {
+                ring_key.seal_in_place_append_tag(...).expect(...);
+                black_box(buf)
+            },
+            criterion::BatchSize::SmallInput,
+        )
+    });
```
- 编译注意：`iter_batched` 的闭包参数/返回类型需与 ring 调用匹配；**需实现阶段验证**。新增 W7/W8 需要先把纯解析/规则匹配抽到 `v2node-proto`（旧计划 C2），属结构性改动，不建议在本阶段做。
- 量化收益：无运行时收益；避免下一阶段用错口径（例如把 ring 的 clone 当成 AEAD 差异）。
- 信心：**高**（代码直接）。
- 验证：`cargo bench --bench proto_bench` 前后对比；criterion 报告不进入硬阈值（CI 已非阻断）。

---

### AUD-023 [P3][CPU/锁] Capability 校验在启用时每握手二次获取 nonce 锁

- 位置：`src/capability.rs:533-551`（`validate` → `validate_inner` 内 `self.nonce.lock().consume(...)`，返回后再次 `self.nonce.lock()` 读 entries/capacity）；默认 `mode=Off` 时第 538 行提前返回，无成本
- 严重度：**P3**（仅启用能力令牌的节点；默认 off）
- 类别：CPU / 锁
- 根因：指标更新需要 nonce 表长度，但 `consume` 已在锁内；第二次加锁只为读两个 usize。启用时每握手多一次全局锁；若令牌模式上线且握手 1k/s，约 1k 次额外锁/s。
- 调用链与频率：WS 握手回调（`listener.rs:440-500`）→ `validate`；仅 `Optional/Required` 模式。
- 建议补丁（让 `consume` 顺带更新原子计数，或让 `validate_inner` 返回 usage）：
```diff
--- a/src/capability.rs
+++ b/src/capability.rs
@@ -545,10 +545,8 @@ impl CapabilityValidator {
         let result = self.validate_inner(values, request, now, max_token_bytes);
         self.metrics
             .record(token_present, result, started.elapsed());
-        let nonce = self.nonce.lock();
-        self.metrics
-            .set_nonce_usage(nonce.entries.len(), nonce.capacity);
+        // consume() 已在同一把锁内更新原子计数；此处不再二次加锁。
+        self.metrics.set_nonce_usage_from_atomics();
         result
```
- 编译注意：需要把 `nonce.entries.len()/capacity` 在 `NonceStore::consume` 内写入 `CapabilityMetrics`（当前 `validate` 无法访问 consume 内部）；最简单是 `validate_inner` 返回 `Option<(usize,usize)>` 或把 metrics 引用传入。**需实现阶段验证**，属重构；不改也可接受。
- 量化收益：启用时每握手省 1 次 parking_lot 锁（约 20–40 ns），1k 握手/s 约 0.02–0.04 ms/s；可忽略。
- 信心：**高**；收益极低。
- 验证：`perf top` 在 capability=Required 的 1k 握手/s 下观察。

---

### AUD-024 [P3][IO] TLS 证书每分钟同步 `fs::read` + X.509 解析，运行在 async worker

- 位置：`src/tls.rs:290-307`（`reload_if_changed`：每次读证书+私钥并 SHA-256，无 mtime/size 快速路径）；`src/node.rs:2028-2060`（`cert_loop` 每 `cert_reload_interval_secs` 默认 60 s 调用，随后 `certificate_days_left` 再读解析一次）；`src/acme.rs:521-546,548-558`（同步 `fs::read`）
- 严重度：**P3**（文件几 KB；60 s 一次，单节点 CPU <0.01%；但属 async 中阻塞 IO 的纪律问题）
- 类别：IO / 可观测性
- 根因：`reload_if_changed` 是同步函数，先无条件 `fs::read` 两份文件再 hash；`cert_loop` 在 tokio 任务里直接调用。证书到期检查同样阻塞读 + x509-parser 解析。多节点（4 个）时每分钟 4×2 次小读，不构成瓶颈。
- 调用链与频率：每节点每 60 s 两次（reload + expiry check）；配置热更新时额外一次。
- 建议补丁（用已有 `config.rs` 的 fingerprint 思路，或至少 `spawn_blocking`）：
```diff
--- a/src/node.rs
+++ b/src/node.rs
@@ -2040,9 +2040,13 @@ async fn cert_loop(
-        match tls.reload_if_changed() {
-            Ok(true) => info!("TLS certificate reloaded"),
-            Ok(false) => {}
-            Err(error) => warn!(error = %error, "TLS certificate reload failed"),
-        }
+        let tls_for_reload = tls.clone();
+        match tokio::task::spawn_blocking(move || tls_for_reload.reload_if_changed()).await {
+            Ok(Ok(true)) => info!("TLS certificate reloaded"),
+            Ok(Ok(false)) => {}
+            Ok(Err(error)) => warn!(error = %error, "TLS certificate reload failed"),
+            Err(error) => warn!(error = %error, "TLS cert reload task failed"),
+        }
```
- 编译注意：`TlsManager` 已 `Clone`（`tls.rs:33-34` 含 Arc 字段？`TlsManager::clone` 派生需确认；`listener` 中 `tls.acceptor()` 使用共享 Arc；若未 derive Clone，可用 `TlsManager` 的 `Arc` 字段包装或把 `reload_if_changed` 改为 async + `tokio::fs`）。**需实现阶段验证**。若不想改签名，最少加 mtime/size 预检，避免每分钟全读。
- 量化收益：CPU 可忽略；避免最坏情况下文件系统卡顿（NFS/网络盘证书路径）阻塞一个 worker 线程。属健壮性。
- 信心：**高**（调用链）；收益低。
- 验证：`strace -c -p <pid>` 观察 60 s 内 `read` 次数；改为 spawn_blocking 后 worker 不被阻塞（`tokio-console`）。

---

### 第 3 节小结

- 协议线格式（VLESS/XHTTP/WS/TLS）**未发现必须变更项**；所有建议均不改变线上字节语义。唯一语义偏差是 TLS1.2 恢复（AUD-018），属配置口径而非线协议。
- 加密层真正的收益点在“同一后端 + 更好基准”，而不是重写协议；AUD-017 必须先有同机 W4/W5 aws-lc-rs 数据才可决策。
- 能力令牌默认关闭，性能风险可忽略；开启后二次锁也只是 P3。

## 6. 发现清单（第 4 节：控制面与外围 / 构建）

### 控制面总评

| 面 | 频率 | 结论 |
|---|---|---|
| 面板 config/user/alive 轮询 | 默认 60 s/节点 | ETag + body hash 双层去重成立；HTTP/1.1 keepalive 足够；无每次轮询的全量重建（除节点配置真实变化） |
| 流量上报 | 60 s/节点 | 单发送者锁 + 无锁网络阶段 + 幂等 batch id 成立；规模上限见 AUD-002 |
| Xray 用户同步 | 60 s/节点 + 变更时 | 集合对账、代际、32 并发成立；冷启动 3–6 RPC/用户 |
| ACME/证书 | 60 s（重载）/86400 s（续期） | 低频同步 fs；AUD-024 |
| 配置 watcher | 2 s（mtime+size 快速跳过） | SHA-256 兜底，正确；全量 AppConfig 变更才重建 |
| 日志 | 每事件 | 同步 File + 全局锁；AUD-025 |

---

### AUD-025 [P2][可观测性/CPU] 日志 sink 为同步 `File` + 全局 `parking_lot::Mutex`，无背压/异步写

- 位置：`src/logging.rs:12-33`（`Arc<Mutex<LogSink>>`），`36-46`（`OpenOptions` 直接打开文件），`48-64`（每次 `write` 加锁并直接 `file.write`）；`src/main.rs:45` 初始化
- 严重度：**P2**（正常 info 量级低；一旦 `Log.Level=debug`、XFF/错误风暴或 tracing 字段量大，会在 worker 线程同步 `write(2)` 并串行化所有日志）
- 类别：可观测性 / 可用性
- 根因：tracing-subscriber 的 fmt layer 默认同步写；`LogWriter` 用全局锁保护文件，多个 worker 同时记录会争用；没有缓冲或异步队列。v0.2.4 的决策是“先只做限速、异步写暂不开启”（旧计划 §5 决策 3），但限速只覆盖 accept/limit/XFF（XFF 见 AUD-006），其余 warn/error 未覆盖。
- 调用链与频率：每个 `tracing` 事件 → fmt 格式化 → `LogWriter::write` → 全局锁 + `File::write`（一次 syscall）。正常约数条/分钟；debug 级别下 UDP 每包 2 条（`vless.rs:989,1060`）、TCP 连接尝试（`vless.rs:592`）会放大到数千条/s。
- 建议补丁（最小：文件加 `BufWriter`，保持同步语义，减少 syscall；不引入新依赖）：
```diff
--- a/src/logging.rs
+++ b/src/logging.rs
@@ -16,7 +16,7 @@ pub struct LogWriter {
 
 enum LogSink {
     Stdout,
-    File(File),
+    File(std::io::BufWriter<File>),
 }
@@ -40,7 +40,9 @@ fn open_sink(output: &str) -> Result<LogSink> {
         .append(true)
         .open(output)
         .with_context(|| format!("open log file {output}"))?;
-    Ok(LogSink::File(file))
+    // 8 KiB 缓冲把“每事件一次 write(2)”降到批量写；reload/drop 时由
+    // BufWriter 的 Drop 尽力 flush。
+    Ok(LogSink::File(std::io::BufWriter::new(file)))
 }
```
- 编译注意：`OpenOptions` 仍返回 `File`；`BufWriter<File>` 实现 `Write`，match 分支无需改。**需实现阶段验证**：`LogWriter::flush` 仍调用 `BufWriter::flush`；进程退出前 tracing 可能不 flush，`BufWriter` Drop 会 flush（错误忽略），可接受。若要真正非阻塞，需新增 `tracing-appender`（旧计划已暂缓，需用户确认）。
- 量化收益：日志写 syscall 次数从每事件 1 次降到每 8 KiB 1 次；正常量级无可测；debug/风暴下可把全局锁占用降一个量级。**不得**在生产开 debug（UDP 每包日志会主导 CPU，属配置错误而非代码缺陷）。
- 信心：**高**（机制）；收益条件明确。
- 验证：`strace -c -p <pid>` 对比 1k 条日志的 `write` 次数；压测时开/关 debug 观察 P99。

---

### AUD-026 [P3][HTTP/配置] 面板客户端未启 HTTP/2；重试 429/5xx 前不消费响应体

- 位置：`Cargo.toml:60`（`reqwest ... default-features=false, features=["json","rustls","gzip","query"]`；`http2` 不在列表）；`src/panel.rs:631-668`（`send_with_retry` 在 `retryable && attempt < retry_count` 时直接丢弃 `response`，未 `bytes()`）
- 严重度：**P3**（面板调用 4–6 次/分钟；H1 keepalive 足够；仅在 429/5xx 重试时损失连接复用）
- 类别：HTTP / 配置
- 根因：reqwest 0.13 的 `http2` 是默认 feature，`default-features=false` 后必须显式开启；项目未开启，因此面板请求固定 HTTP/1.1（[reqwest 0.13.5 Cargo.toml 确认](https://github.com/seanmonstar/reqwest)）。重试分支不读 body，hyper 无法复用该连接，下次新建 TCP+TLS。
- 调用链与频率：`get_node_config`/`get_user_list`/`get_alive_list` 每 60 s；`report_alive` 每 60 s；`report_traffic` 每批。429/5xx 时每批多一次握手。
- 建议补丁（先修连接复用；是否启 H2 需面板侧确认）：
```diff
--- a/src/panel.rs
+++ b/src/panel.rs
@@ -637,6 +637,12 @@ impl PanelClient {
                     let retryable = response.status().is_server_error()
                         || response.status() == StatusCode::TOO_MANY_REQUESTS;
                     if retryable && attempt < self.retry_count {
+                        // 先取状态码再消费错误体：bytes(self) 会移动 response。
+                        // 429/5xx body 通常很小，不构成内存风险。
+                        let status = response.status();
+                        let _ = response.bytes().await;
+                        last_error = Some(anyhow!("panel returned {status}"));
-                        last_error = Some(anyhow!("panel returned {}", response.status()));
                     } else {
                         return Ok(response);
```
- 编译注意：`response.bytes(self)` 消耗 response；`last_error` 只保存状态码，无借用冲突。**需实现阶段验证**：若错误体极大（异常面板），`bytes()` 会缓冲；可改 `while let Some(chunk)=response.chunk().await` 限量读取。H2 开启补丁：`features=[..., "http2"]`，但不改变面板 API；需在 Cloudflare/源站验证 H2 兼容后再默认。
- 量化收益：429/5xx 重试时省一次 TCP+TLS 握手（约 1–2 RTT），对 4 节点、每分钟最多 8 批的场景可忽略；主要改善异常时的连接池卫生。
- 信心：**高**（feature 列表与代码直接）。
- 验证：mock 面板返回 500，计数 `TcpStream::connect`/TLS 握手次数；补丁后第二次重试应复用连接（Linux `ss -ti` 观察）。

---

### AUD-027 [P3][CPU/控制面] Xray 冷启动 3–6 RPC/用户、每次对账 3 组 email HashSet；gRPC 未显式 keepalive

- 位置：`src/xray_runtime.rs:104-260`（每轮 `previous` clone + `expected/actual/wanted` 三组 `HashSet<String>`，含全量 `inbound_users()`）；`src/xray_api.rs:71-84`（Endpoint 仅 `.timeout(5s)`，无 keepalive）；`src/xray_sync.rs:88-205`（每用户 add-out/route/user 3 RPC；普通路径含 remove-before-add 最多 6 RPC）
- 严重度：**P3**（5000 用户冷启动测试 <5 s；稳态每分钟 1 次列举 + 5000 次比较）
- 类别：CPU / 控制面
- 根因：集合对账为保证正确性，每轮把 5000 个 `user:<id>` 格式化成 String 并建 HashSet；冷启动每个用户 3 次 RPC（重启快速路径）或 6 次（普通路径）。gRPC channel 没有 keepalive，Xray 重启/网络闪断时依赖下次 RPC 报错重连。
- 调用链与频率：`poll_loop` 每 60 s：`get_user_list` 304 → `xray.reconcile()` → `reconcile_sidecar`；用户集变更时全量对账。冷启动一次 15k–30k RPC。
- 建议补丁（仅 gRPC keepalive；集合优化收益低，不建议改）：
```diff
--- a/src/xray_api.rs
+++ b/src/xray_api.rs
@@ -73,6 +73,10 @@ impl XrayGrpcApi {
         let channel = Endpoint::from_shared(config.endpoint.clone())
             .with_context(|| format!("invalid xray api endpoint {}", config.endpoint))?
             .timeout(config.timeout)
+            // Loopback sidecar: detect a dead Xray process without waiting for
+            // the next poll's RPC to time out.
+            .http2_keep_alive_interval(Duration::from_secs(30))
+            .keep_alive_while_idle(true)
             .connect()
             .await
             .context("connect xray api")?;
```
- 编译注意：tonic 0.14 `Endpoint` 是否有 `http2_keep_alive_interval`/`keep_alive_while_idle` 需按版本确认（0.14 应有；若没有则用 `tcp_keepalive(Some(60s))`）。**需实现阶段验证**。
- 量化收益：无吞吐收益；死 sidecar 检测从最长 5 s RPC 超时降到 30 s 心跳（反而更慢？keepalive 用于保持连接，不是检测）。若目标是把“Xray 重启 → 下一轮自动重建”从 60 s 缩到更快，应缩短 poll interval，而非 keepalive。**结论：建议保持现状**；此条仅记录，不建议实施。
- 信心：**中**（收益不明确，倾向关闭）。
- 验证：杀掉 Xray 进程，观察下一轮 `sync_users` 报错与重建时间；确认是否满足运维预期（当前最多 60 s + 5 s）。

---

### AUD-028 [P3][配置/健壮性] 配置校验缺少若干上界，误配可直接 OOM

- 位置：`src/config.rs:221-232`（`listen_backlog` 有 128..=65535；`relay_buffer_size >= 1024`、`ws_max_header_bytes >= 1024`、`ws_max_message_bytes >= 1024` **均无上界**；`max_connections` 无上界；`config.example.json` 值正常）
- 严重度：**P3**（需运维误配或恶意配置写入；不是远程攻击面）
- 类别：配置 / 内存
- 根因：校验只设下限；`relay_buffer_size = 1 GiB` 或 `ws_max_message_bytes = 1 GiB` 会让每连接/每消息内存爆炸；`max_connections` 过大同样。配置热更新在校验通过后会应用。
- 调用链与频率：启动加载 / 2 s watcher 检测到变更时。
- 建议补丁：
```diff
--- a/src/config.rs
+++ b/src/config.rs
@@ -224,10 +224,18 @@ impl AppConfig {
         if rt.relay_buffer_size < 1024 {
             bail!("Runtime.RelayBufferSize must be >= 1024");
         }
+        if rt.relay_buffer_size > 1024 * 1024 {
+            bail!("Runtime.RelayBufferSize must be <= 1 MiB");
+        }
         if rt.ws_max_header_bytes < 1024 {
             bail!("Runtime.WsMaxHeaderBytes must be >= 1024");
         }
+        if rt.ws_max_header_bytes > 64 * 1024 {
+            bail!("Runtime.WsMaxHeaderBytes must be <= 64 KiB");
+        }
         if rt.ws_max_message_bytes < 1024 {
             bail!("Runtime.WsMaxMessageBytes must be >= 1024");
         }
+        if rt.ws_max_message_bytes > 16 * 1024 * 1024 {
+            bail!("Runtime.WsMaxMessageBytes must be <= 16 MiB");
+        }
+        if rt.max_connections > 1_000_000 {
+            bail!("Runtime.MaxConnections is unreasonably large");
+        }
```
- 编译注意：无。**需实现阶段验证**：现有 e2e 配置均低于上界；`MaxConnections=0`（unlimited）仍允许。
- 量化收益：防止误配导致的 OOM/连接风暴；无运行时性能变化。
- 信心：**高**。
- 验证：`cargo test config` + 手工用超界 JSON 启动，断言拒绝并保留旧配置。

---

### AUD-029 [P3][启动/运维] 多节点启动串行；任一节点失败会回滚已启动节点

- 位置：`src/node.rs:2106-2134`（`for node in &config.nodes { NodeRuntime::start(...).await }`）；`src/node.rs:166-207`（每节点 3 次面板请求 + TLS/ACME + listener bind）
- 严重度：**P3**（启动延迟随节点数线性；4 节点 × 3 请求 × RTT，面板慢时可达数十秒；不影响稳态）
- 类别：启动 / 控制面
- 根因：顺序启动便于失败回滚（已启动节点 `stop()`），但浪费可并行的面板 RTT。每节点使用独立端口/状态，唯一共享是 `ConnectionLimiter`/`AcmeManager`（线程安全）。
- 调用链与频率：进程启动 / 配置中节点集变化时（`NodeManager::start` 重建）。
- 建议补丁：**不建议本阶段改**。若改，需先给 `NodeRuntime` 实现 `Drop` 或显式清理路径，否则 `try_join_all` 失败时已启动的 listener 会泄漏。记录为运维观察项：面板不可用时启动最长约 `N × 3 × (request_timeout × (retry+1))`。
- 量化收益：4 节点、RTT 100 ms 时省约 1 s 启动；无稳态收益。
- 信心：**高**。
- 验证：mock 面板延迟 500 ms，测 4 节点启动耗时。

---

### AUD-030 [P3][构建/依赖] 构建配置总体合理；候选实验项（fat LTO / target-cpu / panic=abort / feature 清理）需基准后决定

- 位置：`Cargo.toml:97-100`（`lto="thin"`, `codegen-units=1`, `strip=true`）；`Cargo.toml:71`（`tokio-tungstenite` 启用 `rustls-tls-native-roots`）；`build.rs:1-26`；`.github/workflows/rust.yml` 无 release 构建
- 严重度：**P3**（当前配置已是高质量基线；候选改动收益小且有风险）
- 类别：构建 / 依赖
- 根因与判断：
  1. `thin` LTO + CGU=1 已接近 fat LTO 的效果；fat LTO 可能再省 1–3% 运行时间，但构建时间显著增加，需 A/B。
  2. `target-cpu` 未设置（README 构建命令无 RUSTFLAGS）。aws-lc-rs/ring 走运行时 CPU 检测，不受影响；纯 Rust 的 ML-KEM、自研 BLAKE3、RustCrypto `aes` 可能受益于 `x86-64-v2/v3`。生产四节点 CPU 型号未在审计中确认，**不得默认开启**；需先 `lscpu` 核对全 fleet 支持 v3。
  3. `panic="abort"` **不建议**：tokio 任务 panic 会被 JoinHandle 捕获，abort 会让单任务 panic 直接杀进程，降低可用性；当前“生产 panic 0”不能覆盖依赖 panic。
  4. `tokio-tungstenite` 的 `rustls-tls-native-roots` 被 `src/bin/vless_probe.rs` 使用（客户端探针），发布包包含探针，故不能简单移除；若未来分离探针，可把 feature 移到独立 crate。
  5. `tonic` 默认 feature 可能编译未使用的 server/axum 代码（`build_server(false)` 只影响生成代码），对二进制大小有少量影响；不影响运行时。
- 建议补丁：无（实验项）。若做 target-cpu，构建命令改为：
```bash
RUSTFLAGS="-C target-cpu=x86-64-v3" cargo build --release --target x86_64-unknown-linux-musl
```
并保留非 v3 回退制品；先在 staging 跑 L3 回环与 e2e。
- 量化收益：fat LTO/target-cpu 合计可能 1–5%（纯 Rust 加密/解析路径），需按 `benchmark-spec.md` 同机验证；否则不引入。
- 信心：**中**（方向正确，幅度未知）。
- 验证：Linux 构建机同机 5 轮 `bench_l3_loopback` + `bench_l2_pump`，对比二进制大小、P50/P99、RSS。

---

### 第 4 节小结

- 控制面没有发现新的 P1；旧优化（ETag/body hash、单发送者、幂等、集合对账、spool 单飞）均成立。
- 真正需要排期的是 AUD-002（规模）与 AUD-003（DNS 资源边界），其余控制面项为低频或可选。
- 构建配置保持现状即可；任何 target-cpu/allocator 改动必须先有 Linux 同机基线。

## 7. 汇总（第 5 节）

> 报告结构映射（按重派要求的分节落盘顺序）：§1 执行摘要占位 + §2 覆盖矩阵 + §3 既有修复复核；§4–§6 为发现清单（核心/协议/控制面）；§7 为最终汇总（执行摘要、按严重度总表、已排除项、部署/硬件、实测断言）。原任务要求的“发现清单按严重度”在 §7.2 给出全量索引，细节在 §4–§6。

### 7.1 执行摘要（定稿）

- **发现总数：30**（P0 0 / P1 3 / P2 7 / P3 20）。
- **P0 = 0**：未发现“无条件导致线上故障、连接中断或可直接利用的安全漏洞”。最接近的是 P1 的资源边界问题，需要恶意/异常负载触发。
- **P1 = 3**：
  1. **AUD-001** 认证失败连接仍执行 10 s 排空，未认证连接占用上限被放大到 21–25 s；
  2. **AUD-002** 每轮最多 8 个上报批次，>4000 活跃用户/窗口时 `NotSent` 积压无界（计费延迟 + spool/内存增长）；
  3. **AUD-003** DNS 用不可取消的阻塞 `lookup_host`，唯一域名风暴可耗尽 512 个 blocking 线程。
- **P2 = 7**：内存核算低估（AUD-004）、WS 1 MiB 消息上限放大（AUD-005）、XFF 日志放大（AUD-006）、spool 整快照序列化/dirty 丢失（AUD-007）、加密后端未统一（AUD-017）、TLS1.2 恢复语义偏差（AUD-018）、同步日志 sink（AUD-025）。
- **P3 = 20**：每帧分配、DNS 缓存小分配、WS 心跳锁、伪共享、RateBucket 锁、缓冲池锁、上报全用户扫描、UDP 每包 flush、出站 keepalive、加密泵 flush 阈值、加密握手读取、网关门控、基准口径、能力令牌二次锁、证书同步 IO、面板 H1/重试体、Xray 冷启动/keepalive、配置上界、启动串行、构建实验项。
- **前 10 项（按影响/可操作性排序）**：

| 排名 | ID | 级别 | 摘要 | 预估收益/风险 | 建议窗口 |
|---:|---|---|---|---|---|
| 1 | AUD-002 | P1 | 上报批次数上限导致积压 | 消除 >4000 用户时的无界积压与二次 spool I/O；改动 ~10 行 | 下一个补丁版（低风险） |
| 2 | AUD-001 | P1 | 失败握手仍排空 10 s | 失败连接占用降 1.5–2×；改动 ~10 行 | 下一个补丁版（需 e2e） |
| 3 | AUD-003 | P1 | DNS 阻塞线程可耗尽 | 保底 64 并发解析，保护 spool/config；改动 ~15 行 | 下一个补丁版（需压测） |
| 4 | AUD-004 | P2 | 容量估算低估 75% | 运维按真实 224 KiB/连接规划；仅日志/文档 | 随下一次发布 |
| 5 | AUD-005 | P2 | 1 MiB WS 消息 × 4096 | 峰值 4 GiB → 1 GiB（若默认降到 256 KiB） | 需产品/客户端矩阵 |
| 6 | AUD-006 | P2 | XFF 日志无速率限制 | 日志风暴近零化；改动 ~8 行 | 下一个补丁版 |
| 7 | AUD-007 | P2 | spool 全量序列化/失败不重试 | 正确性修复 + 积压时 I/O 降一个量级 | 随 AUD-002 |
| 8 | AUD-017 | P2 | TLS/ VLESS 两套 AEAD 后端 | 可能省 0.02–0.12 核/节点；需基准 | 需新 bench 后决策 |
| 9 | AUD-018 | P2 | TLS1.2 恢复未被开关关闭 | 语义修正；无性能收益 | 配置文档/安全评审 |
| 10 | AUD-025 | P2 | 同步日志 + 全局锁 | 日志风暴下 worker 不被串行化 | 可选（需依赖决策） |

- **与既有结论的关系**：v0.2.3/v0.2.4 的 10 项热路径优化**主目标成立**；但 **AUD-001（WS 半关闭）与 AUD-002（每轮 8 批上限）是 v0.2.4 改造引入的 P1 失败路径/规模边界副作用**，不存在“无回退”。AUD-003 为原有 DNS 阻塞解析的资源边界。
- **复核状态（2026-12-06）**：复核报告结论为 22 条确认、8 条部分确认、0 条误报；本次仅修订交叉引用、行号、自检计数与“无回退”表述，**未改动任何发现的严重度、根因、补丁内容，也未新增/删除发现**。复核建议的个别降级（如 AUD-004/007）保留在原级别，以复核报告 §2.2 为准。
- **线上协议兼容**：本报告所有建议均**不改变** VLESS/XHTTP/WS/TLS 线格式；AUD-016（出站 keepalive）、AUD-019（TCP 分段合并）、AUD-018（TLS 恢复）只改变实现/配置行为，需按发布流程验证。

### 7.2 全量发现索引（按严重度）

| ID | 级别 | 类别 | 位置（关键行） | 结论 | 补丁状态 |
|---|---|---|---|---|---|
| AUD-001 | P1 | 并发/可用性 | `listener.rs:304-333`、`vless.rs:86-115` | 失败握手仍排空 10 s，连接上限被放大 | 可编译候选，需 e2e |
| AUD-002 | P1 | IO/计费 | `node.rs:662,1376,1000-1024,1058-1072,1875-1895` | 8 批/轮上限导致 NotSent 无界积压 | 可编译候选，需 5000 用户测试 |
| AUD-003 | P1 | 并发/DNS | `vless.rs:416,424-492,452` | 阻塞解析不可取消，可耗尽 blocking 池 | 可编译候选，需压测 |
| AUD-004 | P2 | 内存 | `node.rs:606-625`、`vless.rs:974,1039` | 估算 128 KiB，实际约 224 KiB+；UDP 另加 128 KiB | 仅估算修正 |
| AUD-005 | P2 | 内存/安全 | `config.rs:135`、`listener.rs:527-533,589-624` | 1 MiB 消息 × 4096 = 4 GiB 瞬时峰值 | 需产品决策（默认值） |
| AUD-006 | P2 | 可观测性 | `listener.rs:716-736` | XFF 告警每连接 1 条，可日志放大 | 可编译候选 |
| AUD-007 | P2 | IO/计费 | `node.rs:1131-1156,1426-1428` | 全量快照在锁内；序列化失败 dirty 丢失 | 可编译候选 |
| AUD-017 | P2 | CPU/加密 | `Cargo.toml:62,70`、`proto/Cargo.toml:16`、`encryption.rs:231-260` | ring/aws-lc-rs 双后端，ML-KEM 纯 Rust | 需新 bench 后决策 |
| AUD-018 | P2 | 配置/协议 | `tls.rs:100-113,266-282` | TLS1.2 session-id 恢复始终开启 | 二选一语义修正 |
| AUD-025 | P2 | 可观测性 | `logging.rs:12-64` | 同步 File + 全局锁，无背压 | 可编译候选（BufWriter） |
| AUD-008 | P3 | 内存/CPU | `listener.rs:634-638` | 每 16 KiB 一次 BytesMut 分配 | 需 A/B 基准 |
| AUD-009 | P3 | 内存/DNS | `vless.rs:338-353,438-486` | 命中仍分配 key/clone Vec | 多函数签名改动 |
| AUD-010 | P3 | CPU/锁 | `listener.rs:576-582,615-648,660-662` | WS 心跳每帧 Mutex | 可编译候选（原子化） |
| AUD-011 | P3 | CPU/硬件 | `state.rs:78-90`、`vless.rs:790-793` | up/down 同缓存行伪共享 | 可编译候选（align+pad） |
| AUD-012 | P3 | CPU/锁 | `state.rs:147-190` | 限速用户每块 Mutex | 观察项，不投入 |
| AUD-013 | P3 | CPU/锁 | `buffers.rs:10-41` | 全局池 + 线性 size 扫描 | 可选分桶 |
| AUD-014 | P3 | CPU/数据 | `node.rs:1875-1886` | 每窗口扫描全部用户 | 观察项 |
| AUD-015 | P3 | 协议 | `vless.rs:1065-1085` | UDP 每包 write+flush | 不改（产品取舍） |
| AUD-016 | P3 | 协议/部署 | `vless.rs:636-655` | 出站无 keepalive | 可编译候选，需评审 |
| AUD-019 | P3 | CPU/syscall | `encryption.rs:988-999` | flush 阈值差 64 B，16 KiB 写两次 | 可编译候选，低风险 |
| AUD-020 | P3 | CPU/协议 | `encryption.rs:534-645` | 握手 6 次读 + 多次 Vec；padding 未限幅 | 需互通验证 |
| AUD-021 | P3 | 协议/运维 | `xhttp_gateway.rs:108-131,184-221,239` | 每请求小分配；长 GET 无超时；无优雅停机 | 不优化分配 |
| AUD-022 | P3 | 基准 | `benches/proto_bench.rs:1-334,185-202` | ring 组 clone 计入计时；缺 W7/W8/ML-KEM | 可编译候选 |
| AUD-023 | P3 | CPU/锁 | `capability.rs:533-551` | 启用时每握手二次 nonce 锁 | 需小重构 |
| AUD-024 | P3 | IO | `tls.rs:290-307`、`node.rs:2028-2060`、`acme.rs:521-546,548-558` | 60 s 同步证书读+解析 | 可编译候选 |
| AUD-026 | P3 | HTTP | `Cargo.toml:60`、`panel.rs:631-668` | 面板 H1；重试不消费 body | 可编译候选 |
| AUD-027 | P3 | 控制面 | `xray_runtime.rs:104-260`、`xray_api.rs:71-84`、`xray_sync.rs:88-205` | 冷启动 3–6 RPC/用户；无 keepalive | 建议保持现状 |
| AUD-028 | P3 | 配置 | `config.rs:221-232` | 缺 RelayBuffer/WS 消息/MaxConnections 上界 | 可编译候选 |
| AUD-029 | P3 | 启动 | `node.rs:2106-2134` | 多节点串行启动 | 不建议本阶段改 |
| AUD-030 | P3 | 构建 | `Cargo.toml:97-100`、`build.rs` | 构建基线合理；fat LTO/target-cpu 需 A/B | 实验项 |

**补丁状态图例**：“可编译候选”指本报告已给 diff 且语法上自洽，但仍需实现阶段 `fmt/clippy/test` 与 Linux e2e；“需产品决策/基准”指不得直接改；“观察项”指无证据不改。

### 7.3 已排除的疑似项（避免下阶段重复误报）

| 疑似项 | 位置 | 排除理由 |
|---|---|---|
| 每包 `debug!`（UDP up/down、connect attempt、VLESS accepted） | `vless.rs:592,908,944,989,1060` | tracing 宏在 subscriber 过滤前只做 enabled 检查；默认 `info` 下不求值字段、不格式化。仅当运维显式 `Log.Level=debug` 时成本显著，属配置问题，不列为 P0/P1。 |
| `format!`/`Context` 分配 | `listener.rs:89-160`、`vless.rs:463`、`panel.rs:619-628` | 启动/错误/每请求 URL 构造；频率 ≤1/请求或仅失败路径，非每包。 |
| `Box::pin` per address（Happy Eyeballs） | `vless.rs:593-596` | 每次新连接每地址 1 次，最多 2–4 次；相对 TCP connect（ms 级）可忽略。 |
| `vec![0u8; 65535]` UDP 缓冲 | `vless.rs:974,1039` | 每 UDP **会话** 一次，不是每包（代码注释与循环已核对）；已归入 AUD-004 内存核算，不重复计为分配热点。 |
| 每连接 `tokio::spawn`（WS pump/加密泵/UDP watchdog） | `listener.rs:572`、`encryption.rs:920`、`vless.rs:936` | 每会话 1–2 个，受 `MaxConnections`/`TaskTracker` 约束；watchdog 结束时 abort 并观察 token，不是“每包 spawn”。 |
| spool 每次 submit 一个 `tokio::spawn` | `node.rs:857-868` | 单飞 `scheduled` 原子保证同一时刻最多 1 个写任务；提交频率 ≤8/分钟（正常）。 |
| `xhttp_gateway` 的 `BoxBody` | `xhttp_gateway.rs:34-35,214,225` | 旧评审 P3-4 已判定：动态分发成本低于 TLS/H2 转发；不重复计。 |
| prost 编码/解码分配 | `xray_api.rs` 全量用户同步 | 控制面冷启动 5000 用户测试 <5 s；不在数据面。 |
| `serde_json` 重复序列化 | `node.rs` spool、`panel.rs` 上报 | 低频；仅在 AUD-002 积压时放大，已合并到 AUD-007。 |
| `DashMap` 全量遍历 | `state.rs:134-144`（take_all）、`state.rs:70-75`（all） | 停机/每分钟一次；4096 条目量级，非热路径。 |
| `#[allow(dead_code)]` | `xray_sync.rs:8`、`xray_api.rs:7` | 旧计划 C2 分阶段代码；不是死代码导致的热点。 |
| `build.rs` protoc 每次全量编译 | `build.rs:1-26` | `rerun-if-changed=proto/xray`；仅 proto 变更时重建，非每次 build。 |
| 无界 channel | 全仓 grep 无 `unbounded` 实际用法（仅注释） | 不存在无界 mpsc/oneshot。 |
| `std::thread::sleep` | `backoff.rs:119,123` | 仅单元测试。 |
| 日志字段“总是求值” | `tracing` 全仓 | 宏在 disabled 时不求值字段；已按门控排除。 |
| `cfg!(debug_assertions)`/const bool 门控 | 全仓 grep 无相关生产分支 | 不存在“仅 debug 生效”的热路径差异。 |

### 7.4 部署侧与硬件建议（与代码缺陷严格分栏）

> 下列为**部署/运维可改**，不混入 §4–§6 的代码缺陷计数。所有数值需在目标节点实测确认，不盲套。

**A. 内存分配器（重点评估）**
- 生产制品是 `x86_64-unknown-linux-musl` static-pie（README 构建说明）。musl malloc 在多线程高 churn 场景通常弱于 glibc/jemalloc/mimalloc；本项目每连接/每帧有较多小分配（TLS/WS/加密/缓冲池）。
- 判断：**值得做 A/B，但不默认引入**。方法：同一 Linux 构建机，mimalloc 作为 `#[global_allocator]`（需新增依赖，属代码变更）对比：空载 RSS、1000 连接 churn、4096 空闲连接、100 MiB/s 单流、16 并发 L3；按 `benchmark-spec.md` 报 P50/P99/RSS。若 RSS 空载上升 >2 MiB 或 P99 无改善，则拒绝。
- 备选：改用 `x86_64-unknown-linux-gnu` + glibc（若 fleet 兼容）以减少 musl 分配器风险；但这改变制品形态，需单独评审。
- **不要**仅凭“Rust 服务常用 mimalloc”就引入。

**B. CPU / 加密**
- 确认 fleet 均支持 `aes`、`avx2`（`lscpu`/`/proc/cpuinfo`）；aws-lc-rs 有运行时检测，不支持时回退，但性能会下降。
- `target-cpu=x86-64-v3` 仅在全 fleet 支持时用于构建；先跑 L1/L2/L3 同机 A/B，收益 <2% 不建议。
- CPU governor 设为 `performance`（若节点是独占 VM/物理机）；C-state 深睡对 P99 的影响需实测，不盲目关闭。
- 大页/NUMA/CPU 亲和性：当前分配块 ≤64 KiB、无大页需求；单进程少 socket，NUMA/亲和性收益预期低于运维复杂度，**不建议**。

**C. 内核 / 网络**
- `net.core.somaxconn` ≥ `ListenBacklog`（默认 4096；很多发行版默认 4096/128，需核对），否则 `listen(4096)` 被截断。
- `fs.file-max` / systemd `LimitNOFILE` ≥ `MaxConnections` + 面板/Xray/ACME fd 余量（建议 ≥65536）。
- `net.ipv4.ip_local_port_range` 覆盖出站目标连接 + TIME_WAIT；`net.ipv4.tcp_tw_reuse=1`（仅出站）；高连接 churn 节点观察 `ss -s`。
- WAN 节点启用 BBR + fq（若内核支持）；`tcp_rmem/wmem` 保持 autotuning，除非有明确证据。
- `net.ipv4.tcp_keepalive_time` 与代码默认 60 s 的关系：代码已在 socket 上显式设置，系统值不影响已设置 socket；保留默认即可。
- NIC RPS/XPS/RSS 与 IRQ 亲和性：多队列 VM 可受益；需在维护窗口验证，不作为默认建议。
- 防火墙/边缘：对未认证连接做 per-IP 速率限制（缓解 AUD-001/005）；Cloudflare 侧保持 XHTTP 长 GET 的 idle timeout 认知（约 125 s）。

**D. 进程 / 运维**
- systemd `TimeoutStopSec` 必须大于 `DrainTimeoutSecs + ~2 s`（旧文档已述）；否则 SIGKILL 会跳过 counters 冲洗。
- spool 路径放本地 SSD，避免 NFS/CIFS（`fsync` 语义与延迟）；监控 spool 文件大小与磁盘余量（AUD-002 积压时）。
- 日志：优先 journald 并设 `SystemMaxUse`；若用文件，logrotate 需在 rename 后触发进程重载（当前 `Log.Output` 重载可重新打开）。
- NTP/chrony 必须正常：能力令牌 `clock_skew_sec=120`、面板时间、ACME 都依赖时钟。
- 生产当前仍为 v0.2.0：本报告所有 v0.2.4 结论**不能**用于描述线上；部署前需按 `docs/test-report-final.md` 的 e2e 清单复跑。

### 7.5 未决问题与需实测断言清单（交给测试/验收阶段）

**未决问题（需用户/产品决策）**
1. 生产四节点单节点“每推送窗口活跃用户数”是否 >4000？若远低于，AUD-002 可降为 P2 观察；若接近/超过，应作为下一个补丁版的 P1。
2. `WsMaxMessageBytes=1 MiB` 是否是客户端矩阵的硬需求？能否默认降到 256 KiB（AUD-005）？
3. `TlsSessionResumption=false` 的预期语义：只关 TLS1.3 ticket，还是也关 TLS1.2 session-id（AUD-018）？
4. 是否接受 mimalloc/jemalloc 作为代码依赖（AUD-7.4A）？这需要新增 crate 并改变制品，不仅是部署项。
5. 出站目标是否应默认 keepalive（AUD-016）？会新增探测流量并改变长连接行为。
6. XHTTP 网关的 systemd 停机策略（是否需要在 SIGTERM 时排空 H2）？

**需实测断言（每条对应一个发现/复核项）**
- T1（AUD-001）：完成 WS Upgrade 后发非法 VLESS 头，服务端应在 <1 s 关闭；`ConnectionLimiter.active()` 在 1 s 内回落；`ss` 无残留 ESTABLISHED。
- T2（AUD-002）：5000 用户 × 1 分钟流量，mock 面板记录请求数 = 10（而非 8），第二轮后 `batches.is_empty()`；spool 文件不增长。
- T3（AUD-003）：出站 53 端口 DROP，4096 个唯一域名并发解析；`/proc/<pid>/status Threads` 不超过 blocking 上限预期（补丁后 ≤ 基线 + 64 工作线程）；spool 写入延迟不因 DNS 卡住而 >1 s。
- T4（AUD-004）：1000 个空闲 WS 连接 RSS 增量 ÷1000 在 200–260 KiB；1000 个 UDP 会话增量 ÷1000 在 220–280 KiB；与日志估算误差 <15%。
- T5（AUD-005）：1000 条 WS 连接各发 1 MiB Binary，RSS 峰值 <1.2 GiB（256 KiB 配置）或记录 4 GiB 风险（1 MiB 配置）。
- T6（AUD-006）：1000 个带 XFF 的握手，日志行数 ≤2/5 s；`strace -c` write 次数不随连接数线性增长。
- T7（AUD-007/002）：mock 面板 429 持续 10 分钟，spool 文件大小稳定（不发散）；重启后 `Sending` 不残留。
- T8（AUD-017）：新增 aws-lc-rs W4/W5 与 ML-KEM workload，Linux 同机 5 轮交替；只有 P99 改善 ≥5% 才建议切换。
- T9（AUD-018）：`openssl s_client -tls1_2 -reconnect` 在开关 false 时当前显示 `Reused`；补丁后应变 `New`（或文档改为“1.2 始终开启”）。
- T10（AUD-019）：用计数 `AsyncWrite` 测 16 KiB 加密输出，补丁前 2 次 `poll_write`、补丁后 1 次；WAN 吞吐不变。
- T11（AUD-025）：`strace -c` 1k 条日志 write 次数从 ~1000 降到 ~1–2；debug 风暴下 P99 不劣化。
- T12（AUD-030）：Linux 构建机 fat LTO vs thin、target-cpu generic vs v3，同机 5 轮；记录二进制大小、P50/P99、RSS；无 ≥2% 改善不采纳。
- T13（回归门禁）：任何补丁后 `cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace` 全绿；本机 Windows 结果不作为验收（`benchmark-spec.md` §8），以 Linux 构建机为准。
- T14（既有修复复核）：v0.2.3/v0.2.4 的 10 项优化逐项复跑现有 e2e（`e2e_resilience.sh`、`e2e_report.sh`、`e2e_config.sh`、`interop_xray.sh`），确认主目标成立；并专门验证 AUD-001/002 两个 v0.2.4 副作用不复现（失败握手快速释放、5000 用户单轮排空）。本次只读审计未执行这些脚本。

### 7.6 覆盖矩阵补完与自检

- [x] `src/` 24 个 `.rs` 全部列入 §2.1 并给出状态；其中 **13 个重点审、9 个已审、2 个参考**（重点：node、vless、listener、capability、panel、xray_runtime、tls、state、config、bridge、main、buffers、xhttp_gateway；已审：acme、xray_sync、xray_api、limits、logging、backoff、net、public_ip、lib；参考：gen_x25519、vless_probe）。
- [x] `crates/v2node-proto` 2 个源文件 + Cargo.toml 全部列入。
- [x] `benches/proto_bench.rs`、`build.rs`、根 `Cargo.toml`、`clippy.toml`、`config.example.json` 全部列入。
- [x] `config.rs`/`main.rs`/`logging.rs` 运行时组装与默认值已审（§2/§4/§6）。
- [x] 排除范围：`target/`、生成 proto 代码本身、`tests/`/`script/` 逐行、`docs/` 内容本身；`get-packet.html` 未触碰。
- [x] 未修改生产代码：`git status` 预期只有未跟踪的 `get-packet.html` 与本报告文件；未 commit/push。
- [x] 只读验证：`cargo clippy --workspace --all-targets --offline -- -D warnings` 退出码 0；`cargo tree -e normal -i ring/aws-lc-rs` 确认双后端；rustls 0.23.46 本机源码确认 `session_storage` 默认语义。
- [x] 每条发现均含 ID/位置/严重度/类别/根因/调用链/补丁或“无补丁理由”/量化/信心/验证。

**报告完成度：5/5 节全部落盘。** 本阶段未实施任何优化；下一步（若用户授权）建议按“T13 门禁 + T1/T2/T3 先做”的顺序进入实现阶段。

---

*报告结束。生成方式：逐行阅读 19k 行 Rust + 只读 clippy + 依赖树核对；所有行号基于 HEAD `69f1a4e`。*
