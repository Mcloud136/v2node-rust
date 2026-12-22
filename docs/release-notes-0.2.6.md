# v2node-rust v0.2.6

数据面性能优化版本（2026-12-22）。在不改变协议与配置的前提下，消除加密流中转拷贝/任务，并修复无 AES-NI 节点上 XHTTP gateway 回环 TLS/H2 链路的软件 AES 瓶颈。版本号按正式 semver 推进为 `0.2.6`。

## 性能

- VLESS Encryption：`EncryptedStream<S>` 直接包装底层流，删除每连接 pump 后台任务与 `tokio::io::duplex(16384)` 中转；单次写合并上限 32 KiB；保留 `xor_mode=2` header XOR 与半关闭排空语义。
- `xhttp_gateway`：入站/上游连接 `TCP_NODELAY`；H2 服务端与客户端自适应窗口；仅无 AES-NI 主机优先 ChaCha20-Poly1305 并由服务端决定套件顺序，有 AES-NI 主机保持 rustls 默认 AES 顺序。

## 实测收益（srv85，1 vCPU QEMU，无 AES-NI，64 MiB 单连接）

- 直连 Xray → Rust：下载 28.3 → 31.0 MiB/s（+9.5%）；上传 22.4 → 22.8 MiB/s（噪声内）。
- gateway TLS/H2 路径：下载 8.2 → 18.8 MiB/s（+129%）；上传 6.5 → 17.4 MiB/s（+168%）。

## 算法对比

| 算法（ring，8 KiB 记录） | srv85（无 AES-NI） | HK1（Xeon Gold 5218，AES-NI） |
|---|---:|---:|
| AES-256-GCM | 37.1 MiB/s | 1017 MiB/s |
| ChaCha20-Poly1305 | 198.9 MiB/s | 545 MiB/s |

## 升级说明

- 无配置变更、无协议变更；现有 0.2.5 配置与客户端可直接升级。
- 无 AES-NI 节点上的 `xhttp_gateway` 若客户端不提供 ChaCha20 套件，会回退到 AES-GCM，功能不受影响。

## 验证

- Linux（221 构建机）：`cargo fmt --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace --lib --tests` **219 passed / 0 failed / 1 ignored**。
- srv85 与 HK1 隔离压测栈实测；两机生产服务与二进制未变更。
