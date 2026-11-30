# 能力令牌测试指南

## 单元测试

服务端：

- 固定向量与跨语言 payload/MAC 一致；
- Base64URL 无 padding 严格解码；
- Host 规范化；
- raw request-target 字节级绑定；
- WebSocket Key 16 字节校验；
- 时间窗与最大 TTL；
- nonce 并发原子消费；
- nonce 表容量 fail-closed；
- current/previous 轮换；
- 重复 Header、畸形令牌、未知 kid。

客户端：

- 固定向量生成；
- 最终 Request/Key 确定后签名；
- 每次重试生成新 Key/nonce/token；
- secret 不进入 Profile/Debug/Serialize；
- required 缺少 secret 时失败关闭。

## 集成测试

- required：无 token、错 token、过期、篡改、重放、跨节点、跨 Host/path、改 WebSocket Key 均无 101。
- required：有效 token + VLESS Encryption + UUID 成功。
- optional：旧客户端无 token 正常；新客户端有效 token 正常；无效 token 拒绝。
- off：行为与旧版本一致。
- 统一拒绝响应状态码、正文和关键头一致。
- 能力失败不创建 VLESS 会话、不增加流量计数。

## E2E

```bash
BIN=/opt/v2node-rust-target/debug tests/e2e_capability.sh
python3 tests/capability_token_reference.py
```

## 面板测试

- 节点配置 API 返回完整 secret。
- 通用 ClashMeta/Singbox 订阅不包含 secret。
- 自研客户端私有订阅包含 secret。
- 管理列表掩码。
- 节点 A token 不能读取节点 B 配置。
- 撤销与轮换。
- 订阅响应 `Cache-Control: no-store`。

## 灰度验收

- Node 1 required 负向测试通过。
- 观察 24 小时，合法连接无异常。
- 逐台 Node 3 → Node 10 → Node 30。
- 每台保存二进制哈希、配置快照、服务状态和回滚路径。

## 7 天 WS 基线

采集契约：

- 连续至少 7 天，从发布后首批真实用户开始计时；中断超过 1 天则重新计时。
- 覆盖移动/联通/电信、4G/5G/Wi-Fi、IPv4/IPv6；缺失维度保留 `unknown` 并在报告中注明，不得用 `unknown` 替代覆盖结论。
- 每日导出并保留原始 JSON；所有报告用同一工具链版本复算。
- 未满足跨度或覆盖时，不得据此给出迁移、性能或优化结论。

MClash 导出 JSON 可使用单个 `ConnectionMetricsSnapshot`、`{"records": [...]}` 或记录数组。每条记录至少包含 UTC 时间（MClash 使用 `timestamp_ms` 毫秒；也接受秒级 `timestamp` 或 ISO `recorded_at`）、`client_version`、`connect_result`，并按可得性包含 `access_network=wifi/cellular/ethernet/unknown`、`radio=4g/5g/unknown`、`carrier=mobile/unicom/telecom/unknown`、`address_family=ipv4/ipv6`、六阶段耗时、`ech_status` 与 `alpn`。

```bash
python3 script/ws_baseline_report.py mclash-ws-baseline.json
```

脚本输出总体与上述维度分组的 p50/p95/p99、失败率、ECH 和 ALPN 分布；检测到 `secret/token/capability/uuid/target/server/host/ssid/bssid/imsi/phone/latitude/longitude` 等键会拒绝输出，防止基线文件夹带敏感数据。无法自动识别运营商或制式时保留 `unknown`，不得为此新增权限或后台采集。
