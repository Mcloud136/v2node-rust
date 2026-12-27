# v2node-rust

> 当前发布：**v0.2.10**（2026-12-28） · [GitHub Release](https://github.com/Mcloud136/v2node-rust/releases/tag/v0.2.10)

基于 Rust 的 V2Board v2node 节点端，独立于 Go 版 `v2node` 仓库。节点在 Rust 内直接实现所需的 VLESS 服务端协议子集，不依赖、不调用 Go xray-core。

> 这不是完整 xray-core 的 Rust 移植。当前 M1 只实现 v2node 节点侧需要的协议与传输；REALITY、routes 等后续能力按需增量实现。

## 已实现（M1 / v0.2.4）

- VLESS over WebSocket，TCP 与 UDP 转发
- VLESS command 3 多路径隧道（v0.2.7 新增，v0.2.8 把 lane 上限调到 8 并缩短空闲回收 TTL，v0.2.9 新增发送端 Hedge 头部阻塞段竞速；MClash 客户端配套）：单条逻辑 TCP 流跨最多 8 条 XHTTP stream-up lane 聚合；旧客户端与未启用 command 3 的客户端不受影响，详见下文「多路径隧道（command 3）」
- XHTTP stream-up 入口与 `xhttp_gateway`：Xray 仅负责传输，Rust Bridge 负责鉴权、用户同步、限速与流量记账
- TLS 终止：`cert_mode` 支持 `none` / `file` / `self` / `remote` / `dns` / `http`，证书热重载、SNI 校验
- ACME：Let's Encrypt + Cloudflare，HTTP-01 与 DNS-01 签发并热加载
- VLESS Encryption：`mlkem768x25519plus`，`native` / `xorpub` / `random`，1-RTT
- 面板接口：config、user（msgpack/JSON）、alivelist、push、alive
- 用户热增删、限速、设备数、在线 IP、流量统计与失败重试语义
- 配置/日志热更新、listener 原位切换、PID 不变
- 私网/回环目标默认拦截，WS 头部/消息大小上限，连接总数上限
- WebSocket Upgrade 能力令牌：每节点独立 HMAC、Host/path/Key/时间/nonce 绑定、双密钥轮换、默认 `off`
- 稳定性：有界 SIGTERM 排水与停机 counters 冲洗、连接上限热调整、429/5xx 退避与重复 uid 聚合、DNS 正/负缓存与 Happy Eyeballs、WS 半关闭排水、Bridge 热更新、TCP keepalive

## 多路径隧道（command 3，v0.2.7 新增 / v0.2.8 上限修订 / v0.2.9 Hedge）

v0.2.7 在 VLESS 层新增 `command = 3`（`VLESS_CMD_MULTIPATH`），配合 MClash 客户端把**一条逻辑 TCP 流**拆到多条独立 XHTTP stream-up 连接（lane）上并行传输，用于单流吞吐聚合与单 lane 故障续传。v0.2.8 按 `MClash/docs/multipath-server-contract.md` 2026-12-26 修订把 per-session lane 上限 4→8、预留 8→10 MiB/会话（预算 256→320 MiB）、空闲会话最后 lane 关闭 TTL 45→5 s；v0.2.9 按契约 §4.7 在服务端 `SessionActor` 增加发送端 Hedge（头部阻塞段自适应竞速：队头段等待超过自适应阈值 H 后在另一条健康 lane 发同 offset DATA 副本，带每会话字节预算与胜率暂停）；帧格式与线上字节不变（仍 ver=1）。协议与行为以该契约（FROZEN）为准；服务端实现位于 `src/multipath.rs`，`src/vless.rs` 仅在命令分派处新增 command 3 分支，command 1/2 与 UDP 路径字节级不变。

### 能力

- **会话表**：源站进程内 `conn_id(16B) -> Session`；主 lane 发 `HELLO` 建会话并建立唯一到目标的 TCP 连接，附加 lane 发 `JOIN` 绑定同一 `conn_id`，`ACCEPT`/`REJECT` 均先回 2 字节 `[0,0]`。
- **帧层**：20 字节定长头 + 大端字段；`HELLO/JOIN/ACCEPT/REJECT/DATA/ACK/PING/PONG/RST`，`DATA(FIN)` 表示半关闭；`MAX_MP_PAYLOAD=65536`，默认 DATA 载荷 16 KiB。
- **数据面**：上行按 `offset` 乱序重组并裁剪（接受区间 `[deliver_offset, deliver_offset + recv_window)`），连续后写目标 TCP；下行按在途量均衡调度到健康 lane，累计 ACK 推进 `ack_offset`，超时仅重传队头未确认段（RTO 300 ms 起、指数退避上限 5 s，可换 lane）。
- **关闭与回收**：双向 FIN 排空；收到或发出 `RST`（0 正常取消 / 1 协议错 / 2 内部错 / 3 超时）；最后一条 lane 关闭后：会话**完全空闲**（无在途未确认数据、无乱序重组 gap、无待写目标字节、无 FIN/半关闭）→ **5 s** 回收，**有在途数据/乱序 gap/半关闭** → **45 s** 等 `JOIN` 重连/排空；无进展 60 s 仅在**有在途未确认数据 / 未交付乱序 gap / 半关闭态**时计时（完全空闲不误杀）；半关闭 TTL 120 s，且随剩余方向 DATA/ACK 进展或目标端新数据/EOF 刷新。空闲会话在目标端新推数据或 EOF 时会把本地进展计入，不会在空闲后被立即 RST(3)。
- **拒绝/重置码**（冻结）：`REJECT` 1 版本不支持、3 target 不一致、4 未知会话、5 配额/上限、6 属主不一致；`RST` 0 正常、1 协议错、2 内部错、3 超时。`HELLO` 建目标 TCP 失败直接 FIN 关闭 lane、不发 `REJECT`。

### 资源上限（默认，无新增配置项）

| 项 | 值 |
|---|---:|
| 每会话 lane 上限 | 8（主 lane 0 + 最多 7 条 JOIN；第 9 条 `REJECT code=5`） |
| 进程级会话上限 | 32 会话或 320 MiB 缓冲预算（32 × 10 MiB），先到者拒绝（`REJECT code=5`，不抢占活跃会话） |
| 每会话 `recv_window` | `min(客户端通告, 4 MiB)` |
| 每会话发送重传缓存 | 4 MiB |
| 每会话内存预留 | 10 MiB（`recv_window` 4 MiB + 重传缓存 4 MiB + 每 lane 预留 256 KiB × 8 = 2 MiB） |
| 无进展超时 / 半关闭 TTL | 60 s / 120 s |
| 最后 lane 关闭 TTL | 45 s（有在途数据/乱序 gap/半关闭，等 `JOIN`）/ 5 s（完全空闲） |

启动时日志会打印 `multipath session quota`（`max_sessions/max_lanes/recv_window/retrans_limit/memory_budget/last_lane_ttl/last_lane_idle_ttl`）；会话开始/关闭与 lane 增删为 `info`/`debug` 日志，进程级 `AtomicU64` 计数覆盖活跃会话/lane、HELLO/JOIN 成功、各 REJECT/RST code、重传、配额拒绝。**不新增配置文件字段或 HTTP 端点**。

### 限制与兼容

- 仅 **XHTTP stream-up**（GET 下行 + POST 上行）进入多路径；WS、packet-up、UDP 不进入 command 3。
- 同一 `conn_id` 的所有 lane 必须属于同一源站进程、同一 UUID 与逐字节相同的 target；跨源站不能 `JOIN`（`REJECT code=4/6`），这是设计边界。
- v1 仅 TCP 目标；一个会话一条目标 TCP 连接。
- **旧客户端连新服务端**：不会发 command 3，command 1/2 行为不变；**新客户端连旧服务端**：未知 command 3 直接关闭连接（不回字节），客户端自动回退 command 1 并做负缓存。
- 单核/低算力节点上 L 条 lane 共享同一 CPU，实测多路径吞吐可能低于 command 1 单连接（约 −30%），多核节点才有聚合收益；部署前请按节点核数评估。
- v0.2.10：Linux 构建改用 mimalloc 并启用立即归还（`mi_option_purge_delay=0`），出站 DATA 帧与重传缓存共享同一 `Bytes`（零拷贝）、目标读直接读入可复用缓冲、lane 读缓冲按协商载荷懒增长；帧格式/流控/调度保持不变。
- 验收覆盖、实测数字与尚未覆盖项（真实 Cloudflare 边界需源站部署在 CF 前端后验证）见 [v0.2.10 发布说明](docs/release-notes-0.2.10.md)、[v0.2.9 发布说明](docs/release-notes-0.2.9.md)、[v0.2.8 发布说明](docs/release-notes-0.2.8.md) 与 [v0.2.7 发布说明](docs/release-notes-0.2.7.md)。

## 性能对比

在同一节点、同一配置和同一入口下与 Go v0.4.6 实测：空载内存约 7.7–8.0 MiB（Go 版 55–64 MiB），16 并发 × 1 MiB 完成时间为 Go 版的约 78%–85%（快约 15%–22%），服务端 CPU 少约 30%–40%。单流吞吐和公网经 Cloudflare 的绝对值差异较小，受链路影响大。

上述对比基于 v0.1.0 数据；v0.2.3/v0.2.4 继续优化热路径、连接上限、停机与上报链路，最新验收见 [最终验收报告](docs/test-report-final.md)。完整测试方法、数据和边界见 [Rust 版与 Go 版性能对比](docs/performance-comparison.md)。

## 构建

需要 Rust 1.99（`Cargo.toml` 的 `rust-version`）。

```bash
cargo build --release
# 静态 musl 制品（生产推荐）
rustup target add x86_64-unknown-linux-musl
cargo build --release --target x86_64-unknown-linux-musl
```

制品路径：

```text
target/release/v2node-rust
target/x86_64-unknown-linux-musl/release/v2node-rust
```

## 安装与管理

默认路径与 Go 版兼容，但服务/命令带 `rust` 后缀，避免覆盖 Go 版：

| 项目 | 默认值 |
|---|---|
| 二进制 | `/usr/local/v2node/v2node-rust` |
| 配置 | `/etc/v2node-rust/config.json` |
| 服务 | `v2node-rust.service`（systemd）/ `v2node-rust`（OpenRC） |
| 管理命令 | `/usr/bin/v2node-rust` |

### 从源码/本地二进制安装

```bash
sudo bash script/install.sh --local /path/to/v2node-rust \
  --api-host https://panel.example.com/ \
  --node-id 1 \
  --api-key 'CHANGE_ME'
```

`--local` 可以是二进制文件，也可以是包含 `v2node-rust`、`gen_x25519`、`vless_probe` 的目录。安装脚本会保留现有配置，备份旧二进制为 `.old-*`。

### 从一开始安装（GitHub Release）

发布资产命名约定：

```text
v2node-rust-linux-amd64.tar.gz
v2node-rust-linux-arm64.tar.gz
```

> 当前 v0.2.10 Release 仅提供 **linux-amd64**；arm64 资产暂未提供（后续按需）。

压缩包内至少包含 `v2node-rust`，可附带 `gen_x25519`、`vless_probe`、`xhttp_gateway`、`config.example.json`。版本号策略：功能/优化发布使用正式语义版本号（如 `0.2.10`）；`-rc` 仅用于漏洞/缺陷修复候选。本地打包示例：

```bash
mkdir -p dist
cp config.example.json target/x86_64-unknown-linux-musl/release/
tar -czf dist/v2node-rust-linux-amd64.tar.gz \
  -C target/x86_64-unknown-linux-musl/release \
  v2node-rust gen_x25519 vless_probe xhttp_gateway config.example.json
```

```bash
# 默认仓库是 Mcloud136/v2node-rust；如你的仓库不同请设置
export V2NODE_RUST_REPO=owner/v2node-rust
sudo -E bash script/install.sh   # 最新版
sudo -E bash script/install.sh 0.2.10
```

若 GitHub 不可达，直接用 `--local` 安装已上传的构建产物。

### 管理命令

```bash
v2node-rust              # 管理菜单
v2node-rust install      # 安装（透传 install.sh 参数）
v2node-rust update       # 更新到最新版
v2node-rust update 0.2.10 # 更新到指定版本
v2node-rust start|stop|restart|status
v2node-rust enable|disable
v2node-rust log
v2node-rust config
v2node-rust generate
v2node-rust x25519
v2node-rust version
v2node-rust update_shell
v2node-rust uninstall
```

首次安装未提供 `--api-host/--node-id/--api-key` 时会交互提示生成配置；配置权限为 `600`。

> 同一面板节点不要同时运行 Go 版和 Rust 版（会重复上报流量/在线数据）。安装脚本检测到 Go 版 `v2node` 正在运行时会警告。

## 配置

字段以 `config.example.json` 为准，默认配置路径为 `/etc/v2node-rust/config.json`（目录 700、文件 600）；从 Go 版迁移时可先复制原配置到该路径，或通过 `V2NODE_RUST_CONFIG` / `--config` 指定其他位置。

关键字段：

| 字段 | 默认值 | 说明 |
|---|---|---|
| `Runtime.MaxConnections` | 4096 | 进程级连接上限，所有 listener 共享。热更新立即限制新接入；已有连接不强制断开，释放后容量收敛到新上限；`0` 为不限制 |
| `Runtime.ListenBacklog` | 4096 | `listen(2)` 的 accept 队列长度，范围 128–65535，应不大于内核 `somaxconn` |
| `Runtime.AllowPrivateTargets` | false | 是否允许转发到私网/回环目标，默认拦截 |
| `Runtime.VlessHandshakeTimeoutSecs` | 10 | VLESS 握手超时 |
| `Runtime.PanelRetryBackoffMs` | 200 | 面板请求重试间隔 |
| `Runtime.PushIdempotency` | false | 流量推送批次幂等；需面板支持 `X-V2Node-Batch-Id` 去重 |
| `Runtime.TrafficSpoolPath` | 空 | 流量上报 spool 路径；设置后未送达批次会落盘并在重启后重放，建议 `/var/lib/v2node-rust/traffic.spool` |
| `Runtime.RelayBufferSize` | 32768 | 数据面 relay 与 WS 桥接缓冲。注意：VLESS Encryption 记录层 pump 使用独立的 16384 字节缓冲，不受此字段影响 |
| `Runtime.DrainTimeoutSecs` | 10 | 停机排空上限：SIGTERM 后最长等待该值（另加约 2 秒收尾余量，需系统 `TimeoutStopSec` 大于该值）；同时作为 UDP 下行单次写入与成功响应写入的超时。停机强制取消会话后会把仍在内存的 per-user counters 冲洗进上报/spool（`kill -9` 仍可能丢最后一窗） |
| `Runtime.TcpKeepaliveSecs` | 60 | 接受连接的 TCP keepalive 空闲时间（间隔 15s、4 次探测）；`0` 关闭。用于在约 2 分钟内释放死链占用的连接 permit |
| `Runtime.DnsCacheTtlSecs` | 30 | VLESS 目标的进程内 DNS 正缓存 TTL（负缓存 5s、LRU 4096）；`0` 关闭。连接失败会立即失效对应域名 |
| `Runtime.TlsSessionResumption` | false | TLS 会话恢复总开关：开启时同时启用 TLS 1.3 session ticket 与 TLS 1.2 session-id 缓存（重连可免完整握手）；关闭时两者都禁用。仅在节点自己终止 TLS 时有效；`cert_mode=none`（由 Cloudflare 终止 TLS）时无作用。开启后 ticket 密钥每节点独立、12 小时自动轮换 |
| `Acme.DirectoryUrl` | LE staging | 生产必须显式改为 `https://acme-v02.api.letsencrypt.org/directory` |
| `Acme.Http01Bind` | `0.0.0.0:80` | HTTP-01 挑战端口，需公网可达 |
| `Acme.DnsEnv` | 空 | Cloudflare 凭据，形如 `{"CLOUDFLARE_DNS_API_TOKEN":"..."}`；面板下发的 `tls_settings.dns_env` 使用 `KEY=VALUE,KEY=VALUE`，会覆盖同名全局值 |

每连接稳态缓冲估算（默认值）：两个 relay 方向各 32 KiB、WS 内部读写缓冲显式 16 KiB（读缓冲与每帧读块）另加 32 KiB duplex 转发缓冲，约 **128–160 KiB/连接**（不含内核 socket 缓冲与 TLS 记录缓冲；加密泵另有固定 16 KiB 级缓冲）。按 `MaxConnections=4096` 估算，最坏约 **0.5–0.7 GiB** 用户态缓冲，小内存节点应下调 `MaxConnections`（如 1 GiB 内存建议不超过 1024）。启动日志 `connection buffer capacity estimate` 会输出当前估算。

能力令牌由面板写入 `network_settings.capability`，支持 `off` / `optional` / `required`，默认 `off`。`required` 在 WebSocket 101 前校验每节点 HMAC 令牌，失败统一返回 404；`optional` 保持旧客户端兼容并校验已提供的令牌。协议、轮换、观测与灰度步骤见 [能力令牌 ADR](docs/adr/ADR-capability-token.md) 和 [灰度 Runbook](docs/runbooks/capability-rollout.md)；客户端秘密存储边界见 [秘密存储 ADR](docs/adr/ADR-capability-secret-storage.md)，节点控制面每节点 token 见 [节点 API 鉴权 ADR](docs/adr/ADR-node-api-auth.md)。

`tls_settings.cert_mode` 的取值与证书来源：

| cert_mode | 证书来源 | 备注 |
|---|---|---|
| `none` | 不启用 TLS | 通常由 Cloudflare / cloudflared 终止 |
| `file` | `cert_file` / `key_file` | 本地文件，支持热重载 |
| `self` | 自动生成自签证书 | 测试用 |
| `remote` | 面板下发的 `tls_cert` / `tls_key` | 写入本地文件后加载 |
| `dns` | ACME DNS-01（Cloudflare） | 需 `provider` 与 DNS 凭据 |
| `http` | ACME HTTP-01 | 需 `Http01Bind` 公网可达 |

> 凭据只放在配置文件或环境变量中，不要提交到仓库或粘贴到聊天。

## 质量检查

```bash
make quality            # = fmt-check + lint + test，提交前必须全绿
```

等价于手动执行：

```bash
cargo fmt -- --check
cargo clippy --all-targets -- -D warnings
cargo test
```

其他入口：

| 命令 | 用途 |
|---|---|
| `make fmt` | 就地格式化 |
| `make lint-strict` | pedantic + nursery 全量报告（**不阻断**，用于逐条收敛） |
| `make check` | 仅类型检查，最快反馈 |
| `make test` | 单元测试 |

配置来源：`rustfmt.toml`（强制 LF，避免 Windows 写回 CRLF）、`clippy.toml`（复杂度/行数/参数阈值）、`Cargo.toml` 的 `[lints]`（`unsafe_code`、`unused_must_use`、`dbg_macro`、`todo`、`unimplemented`、`mem_forget` 为 deny）。
`GitHub Actions` 的 `.github/workflows/rust.yml` 跑同一套硬门禁，另有 `strict-report` 作业输出严格模式报告但不阻断。

严格模式基线随工具链版本变化，**引用时必须带工具链版本与计数口径**：clippy 0.1.99（Windows 本机）**127 条**（生产区 90 / 测试区 20 / benches+examples+tests 17，2026-11-14 干净口径）。计数须排除 `generated` 汇总行与增量编译锁文件噪声，方法见 [完善推进计划](docs/improvement-plan.md) §1.4。已收敛并锁定为 `deny` 的两批：`ignored_unit_patterns`（78 处）、`manual_let_else`（9 处）；剩余集中在 `cast_possible_truncation`、`cast_precision_loss`、`cast_possible_wrap`、`missing_const_for_fn`、`unreadable_literal`。收敛目标只针对生产区，计划见 [完善推进计划](docs/improvement-plan.md) 的 B5c。

实机 E2E 在 Linux 构建机运行，需要 `vless_probe` 与 Python mock 面板：

```bash
export BIN=/path/to/build/debug
bash tests/e2e.sh
bash tests/e2e_tls.sh
bash tests/e2e_limits.sh
bash tests/e2e_config.sh
bash tests/e2e_report.sh
bash tests/e2e_encryption.sh
bash tests/e2e_acme.sh
bash tests/interop_xray.sh
bash tests/e2e_resilience.sh   # 429 退避 / SIGTERM 排水 / WS 半关闭 / DNS 竞速（root 可选）
bash tests/xhttp_gateway_e2e.sh
bash tests/xhttp_loopback_smoke.sh   # 默认 UDP 为已知 No-Go；TCP 用 SKIP_UDP=1
bash tests/xhttp_two_user.sh
bash tests/xhttp_scale.sh
bash tests/xhttp_real_ip.sh
```

真实 Let's Encrypt + Cloudflare 验证（不使用 Pebble / mock，需测试专用域名与 API Token）：

```bash
export CLOUDFLARE_DNS_API_TOKEN=...      # Zone:DNS Edit，勿写入仓库
export ACME_DNS_DOMAIN=acme-dns.example.com
export ACME_HTTP_DOMAIN=acme-http.example.com  # DNS-only A 记录指向本机公网 IP
export BIN_DIR=/usr/local/v2node
bash tests/e2e_acme_real.sh --preflight-only
bash tests/e2e_acme_real.sh
```

## 文档

- [v0.2.10 发布说明](docs/release-notes-0.2.10.md)（多路径内存效率：零拷贝帧/读 + Linux mimalloc 立即归还）
- [v0.2.9 发布说明](docs/release-notes-0.2.9.md)（发送端 Hedge 头部阻塞段自适应竞速）
- [v0.2.8 发布说明](docs/release-notes-0.2.8.md)（多路径 lane 上限 8、10 MiB/会话预留、空闲最后 lane 5 s TTL）
- [v0.2.7 发布说明](docs/release-notes-0.2.7.md)（VLESS command 3 多路径隧道）
- [完善推进计划](docs/improvement-plan.md)（当前进度载体）
- [2026-12-04 内核优化与稳定性方案](docs/optimization-plan-2026-12-04.md)
- [最终验收报告](docs/test-report-final.md)
- [Rust 版与 Go 版性能对比](docs/performance-comparison.md)
- [VLESS Encryption 生产配置](docs/vless-encryption-prod.md)
- [M1 阶段完成情况（历史归档）](docs/m1-completion-plan.md)
- [跨语言性能基准规范](docs/benchmark-spec.md)

自研客户端已独立为单独仓库（MClash），其设计与交接文档随客户端仓库维护，不在本仓库。

## 说明

- 本仓库是独立的 Rust 版；Go 版和它的 git 历史保留在原 `v2node` 仓库。
- 完整 xray-core 的 Rust 重写不在本项目范围内；当前实现只覆盖 v2node 节点所需的服务端子集。
- 许可证见 `LICENSE`。
