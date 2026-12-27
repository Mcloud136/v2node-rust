# v2node-rust v0.2.10

多路径内存效率优化版本（2026-12-28）：服务端 command 3（VLESS multipath）数据路径改为零拷贝出站帧、零拷贝目标端读入、按需增长的 lane 读缓冲，并在 Linux 构建启用 mimalloc（空闲即归还）；不改变线格式（仍 `ver=1`）、流控、调度、资源上限、配置字段与 command 1/2/UDP 行为，v0.2.9 配置与客户端可直接升级。

## 变更

- **零拷贝出站帧**（`src/multipath.rs`，`6e5b645`）：lane 出站通道改为 `OutFrame`；DATA 帧与 Hedge 副本直接引用会话重传缓存里的同一 `Bytes` 分配（不再每帧复制 20 B 头 + payload），`lane_writer` 用栈上帧头 + vectored I/O 写出（不支持 vectored 的写端顺序回退）；ACK/PONG/RST 走预编码控制帧。
- **零拷贝目标读**：目标 TCP 读入可复用 `BytesMut` 后 `freeze` 为 `OutSegment.data`（去掉每帧 16 KiB 栈缓冲拷贝）。
- **lane 读缓冲按需增长**：初始 `20 + 16 KiB`（协商 DATA 载荷），收到大帧头时按声明长度扩容到 64 KiB 上限，8 lane 会话基线缓冲由 512 KiB 降至 256 KiB 左右。
- **调度路径去堆分配**：`try_send_data`/`send_ack_now` 用固定栈数组选 lane。
- **Linux mimalloc**（`bd9ac0b`，`Cargo.toml`/`src/main.rs`）：Linux 构建以 `mimalloc 3.7.3` 作为全局分配器并设置 `mi_option_purge_delay=0`，空闲后把已释放页归还操作系统，解决 musl 分配器高水位滞留；Windows 构建不变（不引入 mimalloc）。

## 实测（2026-12-27/28，srv85 隔离栈 1 vCPU，不触碰生产）

| 版本 | 16×4×16 MiB 并发 soak 峰值 RSS | soak 后空闲 RSS | 顺序 10×16 MiB 下载 / 上传中位 | 16 MiB echo SHA-256 |
|---|---:|---:|---:|---|
| v0.2.9 基线（musl） | 64.9 MB | 63.5 MB | 7.65 / 8.65 MiB/s | 一致 |
| + 零拷贝（musl） | 51.2 MB | 51.9 MB | 7.66 / 8.90 MiB/s | 一致 |
| v0.2.10 形态（零拷贝 + mimalloc 立即归还） | 49.8–59.8 MB | **15.1–15.9 MB** | **8.08 / 9.38 MiB/s** | 一致 |

- 并发 soak 每轮 16/16 成功、所有会话 `reason="complete"`（86/86），无 ERROR/panic。
- 系统侧配套（非版本内容，已在四节点实施）：rsyslog 丢弃 `cloudflared` 的 `context canceled` 期望性噪声日志（其余错误保留）、journald `SystemMaxUse=32M/SystemMaxFileSize=8M`、清理旧轮转日志与 `/tmp` 残留（四节点 `journald` 磁盘 25–32 MB、`/var/log` 72–221 MB）。

## 升级说明

- 无配置变更、无协议字节变更；现有 v0.2.9 配置、客户端与旧客户端可直接升级。
- Linux 二进制因 mimalloc 增大约 0.4 MB；Windows 构建不链接 mimalloc。
- 单核节点（如 srv85）顺序吞吐与空闲 RSS 均有改善；多核节点多路径吞吐受益更明显。

## 验证

- 本机 Windows：`cargo fmt --check`、`cargo clippy --all-targets -- -D warnings` 通过；`cargo test --offline --bin v2node-rust multipath::` **35 passed / 0 failed**（v0.2.9 为 30，+5 项零拷贝/vectored/缓冲测试）；`cargo test --offline --bin v2node-rust` 另有 11 项 config/node spool 因本机 `%TEMP%` ACL 的既有失败（与本次无关）。
- 221 构建机 Linux 原生门禁（VPN 恢复后补跑，2026-12-28）：`cargo fmt -- --check`、`cargo clippy --all-targets -- -D warnings` 通过；`cargo test` **211 passed / 0 failed / 1 ignored**（主二进制，lib 17、xhttp_gateway 5 等全绿）；`cargo build --release --target x86_64-unknown-linux-musl -j 32` 成功（221 制品 sha256 `983211f3…`，与 Release 制品 `834f0fde…` 为不同构建机产物，行为一致，线上使用 Release 制品）。
- Linux Release 制品由本机 `cargo zigbuild`（zig 0.17.1，musl，`RUSTFLAGS="-C relocation-model=pie -C link-arg=-static-pie -C link-arg=-pie"`）交叉构建，ELF 校验 static-pie、无 PT_INTERP，并在 srv85（x86_64 Linux 5.4）实机运行 `--version` 与全部测试。
- srv85 生产服务与二进制在发布前保持 v0.2.9 未变更。

## 制品校验

- 本版本提供 **linux-amd64（musl static-pie）**。
- 压缩包内容：`v2node-rust`、`gen_x25519`、`vless_probe`、`xhttp_gateway`、`config.example.json`。
- `v2node-rust-linux-amd64.tar.gz` SHA-256：`586a32740ae72800a6509e9db57c908862d3845c2152a13ba8c09a936595148e`
- `v2node-rust` SHA-256：`834f0fde5df30b4d521ac18e9586db7ad81ede93c77cae0dac38135784478542`
- 压缩包内其余：`gen_x25519` `11ec1ff3…`、`vless_probe` `2d47f56c…`、`xhttp_gateway` `8e36359d…`、`config.example.json` `9b80cf00…`（与 v0.2.9 相同）。
- 二进制 `--version`：`v2node-rust 0.2.10`。

## 尚未覆盖

- 四节点生产灰度上线与线上观察。
- 真实 Cloudflare 前端边界的空闲 >130 s / GOAWAY / 429 与多 CF 域名入口 lane 分散/整入口回退（同 v0.2.7–v0.2.9）。
