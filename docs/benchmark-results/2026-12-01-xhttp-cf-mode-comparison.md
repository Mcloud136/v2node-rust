# XHTTP packet-up vs stream-up：HK/CF 全链路基准（2026-12-01）

## 环境

| 项 | 值 |
|---|---|
| 测试节点 | HK Node 10 / hk2（临时回环端口，不改生产配置） |
| 客户端 | Clash Verge 捆绑 Mihomo v1.19.33（Windows amd64） |
| 客户端链路 | Mihomo → Cloudflare 命名 Tunnel → Xray 26.11.9 → Rust WS Bridge（生产二进制 `63946f9d…`）→ 目标 |
| Tunnel | `protocol: auto`，实际 `protocol=quic`，边缘 location `hkg10` |
| 回源 | HTTPS/H2：Xray TLS ALPN h2 + `originRequest.http2Origin: true`（测试自签证书，`noTLSVerify: true`） |
| 加密 | 客户端 `mlkem768x25519plus.native.0rtt`；Xray→Rust 第二跳同样启用 |
| 记账 | mock 面板；Rust 唯一计费点，观察到 `UniProxy/push` 增量 |
| 样本 | 同一 Tunnel、同一 HK 节点，切换 Xray inbound/Mihomo xhttp mode |

## 结果

| 指标 | packet-up | stream-up | 相对 |
|---|---|---|---|
| 小请求 TTFB P50 / P95（20 次） | 1.923s / 2.159s | 1.819s / 2.077s | stream 略优（约 -4% P95） |
| 10MB 下载吞吐（3 次中位数） | 0.738 MB/s | 0.718 MB/s | packet 略优（约 +2.8%） |
| 5MB 上传吞吐（3 次中位数） | 0.303 MB/s | 0.558 MB/s | stream 明显优（约 +84%） |
| 10 并发 × 100KB | 10/10 成功；P50 2.739s；max 5.043s | 10/10 成功；P50 2.271s；max 2.584s | stream 更稳（max 约 -49%） |
| 下载期资源（Xray/Rust/cloudflared） | CPU 9.6% / 3.6% / 12.5%；RSS 37.7 / 7.3 / 45.6 MB | CPU 10.0% / 4.5% / 13.4%；RSS 38.8 / 7.5 / 46.3 MB | stream 略高（约 +1–2 个百分点 CPU） |

补充：10MB 下载原始耗时 packet 13.55–13.66s，stream 13.79–14.14s；两组并发均无失败。上传目标为 `speed.cloudflare.com/__up`，返回 0 字节属正常。

## 结论

- **stream-up 在 HK + CF 命名 Tunnel + H2 回源 + Mihomo 的完整用户链路可用**：GET/POST、10MB 下载、5MB 上传、10 并发均成功，Rust Bridge 正常鉴权与记账。
- **H1 回源下 stream-up 不可用**（先前 30s 无数据超时）；H2 回源是决定变量，QUIC/HTTP2 隧道 transport 不是。
- packet-up 与 stream-up 的下载吞吐接近；stream-up 在上传和并发长请求上明显更好，代价是 Xray/Rust/cloudflared 资源略高。
- **2026-12-01 用户拍板：以 stream-up + H2 回源作为主路线**；packet-up 保留为实验/兼容模式。生产启用需独立的 H2 回源 path/节点、真实证书（不得 `noTLSVerify`），并重测 Access/WAF/Cache Bypass 与长稳。
- 本基准未覆盖：30 分钟以上长连接、100MB 级大请求体、CF Access/WAF/Cache Bypass、多节点/多地域；结论仅代表本次 HK/CF/单客户端路径。
- 测试结束后临时 DNS、Tunnel、源站、mock 面板与客户端配置已删除；生产 4 条 Tunnel 和节点服务未改动。
