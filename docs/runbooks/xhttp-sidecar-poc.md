# XHTTP Sidecar PoC Runbook

## 前提

- 独立测试节点、独立域名、独立 path、独立测试用户。
- 不接入生产订阅。
- Xray-core 与 cloudflared 版本、SHA-256 已记录。
- Rust 节点的 WS + VLESS Encryption 基线已通过。

## 拓扑

```text
Xray Client → Cloudflare → Tunnel → 回环 Xray XHTTP Inbound
                                      → VLESS+WS → 回环 Rust 节点
```

## 启动前检查

1. 确认 sidecar 只绑定回环。
2. 确认 Cloudflare Tunnel origin 指向 sidecar 的实际 HTTP/HTTPS 端口。
3. 确认 Origin 只使用 H1/H2，不配置 H3 Origin。
4. 确认 Access/白名单已限制测试入口。
5. 确认 Rust 节点 WS 基线可用。
6. 确认流量只由 Rust 节点记账，sidecar 不上报面板。

## 测试顺序

1. 单测试用户、H1、Tunnel QUIC、packet-up。
2. 单测试用户、H2、Tunnel QUIC、stream-up。
3. 单测试用户、H3、Tunnel QUIC、packet-up。
4. Tunnel HTTP2 对照。
5. SSE/chunked/超时/GOAWAY/重连。
6. TCP、UDP、DNS、XUDP→UoT。
7. 多用户身份、真实 IP、撤销、限速、设备数、记账一致性。
8. 24 小时资源与 Session 清理。
9. 移动/联通弱网 A/B。

## 停止与回滚

1. 停止 Xray sidecar。
2. 将 Cloudflare Tunnel origin 切回 Rust WS 入口。
3. 清理测试路由、临时 credential 和监听端口。
4. 确认生产 WS 订阅与入口未受影响。
5. 归档配置、日志摘要、指标和失败原因。

## 禁止事项

- 不得为通过 PoC 关闭 Rust 节点 VLESS Encryption。
- 不得把 sidecar 监听暴露到公网。
- 不得在身份与记账未验证前得出生产性能结论。
- 不得用 Xray Client 的结果宣称 McloudClient 已支持 XHTTP/H3。
