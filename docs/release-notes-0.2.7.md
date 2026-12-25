# v2node-rust v0.2.7

功能版本（2026-12-26）：实现 MClash 客户端多路径隧道的服务端部分（VLESS `command 3`，契约 `MClash/docs/multipath-server-contract.md`，FROZEN 2026-12-25）。不改变 command 1/2 与 UDP 行为，无新增配置项，现有 v0.2.6 配置与旧客户端可直接升级。

## 新增

- **VLESS command 3 多路径隧道**（`63e9da7`，`src/multipath.rs`）：一条逻辑 TCP 流跨最多 4 条独立 XHTTP stream-up lane 传输。
  - 全套帧：`HELLO` / `JOIN` / `ACCEPT` / `REJECT` / `DATA` / `ACK` / `PING` / `PONG` / `RST`（20 B 定长头，大端）；`target_hash` 为域分隔 SHA-256 前 8 字节。
  - 主 lane `HELLO` 建会话并建立唯一目标 TCP，附加 lane `JOIN` 绑定同一 `conn_id`；`ACCEPT`/`REJECT` 均先回 `[0,0]`；`REJECT` 1/3/4/5/6、`RST` 0/1/2/3 冻结语义；`HELLO` 连接目标失败直接 FIN 关闭 lane，不发 `REJECT`。
  - 上行乱序重组（按会话 `recv_window` 裁剪、重复丢弃）；下行按在途量跨 lane 均衡、累计 ACK、队头超时重传（RTO 300 ms–5 s，可换 lane）；`DATA(FIN)` 半关闭，FIN 后越界 DATA → `RST code=1`。
  - 回收：双向 FIN 排空、`RST`、最后 lane 关闭后 TTL 45 s、无进展 60 s（仅在途未确认/乱序 gap/半关闭态计时，完全空闲不误杀）、半关闭 TTL 120 s。
  - 配额：32 会话 / 256 MiB 预算（先到者 `REJECT code=5`，不抢占活跃会话）、每会话 ≤4 lane、`recv_window = min(客户端通告, 4 MiB)`、重传缓存 4 MiB；启动日志打印 `multipath session quota`；进程级计数与 `info`/`debug` 日志。**不新增配置项/HTTP 端点**。
- `src/vless.rs` 仅在命令分派新增 command 3 分支；command 1/2、未知命令（直接关闭不回字节）、UDP 与非 XHTTP 行为不变。

## 联调修复（与 MClash 客户端 63e9da7..99bb9c4 期间）

- `420f32b`：累计 ACK 锚点 RTO + 只重传队头未确认段；修复流水线发送大量虚假重传（srv85 单核 16 MiB 下载重传 600+ → 0–1，吞吐 4 → 9.4 MiB/s，且无慢轮）。
- `01f5ae6`：上行 DATA 接收裁剪上界改用会话 `recv_window`（契约 §4.3），而非随乱序动态收缩的 `ack_window()`；修复在途帧被丢弃导致的 0.2–0.6 MiB/s 慢轮（与客户端 `5a003af` 对称）。
- `fbe1682`：半关闭 TTL 随 DATA/ACK 进展刷新，120 s 只在无进展时触发（与客户端 `3c982d5` 对称）。
- `99bb9c4`：空闲会话在目标端新推数据（`on_target_data`）或目标 EOF（`on_target_eof`）时刷新 `last_progress`，修复空闲 >60 s 后目标推送被立即 `RST(3)` 的缺陷（与客户端 `8a7fdb1` 对称）。

## 实测（2026-12-25/26，与 MClash 客户端联调）

| 场景 | 结果 |
| --- | --- |
| 221 多核（32 vCPU）回环，L=4 单节点 | 16 MiB 下载中位 201.16 MiB/s（command 1 TLS 单连接 97.05，约 2.07×）；上传 177.68 vs 109.86（约 1.62×）；retrans 0 |
| 221 两入口 load-balance（L=2） | 186 / 181 MiB/s（约 1.9×） |
| srv85 单核回环，L=4 | 9.4 MiB/s，L=1/2/4 持平、无慢轮；**比 command 1 单连接（13–17 MiB/s）约慢 30%，单核 CPU 瓶颈** |
| 本地 Windows 回环 | 100 MiB 下载 SHA 一致（357 MiB/s，retrans 0）；10 MiB 回显逐字节一致；100 次 16 KiB 短连接 100/100；41 槽账本真实连接准入、30 并发 30/30、url-test/fallback 冒烟、GOAWAY/断 lane/全 lane 断开 35 s/49 s 超时回收 |
| 空闲后推送 | 本地空闲 135 s、221 空闲 125 s 后目标端首次推 256 KiB：完整、SHA 一致、`complete`，无 `RST(3)` |
| 真实 WAN（srv85 直连 `:32012` TLS 入口，隔离栈 fbe1682） | 100 MiB 下载 SHA-256 与目标端一致（`e45a46a2…a007`）、8.31 MiB/s、`data_retrans=2`、`complete`；10 MiB 上传正常；未触碰生产 |
| 回退兼容 | 旧服务端（command 3 被拒并关闭）首字节前静默回退 command 1 成功，二次命中负缓存；真实生产旧 v0.2.6 默认开启回归通过 |

> 单核/低算力节点部署注意：L 条 lane 共享同一 CPU，单核上多路径吞吐可能低于 command 1 单连接（约 −30%），多核节点才有聚合收益。

## 升级说明

- 无配置变更、无协议变更（仅新增 command 3 分支）；现有 0.2.6 配置与客户端可直接升级。
- 旧客户端不会发送 command 3，行为完全不变。
- 新客户端连接未升级的旧服务端时会收到连接关闭并自动回退 command 1（入口级负缓存），无需服务端配合。

## 验证

- 221 构建机（Linux，32 vCPU，`99bb9c4`）：`cargo fmt -- --check`、`cargo clippy --all-targets -- -D warnings` 通过；`cargo test` **194 passed / 0 failed / 1 ignored**（主二进制；multipath 18 项含契约 §6 验收与新增 3 个空闲进展回归）。
- 本机 Windows：`cargo fmt --check`、`cargo clippy --all-targets -- -D warnings` 通过；本地全量有 11 项与本改动无关的既有失败（config/node spool 等，改动前同样失败）。
- 以上联调结果来自 221 多核/单核回环栈、srv85 隔离压测栈（未动生产）与本地隔离栈；生产服务在发布前未变更。

## 制品校验

- 本版本提供 **linux-amd64（musl static-pie）**。
- 压缩包内容：`v2node-rust`、`gen_x25519`、`vless_probe`、`xhttp_gateway`、`config.example.json`。
- 实际 sha256 见 Release 资产 `SHA256SUMS` / 打包后补充于下方。

## 尚未覆盖

- 经真实 Cloudflare 前端的空闲 >130 s / GOAWAY / 429 边界（当前仅本地模拟；需将 command 3 源站部署在 CF 前端之后验证）。
- 多 CF 域名入口的 lane 分散与整入口失败回退（需多个指向 command 3 源站的 CF 入口域名；当前仅回环两入口与单节点/模拟验证）。
