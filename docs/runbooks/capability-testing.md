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
