# ADR: WebSocket Upgrade 能力令牌 v1

- 状态：Accepted
- 日期：2026-11-30
- 范围：客户端 → Cloudflare → v2node-rust 的 WebSocket Upgrade 入口
- 决策：P0 使用每节点独立 HMAC-SHA256 秘密，不引入每订阅/每设备 credential 体系

## 背景

当前节点在 WebSocket Upgrade 阶段只校验 path、Host、early data 和 XFF，随后即返回 101；VLESS Encryption 与 UUID 鉴权发生在 101 之后。未授权扫描器因此可以在没有 VLESS 凭据的情况下获得稳定的 101 响应。

能力令牌用于在返回 101 前证明请求来自持有该节点入口秘密的客户端。它不是 VLESS 用户身份认证，不替代 UUID，也不是加密层。

## 威胁模型

- 防御目标：提高未授权主动探测成本，消除“无 VLESS 凭据也可获得 101”的可观测差异。
- 不防御：Cloudflare 平台侧观察、合法订阅泄露、端点失陷、流量时序/包长分析、持有有效秘密者生成新请求。
- 每节点秘密泄露的影响范围：该节点全部入口；处置方式为整节点轮换。
- 单进程内存 nonce 表在进程重启后会丢失，重启前剩余 TTL 内存在有限重放窗口；P0 明确接受该残余风险，多实例前必须改为共享原子消费。

## 令牌格式

```text
X-Wxmuma-Capability: v1.<payload_b64url>.<mac_b64url>
```

- Base64URL 无填充。
- Header 只允许出现一次。
- 总长度不得超过 HTTP server 头部限制。

### Payload 二进制编码

所有整数使用大端序，所有长度均以字节为单位。

| 字段 | 编码 |
|---|---|
| version | `u8`，固定 1 |
| kid | `u8 len + bytes`，1..64 字节 |
| node_id | `u32` |
| method | `u8 len + bytes`，固定 `GET` |
| scheme | `u8 len + bytes`，固定 `wss` |
| normalized_host | `u16 len + bytes` |
| raw_request_target | `u16 len + bytes` |
| sec_websocket_key | `u8 len + bytes`，长度必须为 16 |
| iat | `i64`，Unix 秒 |
| exp | `i64`，Unix 秒 |
| nonce | `u8 len + bytes`，长度必须为 16 |

约束：

- `kid`、`method`、`scheme`、`normalized_host`、`raw_request_target` 不得包含 CR、LF、NUL。
- `normalized_host` 仅接受 ASCII DNS 名（IDN 使用 punycode）与可选端口；v1 拒绝 IP literal、用户信息、空白、逗号和多个 Host。
- 域名转小写，移除一个尾随点，移除默认端口 443；其他端口在 v1 拒绝。
- `raw_request_target` 必须是 origin-form，保留 path 与 query 的原始字节；不做百分号解码、点段合并或重复解码。
- `Sec-WebSocket-Key` 必须是合法 Base64，解码后恰好 16 字节。
- `exp > iat`，`exp - iat <= max_ttl`。
- nonce 为 CSPRNG 生成的 16 字节随机值。

### MAC 输入

```text
HMAC-SHA256(secret, "wxmuma-capability/v1\0" || ASCII("v1.<payload_b64url>"))
```

MAC 使用成熟密码学库，校验使用常量时间比较。

## 时间与 nonce

- 默认 TTL：300 秒。
- 默认时钟容忍：±120 秒。
- 服务端校验：
  - `iat <= now + skew`
  - `exp >= now - skew`
  - `exp - iat <= max_ttl`
- nonce 缓存至 `exp + skew`。
- nonce 键为 `node_id + nonce`，原子消费；并发重复请求只能有一个成功。
- nonce 表有最大容量；满时 fail-closed。
- 过期清理不得在握手热路径扫描整个表。
- `node_id` 使用面板下发的 canonical owner ID（`network_settings.capability.node_id`）；旧面板未提供时回退到配置节点 ID，保证独立子节点与父节点订阅身份一致。

## 验证顺序

1. Header 数量、大小与基本语法。
2. Host、path、method、Upgrade 头和 WebSocket Key 基础校验。
3. 查找 `kid` 对应秘密。
4. 严格解码 payload 与 MAC。
5. 比对请求绑定字段。
6. 时间窗口检查。
7. HMAC 常量时间比较。
8. nonce 原子消费。
9. 允许 Upgrade。

所有失败统一返回 `404 not found`，不返回可区分原因的状态码或正文。内部指标只记录固定枚举原因，不记录 token、secret、nonce 或完整 Host/path。

## 模式

- `off`：不校验，保持旧行为。
- `optional`：无令牌允许旧客户端；存在令牌时必须有效。
- `required`：必须提供有效令牌。

required 首版禁用 early data，避免将 `Sec-WebSocket-Protocol` 的 early data 纳入未定义的签名语义。

## 密钥生命周期

- 每节点独立 CSPRNG 32 字节秘密。
- `current/previous` 双密钥，重叠 24 小时。
- 订阅刷新后客户端切换到 current；节点同时验证 current 与 previous。
- 紧急撤销优先于 previous key 宽限期。

## 配置示意

```json
{
  "capability": {
    "mode": "off",
    "header": "X-Wxmuma-Capability",
    "max_ttl_sec": 300,
    "clock_skew_sec": 120,
    "current": { "kid": "k2026-01", "secret": "BASE64URL_32_BYTE_SECRET" },
    "previous": null
  }
}
```

秘密仅允许出现在经过认证的节点配置下发和自研客户端受控订阅通道中。通用 ClashMeta/Singbox 输出不得携带该秘密。

## 固定测试向量

秘密（Base64URL）：

```text
AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8
```

WebSocket Key（Base64）：

```text
AAECAwQFBgcICQoLDA0ODw==
```

Payload（Base64URL）：

```text
AQhrMjAyNi0wMQAAAAoDR0VUA3dzcwAPaGsyLmV4YW1wbGUuY29tAAwvY2RuLWFwaT94PTEQAAECAwQFBgcICQoLDA0ODwAAAABrDMkAAAAAAGsMyiwQ8PHy8_T19vf4-fr7_P3-_w
```

MAC（Base64URL）：

```text
W0UBcECv5kBsONuFMxaNjBGcensSx1ydRsFUCrba578
```

完整令牌：

```text
v1.AQhrMjAyNi0wMQAAAAoDR0VUA3dzcwAPaGsyLmV4YW1wbGUuY29tAAwvY2RuLWFwaT94PTEQAAECAwQFBgcICQoLDA0ODwAAAABrDMkAAAAAAGsMyiwQ8PHy8_T19vf4-fr7_P3-_w.W0UBcECv5kBsONuFMxaNjBGcensSx1ydRsFUCrba578
```

对应字段：

```text
version=1
kid=k2026-01
node_id=10
method=GET
scheme=wss
normalized_host=node-2.example.com
raw_request_target=/cdn-api?x=1
sec_websocket_key=000102030405060708090a0b0c0d0e0f
iat=1796000000
exp=1796000300
nonce=f0f1f2f3f4f5f6f7f8f9fafbfcfdfeff
```

## 验收

- Rust/PHP/测试工具对固定向量产生相同 payload 与 MAC。
- required 下，无令牌、错令牌、过期、篡改、重放、跨节点、跨 Host/path、改 WebSocket Key 均不得返回 101。
- 有效令牌继续通过现有 VLESS Encryption 与 UUID 鉴权。
- secret 不进入 profile、Debug、日志、崩溃转储和通用订阅。

## XHTTP 范围（2026-12-01）

- 能力令牌只适用于 WS；XHTTP 不使用 `X-Wxmuma-Capability`，不能把 `required` 模式直接迁移到 XHTTP。
- 私有 MClash 通道在支持 XHTTP 前不接收 XHTTP 节点；WS 的 ALPN/能力头不与 XHTTP 混用。
- XHTTP 的入口保护依赖 Cloudflare/TLS/路径隔离与客户端能力门控，详见 `ADR-xhttp-migration.md`。
