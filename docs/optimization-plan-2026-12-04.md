# v2node-rust 五轮审查 19 项问题核实与修复方案

- 日期：2026-12-04
- 基线：`c5925a4`（`Cargo.toml version = "0.2.3-rc1"`）
- 状态（2026-12-04 更新）：本方案已实施并发布 `v0.2.4`；stock `e2e_resilience.sh` 实测 `dns=pass`（540ms），Windows 207/0/1、Linux 209/0/1；生产尚未部署。
- 范围：只读核实 + 联网调研 + 方案设计；本文不包含任何代码修改、提交、推送或发布动作
- 约束：不改动已发布的 `v0.2.3` tag/Release；不新增必需环境变量/隐藏开关；不破坏面板 API、VLESS/XHTTP 协议与现有 0.2.0 配置

## §0 结论摘要

### §0.1 依赖基线（来自 `Cargo.toml` / `Cargo.lock`，方案按此版本设计）

| 依赖 | 锁定版本 | 与本文相关的关键事实 |
|---|---|---|
| tokio | 1.54.1 | 含 `net/time/sync/fs/io-util`；`TcpStream::connect` 对多地址串行尝试 |
| hyper / hyper-util | 1.12.0 / 0.1.21 | hyper-util `HttpConnector` 已提供 Happy Eyeballs（默认 300 ms）实现可参考 |
| rustls / tokio-rustls | 0.23.46 / 0.26.6 | `ServerConfig` 默认 `session_storage` 256 条（std），`ticketer` 默认不启用 |
| tokio-tungstenite / tungstenite | 0.30.0 / 0.30.0 | `write_buffer_size`、`read_buffer_capacity` 默认 128 KiB；`Message::Binary(Bytes)` |
| tokio-util | 0.7.20（`features=["rt"]`） | 已具备 `TaskTracker`，无需新增依赖 |
| tracing / tracing-subscriber | 0.1.44 / 0.3.23 | 当前 fmt layer 同步写文件 |
| dashmap | 6.2.1 | 用户表为 `DashMap`，用户集更新不持有流量锁 |
| bytes | 1.12.1 | `BytesMut::split_to().freeze()` 为 O(1) 零拷贝交接 |
| socket2 | 0.6.5（传递依赖） | 设为直接依赖即可使用 `TcpKeepalive`/`SockRef`，无新增下载 |
| hickory-resolver | 未引入 | 若采用需新增依赖（0.26.4）；本轮建议不引入 |
| tracing-appender | 未引入 | 若采用需新增依赖；且不支持 `Log.Output` 热切换 |

### §0.2 19 项逐项判定

| ID | 断言摘要 | 判定 | 严重度 | 纳入本轮 | 备注 |
|---|---|---|---|---|---|
| P1-1 | 流量上报持锁重试并无限积压 | 部分确认 | 高 | 是（阶段 A） | 锁内网络/无限 NotSent 成立；内存用户集本身不被该锁阻塞 |
| P1-2 | 每连接重新 DNS、地址串行连接 | 确认 | 高 | 是（阶段 B） | `lookup_host` 无缓存；每地址各 10 s，总耗时 N×10 s |
| P1-3 | Xray 重启后全量用户串行重建 | 确认 | 高 | 是（阶段 B） | 5000 用户约 3 万次串行 RPC，且全程持 `records` 锁 |
| P1-4 | 每连接缓冲区过大且上限不匹配 | 确认 | 中 | 是（阶段 B） | 实测口径下 WS 连接约 350 KiB+，4096 全局上限可达 ~1.4 GiB |
| P1-5 | 网关 accept 错误退出、bridge 忙等 | 确认 | 高 | 是（阶段 A） | listener 已有固定 100 ms 睡眠，另两个入口没有 |
| P1-6 | 停机先取消连接再等待 drain | 确认 | 高 | 是（阶段 A） | `cancel.cancel()` 先于监听器等待；会话任务无跟踪 |
| P2-1 | 加密泵 duplex(16384) 小于最大记录 | 不成立 | — | 否 | 16384 是明文上限；Xray 自身按 8192 分块写；16640 是读侧密文边界 |
| P2-2 | spool 每次 clone+fsync，O(B²) 重写 | 确认 | 高 | 是（与 P1-1 同批） | 每次状态变化全量序列化并 `sync_all`，在 async worker 上执行 |
| P2-3 | 同步日志锁放大拥塞 | 确认 | 中 | 是（阶段 A，限速）；异步写需决策 | 连接上限拒绝逐条 `warn!`，与 accept 循环同 worker |
| P2-4 | 空闲/心跳默认关闭、无 keepalive | 确认 | 中 | 是（阶段 C，需决策） | `ws_heartbeat_secs=0`、`connection_idle_timeout_secs=0`；全仓无 TCP keepalive |
| P2-5 | WS 下行每帧 `to_vec()` | 确认 | 低中 | 是（阶段 B） | 可换 `BytesMut::split_to().freeze()` |
| P2-6 | VLESS 头分多次 read | 确认 | 低 | 是（阶段 B） | 固定头 22 字节可一次读完 |
| P2-7 | TLS 会话恢复默认关闭且重建重置票证 | 部分确认 | 低 | 是（阶段 C） | 默认关闭成立；证书文件 reload 不重建配置，`apply_node` 会重建 |
| P2-8 | WS max_connections 热更新不生效 | 部分确认 | 低 | 是（阶段 C） | 新连接实际使用新 semaphore；问题是新旧并存与 Bridge 触发监听重建 |
| P2-9 | WS 半关闭丢上传 | 确认 | 高 | 是（阶段 C） | `select!` 直接丢弃另一方向；与 tungstenite Close 语义冲突 |
| P3-1 | 基准未覆盖生产规模 | 确认 | 中 | 是（阶段 C） | 阶梯 1/8/32；缺 RSS、P99、XHTTP 归档；规范要求 1/40/200/1000 |
| P3-2 | 配置变更整机重建 | 确认 | 中 | 是（阶段 C，可选） | 节点集/ApiKey 变更触发 main 全量 stop→start，存在监听空窗 |
| P3-3 | ConfigWatcher 每 2 s 全量读+哈希 | 确认 | 低 | 是（阶段 A） | 在 async worker 上 `fs::read` + SHA-256 |
| P3-4 | 网关每请求小分配 | 部分确认 | 低 | 否 | 代码存在但收益远低于其他项，`BoxBody` 是常规做法 |
| 附 | `0.2.3-rc1` 语义版本低于已发布 `0.2.3` | 确认 | 低 | 仅记录 | 下一候选版应为 `0.2.4-rc1`（不改当前版本） |

统计：确认 14 项、部分确认 4 项、不成立 1 项。

## §1 核实明细

> 行号均来自当前仓库 `c5925a4`。代码片段为节选，完整行为以文件为准。

### P1-1 流量上报持锁重试并无限积压

- **原始断言**：`deliver()` 在 `Arc<Mutex<TrafficReporter>>` 内逐批发送，NotSent 永不丢弃，面板 429/超时时长时间持锁并拖住用户增删。
- **当前证据**：
  - `src/node.rs:736` `async fn deliver(&mut self)`；`src/node.rs:777` 在批次循环内执行 `self.client.report_traffic(&traffic, batch_id_arg).await`。
  - `src/node.rs:1167-1177`：`let mut reporter = traffic.lock().await;` 之后在同一临界区内 `reporter.deliver().await;`；`src/node.rs:959-961`（poll_loop）相同。
  - `src/panel.rs:596-600` 单请求超时默认 15 s；`src/panel.rs:630-668` 默认重试 1 次、退避 200 ms；429 被分类为“确实未发送”（`src/panel.rs:565-577`），因此单批最坏可占用约 2×15 s。
  - `src/node.rs:630-640` `SpoolState::NotSent => false`，NotSent 永不淘汰；`src/node.rs:606-628` 每个上报周期把 pending 追加为新批次；`src/node.rs:793-806` 429 时保留旧批并每轮重试。
  - 用户表为 `DashMap`（`src/state.rs:48-68`），`apply_users`（`src/node.rs:867-883`）不取流量锁；但 poll_loop 在 `xray.sync_users` 前会先等流量锁（`src/node.rs:959-978`），停机/配置切换的 `drain_traffic` 也等锁（`src/node.rs:280`、`src/node.rs:467`）。
- **判定**：**部分确认**。“锁内做 HTTP + NotSent 无界积压”成立；“拖住用户增删”只对后续 Xray 同步、下一轮轮询与停机排水成立，内存中的 WS 用户集更新不被该锁阻塞。
- **影响**：面板 429/超时风暴下，锁持有时间随批次数线性增长，每轮请求数 O(B)、spool 写入 O(B²)（见 P2-2），内存无界增长；XHTTP 用户同步与停机排空被拖慢。
- **修复设计**：
  1. 把 `deliver()` 改成“短临界区状态机”：锁内只做 `enqueue/drain counters/挑批/标记 Sending/生成快照`，HTTP 发送在锁外进行，结果再回锁应用。用独立的 `deliver_lock`（`tokio::sync::Mutex<()>`）保证同一时刻只有一个发送者，避免 report_loop 与 poll_loop 重发。
  2. 每批增加 `next_attempt_unix`，可重试错误按 2 s 起、指数退避到 60 s；每次 deliver 只处理到期批次，429 不再每轮全量重试。
  3. 发送前把相邻 NotSent 批次合并到 `MAX_BATCH_USERS` 上限（NotSent 从未被面板确认，合并不会重复计费）；Unknown 批次禁止合并，保留“同 batch_id 重放”语义。
  4. 保留 `push_idempotency` 开关、Unknown 240 s 规则与“permanent 丢弃”语义不变。
  5. 与 P2-2 一起把 spool 写入改为单飞异步（见 P2-2）。
- **兼容/风险**：默认上报间隔、批量大小、错误分类、丢弃策略不变；仅在 429/5xx 时减少无效请求。风险点是“合并 NotSent 改变 batch_id”，但 NotSent 从未到达面板，计费等价。
- **验收检查**：单测覆盖“429 后批次合并、退避生效、Unknown 不合并”；mock 面板持续 429 的 e2e 中，用户列表轮询与 XHTTP 同步仍在推进，spool 批次数有界；`cargo test --workspace` 通过。
- **工作量**：3–4 人日（含 P2-2）。

### P1-2 每连接重新 DNS 且地址串行连接

- **原始断言**：`vless.rs resolve_targets` 每次 `lookup_host`，`relay_tcp` 对多个地址逐个连接、每个地址各给 10 s 超时。
- **当前证据**：
  - `src/vless.rs:263-290` `resolve_targets`；`src/vless.rs:279` 每个会话都调用 `lookup_host((domain, port))`，无任何缓存层。
  - `src/vless.rs:336-354`：`for target in targets { timeout(Duration::from_secs(tcp_connect_timeout_secs), TcpStream::connect(target)) ... }`，成功前逐个串行；每个地址超时各 10 s（默认 `src/config.rs:138`）。
  - tokio 官方文档明确 `TcpStream::connect` 对多地址“逐个尝试直到成功”，最后一个错误才返回；DNS 本身不缓存。
- **判定**：**确认**。
- **影响**：高 QPS 下 DNS 成为每次新建连接的固定开销；首地址黑洞时，连接建立最坏 N×10 s，而客户端通常更早放弃，表现为“节点很慢/不可用”。
- **修复设计**：
  1. 在 `VlessContext` 增加进程内 DNS 缓存：`parking_lot::Mutex<HashMap<(domain,port), Entry>>` + `VecDeque` LRU；正缓存 TTL 与负缓存 TTL 可配（建议默认 30 s / 5 s，见 §5 决策），容量 4096。
  2. 连接失败（连接拒绝/超时）立即删除对应缓存项，避免“缓存了坏 IP”。
  3. 多地址连接改为竞速：按 RFC 8305 交错 v6/v4，首地址立即尝试，其余每隔 300 ms 递补（与 hyper-util 默认一致），总预算为单个 `tcp_connect_timeout_secs`（不再按地址累加）。
  4. 解析与连接共用同一个截止时间；UDP 路径复用同一缓存。
- **兼容/风险**：缓存默认开启会改变“域名即时变更”的可见时延；因此 TTL 必须小（30 s）并可配 0 关闭。竞速连接可能选到非首个地址，属标准 Happy Eyeballs 行为，不改变协议。
- **验收检查**：注入式 resolver 单测（正/负缓存、TTL 过期、失败失效、LRU 上限）；黑洞首地址 + 可用次地址的 e2e 在约 1×timeout 内连通；重复连接同一域名的 DNS 查询次数显著下降（可通过测试 resolver 计数）；现有 `tests/e2e.sh` 通过。
- **工作量**：2–3 人日。

### P1-3 Xray 重启后全量用户串行重建

- **原始断言**：`xray_runtime.rs` 持 `records` 锁遍历用户，每用户约 6 个 RPC，5000 用户约 3 万次串行 RPC。
- **当前证据**：
  - `src/xray_runtime.rs:103-104` 先 `let mut records = self.records.lock().await;` 再 `rebuild_if_needed`；`src/xray_runtime.rs:130-151` 在锁内逐个 `ensure_user`。
  - `src/xray_runtime.rs:158-209` 检测到 Xray inbound 用户数与记录不一致（含 sidecar 重启，`actual == 0`）时清空记录并全量重建。
  - `src/xray_sync.rs:258-289` 每用户依次 outbound→routing→inbound user；`src/xray_api.rs:96-105`、`124-135`、`150-161` 每个“add”都会先 remove 再 add，即每用户 6 次 RPC。
  - 启动路径在监听器启动前完成首次 `sync_users`（`src/node.rs:160-163`），5000 用户时启动可被拖住数十秒。
- **判定**：**确认**。
- **影响**：Xray 重启或用户大变更时，控制面长时间持锁，后续用户同步/停用全部排队；XHTTP 节点启动慢；期间新增/删除用户延迟。
- **修复设计**：
  1. 锁外快照：把 `wanted` 与 `records` 的 diff 在短临界区内算出，重建/对齐在锁外执行，结果按块回写。
  2. 每用户内部仍保持 outbound→routing→inbound 顺序，但用户之间用 `futures::stream::iter(...).buffer_unordered(8..16)` 并发；Xray 侧 `sync.Map`（`proxy/vless/validator.go`）与命令层无全局锁，跨用户并发安全。
  3. sidecar 重启判定为“空状态”时走 add-only 快路径（跳过 remove-before-add），RPC 由 6N 降为 3N；非空重建仍保持 remove→add 幂等路径。
  4. 每块回写前检查 `generation`（`AtomicU64`）是否已被更新的 `sync_wanted` 超越；被超越则中止剩余工作，由下一轮以最新集合收敛。
  5. 停止时 `disable_all` 同样限并发，缩短停机。
- **兼容/风险**：Xray API 无批量用户接口（上游 `command.proto` 仅单个 `AddUserOperation`），并发是唯一不重启 sidecar 的加速方式；需要把 `XrayApi` 约束补到 `Send + Sync`，测试 FakeApi 需支持并发计数。任何单用户失败仍按现有补偿逻辑回滚。
- **验收检查**：FakeApi 5000 用户测试：并发度 ≤ 配置上限、重启场景调用数 = 3N、总耗时显著低于串行基线；generation 超越测试只保留最终用户集；`disable_all` 并发安全；现有 Xray 单测全绿。
- **工作量**：2–3 人日。

### P1-4 每连接缓冲区过大且上限不匹配

- **原始断言**：每方向 32 KiB + WS 缓冲 + 加密泵约 3×16 KiB，估算约 160 KiB/连接，MaxConnections=4096。
- **当前证据**：
  - `src/config.rs:135` `max_connections: 4096`（全进程一个信号量，`src/node.rs:1389-1393`）；`src/config.rs:141` `relay_buffer_size: 32768`。
  - `src/vless.rs:454` 每个 TCP 方向各分配 `vec![0u8; buffer_size]`；`src/listener.rs:515` WS↔VLESS 之间再建 `duplex(capacity)`（32 KiB）；`src/listener.rs:272` 传入 `relay_buffer_size`。
  - tungstenite 0.30 默认 `write_buffer_size = 128 KiB`、`read_buffer_capacity = 128 KiB`，且官方明确“大量连接、低读负载时建议更小（如 4 KiB）以降低总内存”。
  - 加密泵已使用全局 `BytesMut` 池（`crates/v2node-proto/src/encryption.rs:20-37`），但每个连接仍占用约 2×16 KiB 网络缓冲 + 16 KiB duplex（同文件 `:918`、`:979-980`）。
- **判定**：**确认**（原估算偏低）。WS 连接稳态约 32+32+32+128+≤128 KiB ≈ 352 KiB，另加 TLS 记录缓冲；4096 全局上限对应约 1.4 GiB 级别内存，未计入加密泵与内核 socket 缓冲。
- **影响**：小内存节点在连接数上升时先 OOM 而非命中连接上限；`MaxConnections` 与实际内存能力脱节。
- **修复设计**：
  1. 在 `ws_to_io` 的 `WebSocketConfig` 中显式设置 `write_buffer_size` 与 `read_buffer_capacity`（建议 16 KiB，可由新增可选 `ws_io_buffer_bytes` 覆盖），保留 `max_message_bytes` 语义。
  2. TCP 双向转发缓冲改为从池中获取（复用加密泵的池模式或独立小池），降低抖动；默认值 32 KiB 暂不改。
  3. 不修改 `MaxConnections` 默认值；在 `config.example.json`/部署文档给出“每连接 ~350 KiB”的内存估算表（见 §5 决策）。
  4. `relay_buffer_size` 已可配置，补充下限校验说明（`src/config.rs:218`）。
- **兼容/风险**：缓冲区属内部实现，不改变协议；但缩小 WS 缓冲可能增加系统调用，需要基准证明 P99 不回退（规范要求 >5% 视为回退）。`max_connections=0` 表示不限制的语义保持不变。
- **验收检查**：L3 基准在 1/40/200/1000 连接下记录 RSS（见 P3-1）；同等吞吐下每连接 RSS 明显下降；P99 回退 ≤5%；200/1000 连接 soak 无 OOM。
- **工作量**：1–2 人日（含测量）。

### P1-5 两个生产入口 accept 错误处理不可接受

- **原始断言**：`xhttp_gateway.rs` 任一 accept 错误直接退出；`bridge.rs` 无退避忙等。
- **当前证据**：
  - `src/bin/xhttp_gateway.rs:102-104`：`let (stream, peer) = listener.accept().await.context("accept gateway peer")?;`——任何 accept 错误经 `?` 退出 `main`。
  - `src/bridge.rs:84-91`：accept 错误仅 `debug!` 后 `continue`，无 sleep，EMFILE 等持续错误会形成忙循环。
  - 对照：`src/listener.rs:204-207` 已有固定 100 ms 睡眠（但无指数退避/重置，错误风暴下仍每秒 10 次告警）。
- **判定**：**确认**。listener 属已有缓解，不在本项“两个入口”内。
- **影响**：网关进程退出导致 XHTTP 入口整体不可用；bridge 忙等烧 CPU 并淹没日志；两类故障都发生在最需要稳定性的资源耗尽场景。
- **修复设计**：
  1. 新增共享 `accept_backoff` 帮助函数：错误后 5 ms 起、倍增、上限 1 s，成功后清零（Go `net/http` 的做法，见 §2.5）。
  2. 三个入口统一使用：gateway 不再 `?` 退出，改为记录（限速）并继续；bridge 用退避替代裸 `continue`；listener 用指数退避替代固定 100 ms。
  3. 告警限速：同一入口 5 s 窗口内只输出一条 warn，附带窗口内错误计数。
  4. 网关顺带补 TLS 握手超时（当前 `src/bin/xhttp_gateway.rs:112` 无超时），沿用常量 5 s，防止半开连接占 fd。
- **兼容/风险**：不改变正常路径；错误时进程不再退出，需要确保“永久性错误”也不会无限静默——以 1 s 上限持续重试并限速告警，符合“入口不可退出”的可用性目标。
- **验收检查**：退避序列纯函数单测（5/10/20/…/1000 ms，成功重置）；故障注入（test-only 包装 listener 返回固定错误）验证不退出、CPU 不忙转；gateway/bridge e2e 仍通过；日志窗口计数正确。
- **工作量**：0.5–1 人日。

### P1-6 停机先取消连接再等待 drain

- **原始断言**：`node.rs` 先 `cancel.cancel()`，会话任务直接退出，`drain_timeout` 只覆盖流量上报；建议 TaskTracker/JoinSet。
- **当前证据**：
  - `src/node.rs:455-474` `stop()`：先 `self.cancel.cancel()`（`:461`），再取消监听 token 并 `wait()`（`:462-465`），随后 `links.close_all()` 与流量排水（`:466-468`）。
  - 会话任务：`src/listener.rs:191-202` 以 `context.cancel` 作为 `select!` 分支，cancel 即退出；`ws_to_io` 的 pump 任务为裸 `tokio::spawn`（`src/listener.rs:516`），监听器没有 JoinSet/TaskTracker。
  - `drain_timeout` 已用于三处“正常连接收尾”：`src/vless.rs:100`、`src/vless.rs:403`、`src/listener.rs:275`；但停机路径没有使用。
- **判定**：**确认**。准确的表述是：单连接正常结束时有三处尾部排水；节点停机时没有“先停止接入、再等待在途会话”的语义。
- **影响**：滚动重启/发布时在途请求被硬切断，客户端表现为随机失败；`drain_timeout_secs` 对停机不生效。
- **修复设计**：
  1. `NodeRuntime` 持有 `tokio_util::task::TaskTracker`（现有 `rt` feature 即可）；listener/bridge 把每个会话 `tracker.spawn(...)`。
  2. `stop()` 顺序改为：停止 Xray 用户（现有逻辑）→ 取消“accept token”（仅停止接入）→ `tracker.close()` 并 `timeout(drain_timeout, tracker.wait())` → 超时后取消会话 token 强制退出 → 关闭链路表 → 排水流量 → 中止后台任务。
  3. 监听器热切换（`apply_listener_update`）不使用该 tracker 的 close：旧 accept 循环退出后在途会话继续运行，新监听器继续向同一 tracker 追加，保持现状“配置切换不断已有连接”。
  4. 网关（独立二进制）暂不引入 tracker，仅保证 accept 不退出（P1-5）。
- **兼容/风险**：SIGTERM 退出时间从“立即”变为最长 `drain_timeout_secs`（默认 10 s），需要 systemd `TimeoutStopSec` 大于该值；这是停机语义的显式修正，写入发布说明。
- **验收检查**：e2e：传输中发送 SIGTERM，在途请求在 drain 窗口内完成、新连接被拒绝、进程在 drain+ε 内退出；空闲连接在超时后被强制关闭；`apply_config` 热切换不断开已有连接；单元测试 tracker 关闭/等待/强制取消路径。
- **工作量**：1–1.5 人日。

### P2-1 加密泵逐记录 write_all 且 duplex 过小

- **原始断言**：加密泵逐记录 `write_all`，`duplex(16384)` 小于 16640 B 最大记录，大记录必被拆分等待。
- **当前证据**：
  - `crates/v2node-proto/src/encryption.rs:918` `let (app, pump) = tokio::io::duplex(capacity);`，服务端调用容量为 16384（`:668`），客户端同为 16384（`:889`）。
  - `crates/v2node-proto/src/encryption.rs:965-968` 解密后按记录 `write_all(&net_buffer[5..5+plain_len])`；`app_to_net` 方向已按 `chunks(8192)` 合并写（`:991`）。
  - Xray 上游写侧固定按 8192 明文分块（`proxy/vless/encryption/common.go` 第 55-56 行），读侧允许的 16640 是“密文长度”上界（含 16 B tag，TLS 1.3 记录上限 16384+256）。
- **判定**：**不成立**。`duplex` 承载的是明文，正常对端记录 ≤8192；16640 是读侧密文边界，与 duplex 容量无可比性。即使非标准对端发送 >16 KiB 明文记录，`write_all` 只会多一次 poll_write，不会死锁或丢数据。
- **影响**：无实际缺陷；仅建议补一行注释说明 16384 的含义，不纳入本轮。
- **工作量**：0（文档注释可选）。

### P2-2 流量 spool 借用序列化与异步落盘

- **原始断言**：每次 clone + fsync 在 async 线程；`deliver()` 每个状态变化都调用；积压时 O(B²) 全量重写。
- **当前证据**：
  - `src/node.rs:692-734` `write_spool`：`self.batches.clone()`（`:702`）→ `serde_json::to_vec` → `File::create` + `write_all` + `sync_all`（`:719-721`）→ rename，全程同步。
  - 调用点：`src/node.rs:739`（空批也写/删）、`:751`、`:758`、`:780`、`:791`、`:805`、`:820`、`:831`；`deliver()` 每批至少 2 次全量写，B 批即 O(B²)。
  - `src/node.rs:606-628` 每次 enqueue 也全量写一次。
- **判定**：**确认**。
- **影响**：429 积压时 CPU/磁盘随批次数平方增长；`sync_all` 阻塞 tokio worker，影响同 runtime 上的 accept/转发延迟。
- **修复设计**：
  1. 序列化改为借用：`SpoolFile { version, batches: &self.batches }`，避免 `clone()`。
  2. 每轮 `deliver` 只在结束时置 dirty 并触发一次写；用 `AtomicU64`/`watch` 做单飞（single-flight），写线程通过 `tokio::task::spawn_blocking` 执行，保留临时文件 + `sync_all` + `rename` + 0600 权限（`src/node.rs:717-727`）。
  3. 停机排水时等待在途 spool 写完成，避免最后一次状态丢失。
  4. spool 文件格式与 `SPOOL_VERSION` 不变，兼容旧文件。
- **兼容/风险**：崩溃窗口内可能少写一次“最新状态”，但 HTTP 结果回写与 spool 的顺序可设计为“先落盘结果，再发下一批”，风险不高于现状；格式不变。
- **验收检查**：单测计数验证“每轮最多一次写”；429 场景 B=100 时写入次数从 O(B²) 降到 O(B)；`kill -9` 后重启能加载最近一致状态；e2e 上报不丢批。
- **工作量**：1–2 人日（含在 P1-1）。

### P2-3 同步日志锁

- **原始断言**：每次日志在 async worker 上取全局 Mutex 并写文件/stdout，限流 reject 放大拥塞。
- **当前证据**：
  - `src/logging.rs:48-64` `impl Write for LogWriter`：`self.inner.lock()` 后同步 `stdout().write`/`file.write`，flush 同样加锁；fmt layer 在产生日志的线程同步调用。
  - `src/listener.rs:181-190` 连接数上限拒绝时逐条 `warn!`；`src/bridge.rs:96-101`、gateway 同样有逐条日志路径。
  - 当前未使用 `tracing-appender`（`Cargo.toml` 无此依赖）。
- **判定**：**确认**。
- **影响**：过载时每条拒绝都串行化写盘，accept 循环与数据面 worker 被拖慢，形成“越限越慢、越慢越限”的正反馈。
- **修复设计**：
  1. 阶段 A（无争议）：所有过载/accept/拒绝日志做窗口限速（5 s 一条 + 计数），连接上限拒绝降为 `debug` 或窗口 `warn`。
  2. 可选（需决策）：自定义有界日志通道（如 8192 行）+ 独立写线程，`try_send` 满则丢弃并周期告警；`Log.Output` 热切换通过控制消息实现。`tracing-appender` 的 `NonBlockingBuilder` 默认 lossy、默认 128000 行，但不支持输出目标热切换，因此不直接采用。
- **兼容/风险**：限速不改变日志内容语义；非阻塞写会在极端拥塞时丢日志，需用户确认（§5）。
- **验收检查**：10k 次连接拒绝只产生 ≤ 每 5 s 一条日志；若启用异步写，压测中 tokio worker 无同步文件写（代码审查 + 火焰图）；`Log.Output` 热切换测试仍通过。
- **工作量**：限速 0.5 人日；异步写 +1–1.5 人日（决策后）。

### P2-4 空闲与心跳默认都关闭

- **原始断言**：`ws_heartbeat_secs=0`、`connection_idle_timeout_secs=0`，客户端消失后长期占用 permit；建议至少 TCP keepalive。
- **当前证据**：
  - `src/config.rs:133-134` 两项默认 0；`src/vless.rs:361-362` 仅当 `idle>0` 才创建活动计时；`src/listener.rs:555-556` 仅当 heartbeat>0 才启动心跳定时器。
  - 全仓检索无 `keepalive`/`TcpKeepalive`/`socket2` 使用；TCP 半开只能依赖内核默认（通常 2 小时+）。
  - UDP 空闲默认 60 s（`src/config.rs:140`），不受影响。
- **判定**：**确认**。
- **影响**：断网/休眠客户端长期占用连接 permit 与内存，直到内核重传超时；4096 上限下可被“僵尸连接”耗尽。
- **修复设计**：
  1. 对 accept 的 TCP 流设置 keepalive：`socket2::SockRef::from(&stream).set_tcp_keepalive(&TcpKeepalive::new().with_time(60s).with_interval(15s).with_retries(4))`；socket2 0.6.5 已在 `Cargo.lock`，设为直接依赖不增加下载。
  2. 新增可选 `tcp_keepalive_secs`（0=关闭）；默认是否开启列入 §5 决策，推荐 60 s。
  3. 不修改 `ws_heartbeat_secs`/`connection_idle_timeout_secs` 默认值；文档说明“应用层 idle 与 TCP keepalive 的区别”。
- **兼容/风险**：keepalive 只影响死链检测，不改变协议；移动网络 NAT 可能因 60 s 探测产生少量流量；平台差异（macOS 不支持 interval/retries）需在实现中忽略不支持项。
- **验收检查**：单测用 `getsockopt`/socket2 读取确认选项生效；模拟半开连接（对端不再响应）在约 2 分钟内释放 permit；e2e 正常连接不受影响。
- **工作量**：0.5–1 人日（决策后）。

### P2-5 WS 下行每帧分配

- **原始断言**：`listener.rs` 每次 `buffer[..read].to_vec()`；可复用 `BytesMut/split_to().freeze()`。
- **当前证据**：`src/listener.rs:554` 每次 pump 分配 `vec![0u8; capacity]`；`:560-569` 读取后 `Message::Binary(buffer[..read].to_vec().into())`，每帧一次拷贝+分配。
- **判定**：**确认**。
- **影响**：高吞吐 WS 下每帧多一次 memcpy 与分配，P99 抖动；`Bytes` 本身支持零拷贝交接。
- **修复设计**：使用 `BytesMut` 读入，`split_to(n).freeze()` 生成 `Bytes` 交给 `Message::Binary`（tungstenite 0.30 的 `Message::Binary(Bytes)`）；`freeze` 为 O(1) 移交，仍需为新帧准备新容量，但消除 memcpy。
- **兼容/风险**：帧内容与边界不变；每帧仍有分配（所有权交给 sink），可用容量池降低分配频率。
- **验收检查**：L2 泵基准分配计数下降；WS e2e 与 XHTTP 桥接不回归；P99 回退 ≤5%。
- **工作量**：0.5 人日。

### P2-6 VLESS 头分多次 read

- **原始断言**：版本、UUID、addons、command、端口、地址类型分开 await，高 churn 下多出多次 syscall。
- **当前证据**：`src/vless.rs:208-235` 依次 `read_u8`、`read_exact(16)`、`read_u8`、`read_u8`、`read_u16`、`read_address`；`read_address` 再 `read_u8` + `read_exact`（`:237-257`），共 8 次 await。tokio 文档对 `read_u8` 明确建议使用带缓冲读取以避免过多 syscall。
- **判定**：**确认**。
- **影响**：每连接握手多若干次 poll/唤醒；经由 WS/TLS/加密泵时虽非真实 syscall，但仍是额外 await 与状态机切换。
- **修复设计**：先 `read_exact` 固定 22 字节（ver+uuid+addon_len+cmd+port+atype），在内存中解析；addon_len 非 0 仍按现有策略拒绝；再按类型读 4/16/1+len 地址字节。await 次数从 8 降到 ≤3。
- **兼容/风险**：字节布局与错误语义不变；early data 前缀由 `PrefixedIo` 处理，单次读取同样适用。
- **验收检查**：现有 IPv4/IPv6/域名/early-data 单测全绿；L1 W7 解析基准改善；畸形头仍按原错误返回。
- **工作量**：0.5 人日。

### P2-7 TLS 会话恢复默认关闭且重建重置

- **原始断言**：`config.rs/tls.rs`；仅影响 Rust 终止 TLS 的 legacy WS 路径。
- **当前证据**：
  - `src/config.rs:146` `tls_session_resumption: false`；`src/tls.rs:259-264` 仅开启时创建 `Ticketer`；`src/tls.rs:228-229` 每次 `apply_pem` 都重建 `ServerConfig`。
  - `src/tls.rs:272-288` 证书文件变更的 `reload_if_changed` 只替换 resolver 证书，**不重建** `ServerConfig`，票证不重置；`apply_node`（节点配置变更/启动）会重建并重置票证。
- **判定**：**部分确认**。“默认关闭”成立；“每次 reload 重置”只对 `apply_node` 成立，证书文件 reload 不会重置。XHTTP 由 Xray 终止 TLS，不受影响。
- **口径补充（AUD-018，2026-12-06 产品确认）**：已采用方案 A——`TlsSessionResumption=true` 同时启用 TLS 1.3 ticket 与 TLS 1.2 session-id 缓存；`false` 时两者都禁用（`NoServerSessionStorage` + ticketer 默认关闭）。
- **影响**：开启恢复后，节点配置变更会使客户端票证失效，恢复率周期性归零，握手 CPU 上升。
- **修复设计**：在 `TlsManager` 中缓存 `Arc<dyn ProducesTickets>`（`ticketer`）与 `session_storage`，`build_server_config` 复用而非新建；默认仍关闭，是否默认开启见 §5。
- **兼容/风险**：复用票证密钥不改变安全边界（同一进程同一节点）；若未来多租户共享 `TlsManager` 需重新评估票证隔离。
- **验收检查**：两次 `apply_node` 后 `Arc::ptr_eq(ticketer)`；开启恢复时 `openssl s_client -reconnect` 或 rustls 客户端测两次握手命中恢复；关闭时行为不变。
- **工作量**：0.5 人日。

### P2-8 WS 的 max_connections 热更新不生效

- **原始断言**：`node.rs` 的 WS `same_plan` 未比较 `connection_limit`，旧 semaphore 继续使用。
- **当前证据**：
  - `src/node.rs:1055-1063`：WS 的 `same_plan` 只比较 `bind`/`backlog`；Bridge 还比较 `same_semaphore`。
  - `src/listener.rs:222-230` `update()` 会把新 `ListenerConfig`（含新 `connection_limit`）整体换入；accept 时读取当前 config（`src/listener.rs:178-182`），因此**新连接使用新 semaphore**。
  - `src/node.rs:1443-1447`：`max_connections` 变化时创建全新 `Semaphore`；旧连接仍持有旧 semaphore 的 permit。
- **判定**：**部分确认**。“旧 semaphore 继续使用”不成立；真实问题是新旧 semaphore 并存导致过渡期可接纳“旧在途 + 新上限”，以及 Bridge 因 semaphore 不同触发监听器重建（短暂空窗）。
- **影响**：热更新瞬间可能超出预期上限；Bridge 路径出现不必要重绑。
- **修复设计**：保留同一 `Semaphore` 对象，容量变化用 `add_permits` 增加；减少时用 `forget_permits(available - new_limit)`（只能回收未持有的 permit，已在用连接自然退出）。`NodeManager` 不再重建对象，WS/Bridge `same_plan` 均保持 true。
- **兼容/风险**：调低上限不会强制断开已有连接（保持现状语义），只限制新接入；`Semaphore::MAX_PERMITS` 约束需校验。
- **验收检查**：单测覆盖调高/调低后的 `available_permits` 与新接入行为；Bridge 配置热更新不再重建监听器；e2e 热更新期间已有连接不断。
- **工作量**：1 人日。

### P2-9 WS 半关闭会丢上传

- **原始断言**：`listener.rs` 用 `select!` 直接丢弃另一方向任务，origin 先 FIN 时客户端尾部上传可能被截断。
- **当前证据**：
  - `src/listener.rs:607-610`：`tokio::select! { () = inbound => {} () = outbound => {} }`，先完成的一侧导致另一侧 future 被丢弃。
  - `inbound` 收到 `Close` 后 `break` 并 `app_writer.shutdown()`（`:546-550`）；`outbound` 读到 app EOF 后发送 `Close` 并 `break`（`:562-564`）。
  - tungstenite 文档：发送 Close 后仍可继续读（`can_read`）直到对端确认；接收 Close 后写入立即不可用。当前实现既未驱动关闭握手，也未给另一方向排水时间。
- **判定**：**确认**。
- **影响**：目标服务器先 FIN（如响应完成即关闭）时，客户端尚未发完的上行被截断；下载尾部也可能因客户端先 Close 而被丢弃。VLESS/TCP 直连路径已正确排水（`src/vless.rs:403-418`），WS 路径与之不一致。
- **修复设计**：仿照 `relay_tcp`：
  1. 任一方向结束后不立即丢弃另一方向；根据结束侧语义排水：inbound 结束（客户端 Close/EOF）→ 关闭 app 写端，等待 outbound 在 drain 内 flush（若已收 Close，写侧不可用则立即收敛）。
  2. outbound 因 app EOF 结束 → 发送 Close 后继续读取 inbound，直到收到客户端 Close/EOF 或 drain 超时（tungstenite 允许发送 Close 后继续读）。
  3. 总体加 `drain_timeout` 上限，超时 abort，避免挂死。
- **兼容/风险**：连接关闭多等最多 `drain_timeout_secs`（仅在半关闭时），提高完整性；不改变正常全双工行为。
- **验收检查**：e2e：origin 发送响应后立即 FIN，同时客户端继续发送尾部数据，断言 origin 收到完整尾部；客户端先 Close 时服务器不 panic、不泄漏任务；现有 WS/XHTTP e2e 全绿。
- **工作量**：1–1.5 人日。

### P3-1 基准未覆盖生产规模

- **原始断言**：`examples/bench_l3_loopback.rs` 只有 1/8/32 会话，规范要求 1/40/200/1000，且缺 RSS/P99/XHTTP 路径归档。
- **当前证据**：`examples/bench_l3_loopback.rs:27` `const LADDER: [usize; 3] = [1, 8, 32];`；`:198-203` 只打印中位耗时；文件头注释明确“未接 mock 面板/订阅、未采 RSS”（`:7-8`）。`docs/benchmark-spec.md:36` 的 W10 要求 1/40/200/1000。
- **判定**：**确认**。
- **影响**：P1-4 等内存类修改没有验收数据；无法回答“4096 连接需要多少内存”。
- **修复设计**：增加 `--full`（或 `--ladder 1,40,200,1000`）与 `--rounds`；每轮采样 P50/P99；Linux 下读 `/proc/self/statm` 记录 RSS；XHTTP 路径复用 `tests/xhttp_scale.sh`/`xhttp_gateway_e2e.sh` 归档；结果写入 `docs/benchmark-results/`，字段遵循规范 §6（含 commit/CPU/OS/命令）。
- **兼容/风险**：1000 连接加密握手耗时较长，默认快速档保持 1/8/32；完整档在 Linux 构建机夜间跑，不作为 CI 硬门禁。
- **验收检查**：完整档产生一份含 RSS/P99/复现命令的归档；数字可复现；不含 token/UUID/IP/私钥；`cargo bench --bench proto_bench` 观测不回归。
- **工作量**：2–3 人日（含跑数）。

### P3-2 配置变更整机重建

- **原始断言**：`node.rs` 对节点集/ApiKey 变更返回重启，旧连接取消、监听空窗。
- **当前证据**：`src/node.rs:242-247` 与 `src/node.rs:1427-1440` 在节点连接配置变化时返回 “restart required”；`src/main.rs:101-125` 收到该错误后 `old.stop().await` 再 `NodeManager::start`，期间监听器关闭；新节点启动还需先访问面板（`src/node.rs:141-163`）才 bind。
- **判定**：**确认**（属当前有意降级路径，但确实存在空窗）。
- **影响**：轮换 ApiKey/ApiHost 或增删节点时全进程短暂不可用；已有连接被取消。
- **修复设计**（可选，阶段 C）：
  1. `NodeManager::apply_config` 按节点 diff：ApiKey/ApiHost 变化时重建 `PanelClient` + `TrafficReporter::rebind`（已有 `src/node.rs:561-573`），监听器与在途连接保持。
  2. 节点增删只启动/停止对应 `NodeRuntime`，不重建全部。
  3. 仅当 bind/transport 变化时重绑监听器，采用“新监听器就绪后再关旧”的可行路径（同地址无法并行 bind，需接受短暂空窗并记录）。
- **兼容/风险**：涉及生命周期与一致性问题（TrafficReporter、XrayRuntime、TLS/ACME），改动面大；先做文档说明，再评估实现。
- **验收检查**：e2e 修改 ApiKey 后已有连接不断、新连接正常；增删节点不影响其他节点；失败回滚路径保留。
- **工作量**：3–5 人日（可后置）。

### P3-3 ConfigWatcher 每 2 s 全量读 + SHA-256

- **原始断言**：在 async worker 上 `fs::read` + SHA-256；建议先 stat mtime/size 或 `spawn_blocking`。
- **当前证据**：`src/config.rs:251-259` `read_and_hash` 同步全量读+哈希；`src/config.rs:261-281` watcher 每 `config_watch_interval_secs`（默认 2 s，`src/config.rs:119`）在 async 任务里直接调用。
- **判定**：**确认**。
- **影响**：小配置无感，大配置/慢盘上周期性阻塞 worker；与数据面共享 runtime。
- **修复设计**：每轮先用 `tokio::fs::metadata` 比较 `mtime`+`len`，未变则跳过；变化时 `spawn_blocking` 读取+哈希，仍以哈希为最终判据（避免 mtime 粒度误判）；原子替换语义不变。
- **兼容/风险**：mtime 精度不足时退化为哈希比较（现状），无功能变化。
- **验收检查**：单测 mtime/size 未变不读文件；配置变更仍在 2 s 内生效（`tests/e2e_config.sh`）；大文件场景 worker 不阻塞（审查/压测）。
- **工作量**：0.25–0.5 人日。

### P3-4 网关每请求小分配

- **原始断言**：每请求 `client_ip.to_string()`、新 `Uri`、`BoxBody` 动态分发。
- **当前证据**：`src/bin/xhttp_gateway.rs:168-173` 每请求 `Uri::builder()`；`:177`、`:188` `box_body(...)`；`:202` `client_ip.to_string()`；`ProxyBody = BoxBody`（`:34`）。
- **判定**：**部分确认**。优化点存在，但相对 TLS/H2 解析与转发成本可忽略；`BoxBody` 是 hyper 泛型 service 的常规做法。无用户可观察收益。
- **影响**：可忽略。
- **修复设计**：不纳入本轮；若未来网关成为 CPU 瓶颈，再考虑静态头部名复用与 `Uri::from_parts`。
- **工作量**：0。

### 附加核查：`0.2.3-rc1` 的语义版本

- **结论**：`0.2.3-rc1 < 0.2.3`（SemVer 规定预发布标识优先级低于对应正式版），而仓库已存在 `v0.2.3` tag/Release。当前 `0.2.3-rc1` 实际是“v0.2.3 之后的候选批次”，版本号却比已发布版更小，升级比较/用户认知都会误判。
- **建议**：后续如需再发候选，使用 `0.2.4-rc1`（其排序为 `0.2.3 < 0.2.4-rc1 < 0.2.4`）。**本次仅记录，不修改 `Cargo.toml` 版本，不动已发布 tag/Release。**

## §2 推荐方案与来源

### §2.1 DNS 解析缓存与 TTL/LRU/负缓存

- 现状：`tokio::net::lookup_host` 无缓存，官方文档定位为“基础用例”，复杂场景建议专用库。
- 选项 A（推荐，本轮）：自实现有界 TTL+LRU 缓存（容量 4096，正 TTL 默认 30 s、负 TTL 5 s，连接失败即时失效）。无新依赖，保留系统解析器（NSS、`/etc/hosts`、search domain）语义。
- 选项 B（可延后）：`hickory-resolver` 0.26.4 的 `TokioResolver` + `ResolverOpts`：`cache_size`（响应条数）、`positive_min/max_ttl`、`negative_min/max_ttl`、`num_concurrent_reqs` 均内建，支持 TTL 与负缓存；但会替换系统解析器（NSS 插件行为不同）且引入较大依赖。
- 选项 C（否决）：依赖 OS/nscd 缓存；容器与精简系统不可控，实测不可依赖。
- 来源：
  - tokio `lookup_host`：https://docs.rs/tokio/1.54.1/tokio/net/fn.lookup_host.html
  - hickory-resolver：https://docs.rs/hickory-resolver/latest/hickory_resolver/
  - `ResolverOpts`（cache/TTL/负缓存字段）：https://docs.rs/hickory-resolver/latest/hickory_resolver/config/struct.ResolverOpts.html
  - hickory-dns 仓库：https://github.com/hickory-dns/hickory-dns
- 版本兼容：选项 A 不新增依赖；选项 B 需新增 `hickory-resolver = "0.26.x"`，与 edition 2024/MSRV 兼容，但需单独评审。

### §2.2 连接总超时与多地址并发（Happy Eyeballs）

- 现状：`TcpStream::connect` 对多地址串行且每个地址单独 10 s（`src/vless.rs:336-354`）。
- 推荐：RFC 8305 竞速——首个地址立即连，其余按 300 ms 递补，整体一个 `tcp_connect_timeout_secs` 预算；实现可用 `FuturesUnordered` + `tokio::time::sleep` 启动门控（`futures 0.3.34` 已在依赖中）。
- 参考：hyper-util `HttpConnector` 的 `set_happy_eyeballs_timeout` 默认 300 ms；其 `set_connect_timeout` 文档说明“多地址时超时会被均摊”（串行模型），我们采用竞速模型替代均摊。
- 来源：
  - RFC 8305：https://datatracker.ietf.org/doc/html/rfc8305
  - hyper-util `HttpConnector`：https://docs.rs/hyper-util/0.1.21/hyper_util/client/legacy/connect/struct.HttpConnector.html
  - tokio `TcpStream::connect` 多地址语义：https://docs.rs/tokio/1.54.1/tokio/net/struct.TcpStream.html#method.connect
- 否决：单纯把每地址超时调小（总时延仍 N×t）；仅做 DNS 缓存不做竞速（首地址黑洞仍慢）。

### §2.3 Xray 用户批量同步与 generation

- 上游事实：Xray-core `app/proxyman/command/command.proto` **没有** `AddUsersOperation`/`RemoveUsersOperation`，`HandlerService` 只有单个 `AddUserOperation`/`RemoveUserOperation`；因此“批量 RPC”不可用。
- 并发安全：命令层 `AlterInbound` 只做 `GetHandler` + `apply`，无全局锁；VLESS `validator` 使用 `sync.Map`。跨用户并发 Add/Remove 安全；每用户内部顺序必须保持 outbound→routing→inbound。
- 推荐：用户间 `buffer_unordered(8..16)`；sidecar 重启（inbound 计数为 0）走 add-only（3N）；按代际（generation）分块提交，过期即中止；`disable_all` 限并发。
- 否决：等待上游批量 API（不存在且不可控）；改 Xray 配置文件后重启 sidecar（断流）；对每个用户开独立 tonic 连接（握手成本高，现有 `Channel` 已多路复用 HTTP/2）。
- 来源：
  - `command.proto`：https://github.com/XTLS/Xray-core/blob/main/app/proxyman/command/command.proto
  - `command.go`：https://github.com/XTLS/Xray-core/blob/main/app/proxyman/command/command.go
  - VLESS validator（sync.Map）：https://github.com/XTLS/Xray-core/blob/main/proxy/vless/validator.go

### §2.4 每连接缓冲与零拷贝

- tungstenite 0.30 默认读写缓冲各 128 KiB，官方建议“连接多、读负载低时用 4 KiB 级缓冲降低总内存”；推荐 WS 缓冲 16 KiB（可配），保留 32 KiB 转发缓冲。
- `BytesMut::split_to(n).freeze()` 为 O(1) 所有权移交，`Message::Binary` 接收 `Bytes`，可消除每帧 `to_vec()` 拷贝。
- 加密泵已有 `BytesMut` 池（上限 128 个），转发缓冲可复用同一模式；注意池化只降低分配抖动，不降低“在用时”的稳态 RSS，稳态仍应由缓冲上限控制。
- 来源：
  - tungstenite `WebSocketConfig`（默认值与建议）：https://docs.rs/tungstenite/0.30.0/tungstenite/protocol/struct.WebSocketConfig.html
  - tungstenite `Message`（`Binary(Bytes)`）：https://docs.rs/tungstenite/0.30.0/tungstenite/protocol/enum.Message.html
  - bytes `BytesMut::freeze`：https://docs.rs/bytes/1.12.1/bytes/struct.BytesMut.html#method.freeze
- 否决：仅调小 `relay_buffer_size`（影响吞吐且未解决 WS 内部 256 KiB）；关闭 WS 改用其它传输（协议约束）。

### §2.5 accept 错误退避（EMFILE/ECONNABORTED）

- Go 标准库 `net/http` 的参考实现：临时错误从 5 ms 起倍增，封顶 1 s，成功后退避清零；日志带 “retrying in …”。
- 推荐：三个入口统一指数退避；所有 accept 运行时错误都不退出（满足网关“任一错误不得退出”）；错误日志窗口限速。`ECONNABORTED` 等错误也可走同一路径，代价最多 5 ms。
- 否决：EMFILE 时预留 fd/主动关闭新连接（muduo 方案）——需要平台相关 fd 操作，收益有限；仅固定短睡眠（现状 listener）——错误风暴下仍高频告警与唤醒。
- 来源：
  - Go `net/http` server.go（accept 退避）：https://github.com/golang/go/blob/master/src/net/http/server.go#L3728-L3746

### §2.6 优雅停机（TaskTracker/JoinSet）

- `tokio_util::task::TaskTracker`（0.7.20，`rt` feature 已启用）：`close()` 后 `wait()` 等待已跟踪任务结束，关闭后仍可继续 spawn；克隆共享任务集，天然支持“监听器热切换但会话继续”。
- 推荐：`NodeRuntime` 持 tracker；停机时先停接入、`tracker.close()` + `timeout(drain_timeout, tracker.wait())`，超时再取消会话 token；监听器热切换不 close。
- 备选：每监听器一个 `JoinSet`——但热切换时 JoinSet 随 accept 任务 drop 会 abort 会话，不符合“切换不断连”的现状语义。
- 来源：
  - `TaskTracker`：https://docs.rs/tokio-util/0.7.20/tokio_util/task/task_tracker/struct.TaskTracker.html
  - `JoinSet`：https://docs.rs/tokio/1.54.1/tokio/task/struct.JoinSet.html

### §2.7 spool 借用序列化与 `spawn_blocking` 落盘

- 序列化借用 `&self.batches`，写入放 `spawn_blocking`，避免在 async worker 上 `sync_all`；单飞 + dirty 合并，每轮最多一次。
- 保留临时文件 + fsync + rename + 0600 的原子/权限语义（`src/node.rs:717-727`）。
- 来源：
  - tokio `spawn_blocking`：https://docs.rs/tokio/1.54.1/tokio/task/fn.spawn_blocking.html

### §2.8 tracing 非阻塞与限速

- `tracing-appender` 0.2.5：`NonBlockingBuilder` 默认 `lossy(true)`、`buffered_lines_limit(128000)`，由专用线程写；但输出目标由构造时的 appender 固定，无法直接支持当前 `Log.Output` 热切换。
- 推荐：先做日志限速（无争议）；若需要真正非阻塞，自定义“有界通道 + 写线程 + Reload 控制消息”（约 80 行），保持热切换能力。
- 否决：直接换 `tracing-appender`（丢失 reload 能力）；无界通道（内存风险）。
- 来源：
  - `NonBlockingBuilder`：https://docs.rs/tracing-appender/0.2.5/tracing_appender/non_blocking/struct.NonBlockingBuilder.html

### §2.9 rustls 会话恢复与票证复用

- rustls 0.23：`ServerConfig::session_storage` 默认内存 256 条（std）；`ticketer` 默认不启用；文档明确“多个 `ServerConfig` 共享恢复存储可提高恢复率”，并提示共享时的认证边界。
- 推荐：`TlsManager` 缓存 ticketer/session storage 并在每次 `build_server_config` 复用；默认保持关闭（需决策才开启）。
- 来源：
  - `ServerConfig`（Defaults 与共享恢复存储说明）：https://docs.rs/rustls/0.23.46/rustls/server/struct.ServerConfig.html
  - `rustls::ticketer`：https://docs.rs/rustls/0.23.46/rustls/ticketer/index.html

### §2.10 WS semaphore 热更新

- `Semaphore::add_permits` 可扩容；`forget_permits(n)` 只能回收“当前可用”的 permit（不能强制收回已持有的），返回实际回收数。
- 推荐：保持同一 `Arc<Semaphore>`，扩容直接 add，缩容 forget 可用部分并依赖自然退出去接近新上限。
- 来源：
  - tokio `Semaphore`：https://docs.rs/tokio/1.54.1/tokio/sync/struct.Semaphore.html#method.forget_permits

### §2.11 WebSocket 半关闭与 Close 语义

- tungstenite：发送 Close 后仍可读取（等待对端确认）；收到 Close 后写入立即不可用。应用应继续 drive 关闭握手直到 `ConnectionClosed`。
- tokio `select!`：分支完成会丢弃其它 future；`read_exact`/`write_all` 明确不是取消安全——在 `select!` 中丢弃会丢失进度。
- 推荐：按 §1 P2-9 的排水状态机实现，替代“谁先完成就丢另一侧”。
- 来源：
  - tungstenite `WebSocket`（Closing the connection / can_read）：https://docs.rs/tungstenite/0.30.0/tungstenite/protocol/struct.WebSocket.html
  - tokio `select!`（取消安全）：https://docs.rs/tokio/1.54.1/tokio/macro.select.html#cancellation-safety

### §2.12 TCP keepalive

- `socket2::TcpKeepalive` 支持 `with_time`/`with_interval`/`with_retries`，通过 `SockRef::from(&tokio::net::TcpStream)` 应用；平台差异需忽略不支持项。
- 来源：
  - `TcpKeepalive`：https://docs.rs/socket2/0.6.5/socket2/struct.TcpKeepalive.html
  - `SockRef`：https://docs.rs/socket2/0.6.5/socket2/struct.SockRef.html
- 版本兼容：`socket2 0.6.5` 已由 tokio 传递引入，设为直接依赖不新增版本。

### §2.13 逐项被否决的替代方案

| ID | 被否决的替代方案 | 否决原因 |
|---|---|---|
| P1-1 | 继续在流量锁内发送，仅调小重试次数 | 锁持有时间仍与批次数线性相关，且 NotSent 仍无界增长 |
| P1-1 | 直接丢弃 NotSent 批次 | 会计丢失用户流量，违背计费正确性；429 明确“未处理”，重试是安全的 |
| P1-2 | 只把每地址超时从 10 s 调小 | 总时延仍随地址数线性增长，首地址黑洞问题不变 |
| P1-2 | 只做 DNS 缓存、不做多地址竞速 | 缓存命中也无法避免单地址连接超时等待 |
| P1-2 | 立即替换为 hickory-resolver | 改变系统解析器语义（NSS/hosts/search）且新增依赖；列为选项 B 延后评审 |
| P1-3 | 等待 Xray 上游提供批量用户 API | 上游 `command.proto` 当前无批量操作，不可控 |
| P1-3 | 改 Xray 配置文件并重启 sidecar 完成同步 | 会切断所有在途 XHTTP 连接，违背可用性目标 |
| P1-3 | 每用户一条独立 gRPC 连接并行 | 连接握手与资源开销大；现有 `Channel` 已多路复用 |
| P1-4 | 只调小 `relay_buffer_size` | 32 KiB 转发缓冲不是主要占用；WS 内部 256 KiB 才是大头 |
| P1-4 | 直接把 `MaxConnections` 默认调低 | 改变生产默认容量行为，需用户决策（§5） |
| P1-5 | EMFILE 时预留空闲 fd 再关闭新连接 | 需要平台相关 fd 操作，复杂度高、收益有限（muduo 方案） |
| P1-5 | 保持固定 100 ms 睡眠 | 错误风暴下仍高频唤醒/告警，且 bridge/gateway 未覆盖 |
| P1-6 | 每个监听器一个 `JoinSet` | 监听器热切换时 JoinSet 随任务 drop 会中止会话，破坏“切换不断连” |
| P1-6 | 仅延长 `drain_timeout` 但不跟踪会话 | 无法获知会话何时结束，停机仍靠猜测 |
| P2-2 | 保持同步写，仅减小批次 | 仍是 async worker 上的 `sync_all`，且 O(B²) 不变 |
| P2-2 | 每次变更都 `spawn_blocking` 写 | 并发写会乱序覆盖，需要单飞/序列号；单飞实现更简单 |
| P2-2 | 无界异步写队列 | 内存风险，面板长时间不可用时反而放大故障 |
| P2-3 | 直接换 `tracing-appender` | 不支持 `Log.Output` 热切换，破坏现有配置能力 |
| P2-3 | 无界日志通道 | 内存风险；有界 + 丢弃 + 计数更可控 |
| P2-3 | 直接把过载日志降为 error 以下全部关闭 | 丢失可观测性；窗口限速 + 计数保留信号 |
| P2-4 | 把 `connection_idle_timeout_secs` 默认改为 300 s、心跳改 30 s | 改变生产默认行为，且长下载/上传连接可能被误杀，需决策 |
| P2-4 | 仅依赖应用层心跳 | 半开连接上心跳写也可能阻塞；TCP keepalive 在内核层更可靠 |
| P2-5 | 用 `Vec` 池 + `copy_from_slice` | 仍需一次 memcpy，未达到零拷贝目标 |
| P2-5 | `Message::Binary(Vec<u8>)` | 仍需转换为 `Bytes`（拷贝），tungstenite 0.30 接收 `Bytes` |
| P2-6 | 用 `BufReader` 包一层 | 额外缓冲与所有权管理，且与 `PrefixedIo`/加密泵组合复杂 |
| P2-6 | 取消握手整体 timeout 以省一次 await | 安全回退，不可接受 |
| P2-7 | 全进程共享一个 ticketer（跨节点） | 不同 SNI/租户共享票证密钥违反隔离原则；应按节点复用 |
| P2-7 | 默认强制开启恢复 | 改变 TLS 行为，需客户端矩阵验证（§5） |
| P2-8 | 每次上限变化重建 semaphore（现状） | 过渡期“旧在途 + 新上限”超额，Bridge 还会重绑监听 |
| P2-8 | 因上限变化重建监听器 | 产生监听空窗，且无必要 |
| P2-9 | `join!` 两个方向直到都结束 | 对端不关闭时会永久挂起，必须配 drain 超时 |
| P2-9 | 维持单侧完成即丢弃另一侧（现状） | 截断尾部数据，且违反 Close 握手语义 |
| P3-1 | 用 32 连接结果外推到 1000 | 非实测证据，无法发现内存/调度拐点 |
| P3-1 | 只报均值不报 P99 | 违反 `docs/benchmark-spec.md` §2/§5 |
| P3-2 | 继续整机重启（现状） | 轮换 ApiKey 造成全节点空窗；作为降级路径保留，但不应是唯一手段 |
| P3-2 | `SO_REUSEPORT` 双绑定热切换 | 平台差异与连接分布不可控，复杂度高 |
| P3-3 | 仅比较 mtime | 精度/时钟问题可能漏检；哈希仍是最终判据 |
| P3-3 | 改用 inotify | 容器/文件系统兼容性与事件合并复杂，收益不成比例 |
| P3-4 | 本轮做网关微优化 | 收益可忽略，增加回归面 |

### §2.14 依赖与版本兼容结论

- 所有方案只用到现有锁定版本 API：`tokio 1.54.1`、`tokio-util 0.7.20(rt)`、`tungstenite 0.30.0`、`rustls 0.23.46`、`socket2 0.6.5`、`bytes 1.12.1`。
- 不需要新增 crate（hickory 仅作为 DNS 选项 B 的后续议题）。
- `TaskTracker`、`spawn_blocking`、`Semaphore::forget_permits`、`BytesMut::split_to/freeze` 均在现有版本内。

### §2.15 逐项来源索引

| ID | 主题章节 | 代表来源 |
|---|---|---|
| P1-1 | §2.7 | https://docs.rs/tokio/1.54.1/tokio/task/fn.spawn_blocking.html |
| P1-2 | §2.1 / §2.2 | https://docs.rs/tokio/1.54.1/tokio/net/fn.lookup_host.html ；https://datatracker.ietf.org/doc/html/rfc8305 |
| P1-3 | §2.3 | https://github.com/XTLS/Xray-core/blob/main/app/proxyman/command/command.proto |
| P1-4 | §2.4 | https://docs.rs/tungstenite/0.30.0/tungstenite/protocol/struct.WebSocketConfig.html |
| P1-5 | §2.5 | https://github.com/golang/go/blob/master/src/net/http/server.go#L3728-L3746 |
| P1-6 | §2.6 | https://docs.rs/tokio-util/0.7.20/tokio_util/task/task_tracker/struct.TaskTracker.html |
| P2-2 | §2.7 | https://docs.rs/tokio/1.54.1/tokio/task/fn.spawn_blocking.html |
| P2-3 | §2.8 | https://docs.rs/tracing-appender/0.2.5/tracing_appender/non_blocking/struct.NonBlockingBuilder.html |
| P2-4 | §2.12 | https://docs.rs/socket2/0.6.5/socket2/struct.TcpKeepalive.html |
| P2-5 | §2.4 | https://docs.rs/bytes/1.12.1/bytes/struct.BytesMut.html#method.freeze |
| P2-6 | §1 P2-6 | https://docs.rs/tokio/1.54.1/tokio/io/trait.AsyncReadExt.html#method.read_buf |
| P2-7 | §2.9 | https://docs.rs/rustls/0.23.46/rustls/server/struct.ServerConfig.html |
| P2-8 | §2.10 | https://docs.rs/tokio/1.54.1/tokio/sync/struct.Semaphore.html#method.forget_permits |
| P2-9 | §2.11 | https://docs.rs/tungstenite/0.30.0/tungstenite/protocol/struct.WebSocket.html |
| P3-1 | §4.2 + `docs/benchmark-spec.md` | 本地规范：`docs/benchmark-spec.md` §2/§5/§6 |
| P3-2 | §1 P3-2 | 本地架构决策；会话取消参考 https://docs.rs/tokio-util/0.7.20/tokio_util/sync/struct.CancellationToken.html |
| P3-3 | §1 P3-3 | https://docs.rs/tokio/1.54.1/tokio/fs/fn.metadata.html |
| P3-4 | §1 P3-4 | https://docs.rs/http-body-util/latest/http_body_util/combinators/struct.BoxBody.html |
| 附：SemVer | §1 附加核查 | https://semver.org/#spec-item-11 |

## §3 实施批次与顺序

### 阶段 A：低风险稳定性（建议先做）

1. P1-5 accept 退避与限速告警（listener/bridge/gateway）+ 网关 TLS 握手超时。
2. P1-6 TaskTracker 优雅停机（先停接入、再排水、后强制取消）。
3. P2-3 过载/拒绝日志限速（异步日志写单独立项，待决策）。
4. P1-1 + P2-2 上报去锁内网络、批次退避/合并、spool 单飞异步写。
5. P3-3 watcher 先 stat 后读取+哈希。

阶段 A 目标：不改变任何对外默认值（idle/heartbeat/MaxConnections/协议），只消除“故障放大”和“停机丢流量”。

### 阶段 B：数据面/控制面性能

1. P1-2 DNS TTL/LRU/负缓存 + Happy Eyeballs + 总超时。
2. P1-3 Xray 用户并发同步 + 空状态 add-only + generation 分块。
3. P1-4 WS 内部缓冲显式化（16 KiB）+ 转发缓冲池化（默认值不变）。
4. P2-5 WS 帧零拷贝。
5. P2-6 VLESS 头单次读取。

### 阶段 C：WS/TLS/基准与可选重构

1. P2-9 WS 半关闭排水。
2. P2-7 票证/会话存储复用（默认仍关闭）。
3. P2-8 单 semaphore 热调整（add/forget permits）。
4. P2-4 TCP keepalive（按 §5 决策启用）。
5. P3-1 基准扩展到 1/40/200/1000 + RSS/P99/XHTTP 归档。
6. P3-2 按节点增量配置（可选，最后评估）。

### 明确不改什么

- 不改 `ws_heartbeat_secs=0`、`connection_idle_timeout_secs=0`、`max_connections=4096`、`relay_buffer_size=32768`、`udp_idle_timeout_secs=60` 的默认值（除引用这些配置的新增可选字段外）。
- 不改面板 API 路径/字段、VLESS/XHTTP 协议、PROXY v2 语义、能力令牌默认 `off`。
- 不改 spool 文件格式/版本、批大小 500、Unknown 240 s、permanent 丢弃语义。
- 不改已发布 `v0.2.3` tag/Release；不改 `Cargo.toml` 版本（`0.2.3-rc1` 仅记录，§5 之外不动作）。
- 不新增必需环境变量/隐藏开关；新增配置均为带默认值的可选字段。
- 不引入新版本依赖（socket2 0.6.5 已是锁定传递依赖，P2-4 仅将其提为直接依赖；hickory 选项 B 单独立项评审）。

## §4 测试计划

### §4.1 质量门禁（与 CI `.github/workflows/rust.yml` 一致）

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo build --workspace
cargo test --workspace
```

通过标准：全部退出码 0；无新增 clippy 警告（`-D warnings`）；workspace 测试数不低于当前基线且新增用例覆盖各项修复。

### §4.2 基准

```bash
cargo run --release --example bench_l3_loopback          # 快速档 1/8/32
cargo run --release --example bench_l3_loopback -- --full # 完整档 1/40/200/1000（Linux 构建机）
cargo run --release --example bench_l2_pump
cargo bench --bench proto_bench
```

通过标准：吞吐/内存/P99 均记录；P99 恶化 >5% 视为回退（`docs/benchmark-spec.md` §5）；结果按 `docs/benchmark-spec.md` §6 字段归档到 `docs/benchmark-results/`，不含敏感信息。

### §4.3 e2e（Linux 构建机，使用 `BIN` 指向 debug 构建）

```bash
BIN=/opt/v2node-rust-target/debug bash tests/e2e.sh
BIN=/opt/v2node-rust-target/debug bash tests/e2e_encryption.sh
BIN=/opt/v2node-rust-target/debug bash tests/e2e_limits.sh
BIN=/opt/v2node-rust-target/debug bash tests/e2e_config.sh
BIN=/opt/v2node-rust-target/debug bash tests/e2e_report.sh
BIN=/opt/v2node-rust-target/debug bash tests/xhttp_gateway_e2e.sh
BIN=/opt/v2node-rust-target/debug bash tests/xhttp_loopback_smoke.sh
BIN=/opt/v2node-rust-target/debug bash tests/xhttp_two_user.sh
BIN=/opt/v2node-rust-target/debug bash tests/xhttp_scale.sh        # 需要本机 Xray
BIN=/opt/v2node-rust-target/debug bash tests/interop_xray.sh       # 与官方 Xray 互通
```

通过标准：脚本全部成功；无超时/挂起；日志中无 panic；新增断言覆盖：429 退避、SIGTERM 排水、WS 半关闭尾部上传、DNS 竞速。

### §4.4 针对性回归点

- 面板错误分类：429 仍“可安全重试”，4xx 仍 permanent，5xx 仍 Unknown（`src/panel.rs:565-577`）。
- `push_idempotency=true` 时 Unknown 重放 batch_id 不合并、不重复计费。
- WS early data、Host/path 校验、XFF 信任逻辑不变（`tests/e2e.sh`）。
- XHTTP：`bridge.fallback` 的 PROXY v2 解析、真实客户端 IP 与在线统计不变（`tests/xhttp_gateway_e2e.sh`、`xhttp_real_ip.sh`）。
- TLS：证书热重载、ACME 自签/HTTP-01 路径不变（`tests/e2e_tls.sh`、`e2e_acme*.sh`）。
- 配置热重载：日志级别/输出、Runtime 字段、节点配置变更行为与错误回滚不变（`tests/e2e_config.sh`）。
- 停机：systemd `TimeoutStopSec` 必须大于 `drain_timeout_secs`，否则仍会被 systemd 强杀。
- 基准与 e2e 在 Windows 本地不作为验收依据（clippy/时间语义差异），以 Linux 构建机为准（`docs/benchmark-spec.md` §8）。
- 测试夹具遵守随机 UUID、TEST-ONLY、临时目录、测后即删；输出不得包含 Token/UUID/密码/订阅 URL。

## §5 需要用户决策的开放问题

| # | 决策 | 推荐默认 | 影响 |
|---|---|---|---|
| 1 | 是否默认开启 TCP keepalive | **开启，60 s / 15 s / 4 次**；可配 `tcp_keepalive_secs=0` 关闭 | 死链约 2 分钟内释放 permit；移动网络有少量探测流量 |
| 2 | DNS 缓存默认策略 | **开启，正 TTL 30 s、负 TTL 5 s、LRU 4096**，`dns_cache_ttl_secs=0` 可关 | 动态 DNS 切换最多延迟 30 s；失败即失效降低影响 |
| 3 | 日志非阻塞（可能丢弃） | **先只做限速；异步写暂不开启**（若开启：8192 行、lossy、保留 Reload） | 极端拥塞时可能丢日志换稳定性 |
| 4 | `tls_session_resumption` 是否默认开启 | **保持关闭**，仅修复票证复用 | 开启可省握手 CPU，但改变 TLS 行为，需客户端矩阵验证 |
| 5 | `max_connections` 默认是否调整 | **保持 4096**；文档按“~350 KiB/连接”建议小内存节点下调（如 1 GiB 内存建议 ≤1024） | 避免默认值变更引发容量行为变化 |
| 6 | 停机排水窗口 | **沿用 `drain_timeout_secs=10`** 作为 SIGTERM 排水上限 | 进程退出最多延迟 10 s，需同步 systemd 配置 |

以上 1、2、3、6 会改变生产默认行为，必须由用户确认后才可实施；4、5 保持现状即可通过。

## §6 未纳入项与理由

| 项 | 理由 |
|---|---|
| P2-1 加密泵 duplex/记录拆分 | 判定不成立：16384 是明文容量，Xray 写侧固定 8192；16640 是读侧密文边界；`write_all` 拆分不会死锁。仅可选补注释。 |
| P3-4 网关微分配 | 收益远低于 TLS/H2 转发成本；`BoxBody` 为常规写法；避免无证据的噪声改动。 |
| 网关 TLS 握手超时（新发现，非 19 项） | 建议随 P1-5 顺手补 5 s 超时（风险低）；若不做，也不影响本轮其余项。 |
| `0.2.3-rc1` 版本号 | 仅记录结论：下一候选应为 `0.2.4-rc1`；按约束本轮不改版本、不动 tag/Release。 |
| Node 级 `MaxConnections` 拆分（新发现） | 当前是全局上限且与节点数无关；是否需要按节点配额属产品决策，未在 19 项内，暂不设计。 |

**核实方法说明**：逐项阅读当前 `c5925a4` 源码与 `Cargo.lock`；上游事实来自 2026-12-04 检索的 Xray-core `main` 分支源码、docs.rs（tokio 1.54.1、tokio-util 0.7.20、tungstenite 0.30.0、rustls 0.23.x、socket2 0.6.5、tracing-appender 0.2.5、hickory-resolver 0.26.4）与 Go `net/http` 源码。所有行号均为当前仓库实际行号；未沿用旧基线行号。


