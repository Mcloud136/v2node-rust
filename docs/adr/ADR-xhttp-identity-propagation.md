# ADR：XHTTP Sidecar 的多用户身份、真实 IP 与记账传播

- 状态：Superseded（2026-12-01 真实 IP 采用 `ADR-xhttp-real-ip.md` 的 Xray fallback + PROXY v2；本 ADR 的元数据网关/HMAC 保留为未来选项）
- 日期：2026-11-30
- 范围：Xray XHTTP/H3 sidecar 到 Rust VLESS 入站之间的可信元数据
- 关联：`ADR-xhttp-poc.md`、`ADR-xhttp-real-ip.md`、`docs/benchmark-results/2026-11-30-xhttp-loopback-poc.md`

## 背景

回环 PoC 已证明单用户 XHTTP TCP 可以经 Xray 转译为 Rust 支持的 VLESS+WS，但存在两个结构性问题：

1. Xray inbound 已完成客户端 UUID 鉴权，Rust 只能看到 sidecar 第二段 VLESS 的 UUID；共享 UUID 会破坏配额、设备数、限速与撤销语义。
2. Xray 的 HTTP transport 支持静态自定义头，但没有把原始连接 IP 动态注入 WS outbound 的内置能力；Rust 当前只能看到 sidecar 回环 IP。

此外，三种 XHTTP 模式的 UDP 均进入 Xray mux/XUDP，Rust 当前不支持该封装，已在第一阶段 PoC 中失败关闭。

## 目标

- 保留原始用户身份，不在 sidecar 与 Rust 之间共享业务 UUID。
- 传递可信的真实客户端 IP，且不能被公网客户端伪造。
- Rust 保持唯一流量记账、设备数、限速与撤销判定点。
- sidecar 不向面板重复上报业务流量。
- 身份、IP、UDP 任一门槛未通过时，不进入 Cloudflare/H3 性能测试或生产迁移评审。

## 方案比较

| 方案 | 原始 UUID | 真实 IP | 配置复杂度 | 撤销一致性 | 结论 |
|---|---|---|---|---|---|
| A. 纯 Xray 每用户 outbound | 可保留 | 不可动态保留 | O(N) outbound + O(N) 路由规则 | 两侧用户表需同步 | 仅适合单用户/小规模 PoC |
| B. 轻量 sidecar 元数据网关 | 可保留 | 可从 Cloudflare 头提取并签名 | O(1) 网关规则，O(N) 用户快照 | 网关与 Rust 共用面板快照 | **生产候选方案** |
| C. 共享 sidecar UUID | 丢失 | 丢失 | 最低 | 不可接受 | 明确拒绝 |

### 方案 A：纯 Xray 每用户 outbound

Xray 路由支持按已鉴权 inbound 用户的 `user`（内部 `user_email`）匹配，并将连接导向不同 outbound tag。每个 outbound 可配置静态 WS header，例如：

```json
{
  "type": "field",
  "user": ["user-42"],
  "outboundTag": "rust-user-42"
}
```

`rust-user-42` 的 `wsSettings.headers` 可携带原始 UUID 或稳定用户 ID。该方案无需修改 Xray，但：

- 每个用户需要独立 outbound 与路由项，配置和热更新复杂度为 O(N)；
- 每用户 outbound 仍难以动态注入真实来源 IP；
- 用户撤销必须在 Xray inbound、outbound 路由和 Rust 三处一致生效；
- 只适合 PoC 或很小规模，不作为生产终态。

### 方案 B：轻量 sidecar 元数据网关（推荐）

在 Xray XHTTP inbound 前增加一个受限 HTTP 网关，或使用能读取连接元数据的 sidecar 进程：

```text
客户端
  -> Cloudflare Access / 测试白名单
  -> 元数据网关（提取 CF-Connecting-IP、签发身份断言）
  -> 回环 Xray XHTTP inbound
  -> Xray VLESS+WS outbound
  -> 回环 Rust VLESS 入站（验证身份断言）
```

网关职责：

1. 只监听回环或受控内网，公网请求必须经过 Cloudflare Access/白名单。
2. 从可信 Cloudflare 头提取真实 IP；缺失或非法时拒绝，不使用 socket peer 冒充真实 IP。
3. 从 Xray 已鉴权用户或独立会话表取得原始用户 ID/UUID。
4. 对身份断言签名，注入 second-hop WS header。
5. 不读取业务载荷，不统计业务流量，不向面板上报。

Rust 职责：

1. 仅在 listener 为回环/受控 sidecar 模式时接受身份头。
2. 校验版本、node_id、user_id、UUID、source_ip、签发时间、nonce 与 HMAC。
3. 身份断言中的 UUID 必须出现在面板下发的用户表中，否则拒绝。
4. 流量、设备数、限速、在线 IP 与撤销仍由 Rust 判定和上报。
5. 身份断言只解决“第二跳是谁”，不替代 VLESS UUID 鉴权；两层都必须通过。

## 身份断言 v1（预设计）

建议 Header：`X-Wxmuma-Sidecar-Identity`，格式与 capability token 一样采用长度前缀二进制 payload + HMAC-SHA256，但使用独立域与独立密钥：

```text
version
node_id
user_id
original_uuid
source_ip
issued_at
expires_at
nonce
```

HMAC 输入：

```text
"wxmuma-sidecar-identity/v1\0" || ASCII("v1.<payload_b64url>")
```

约束：

- 密钥与 WS capability secret、面板 API token、TLS ticket key 完全分离。
- TTL 建议 30 秒，时钟偏差 ±30 秒；每次新连接重新签发。
- nonce 在 Rust 内原子消费，表满失败关闭。
- source_ip 仅接受规范化 IP，不接受任意字符串。
- Rust 必须校验断言 UUID 与用户表 UUID 一致，不能仅信任 user_id。
- 断言不包含订阅 URL、token、设备 ID 或其他高基数字段。

## 真实 IP 与 Cloudflare 信任边界

- Cloudflare Access 之后，`CF-Connecting-IP` 是候选真实 IP 来源，但必须确认 Tunnel/Origin 没有保留客户端伪造的同名头。
- 网关不得直接信任公网请求中的 `X-Forwarded-For` 或 `Forwarded`。
- 若无法证明 Cloudflare 头未被覆盖，则应使用 Cloudflare Access 的已验证身份或独立可信代理链，而不是基于头猜测。
- Rust 只接受来自回环/受控 sidecar 的签名断言；公网直连 Rust 时忽略或拒绝该头。

## 记账与撤销一致性

- Rust 是唯一业务记账点；Xray stats 与 sidecar 计数只用于 PoC 对账，不进入生产计费。
- 面板用户快照同时下发 Rust 与 sidecar；两边使用相同版本号。
- 撤销流程先使 sidecar 拒绝新会话，再使 Rust 删除用户；已建立连接按现有断开策略处理。
- PoC 必须验证：撤销后新连接失败、旧连接按策略终止、流量不会重复计入、设备数不会双计。
- 若 sidecar 与 Rust 用户快照版本不一致，sidecar 应失败关闭，而不是回退到共享 UUID。

## UDP 硬门槛

当前回环结果已经证明 Xray XHTTP UDP 走 mux/XUDP，Rust 返回 `unsupported VLESS address type 0`。在以下任一实现完成前，UDP 门槛不得标记通过：

1. sidecar 将 XUDP/mux 解复用为 Rust 原生 VLESS UDP command=2；或
2. Rust 增加受限 mux/XUDP 适配层，并保持按原始身份计费与设备限制。

只验证 TCP 成功不能代表 XHTTP 可替代现有 WS。

## 验收矩阵

| 场景 | 预期 |
|---|---|
| 单用户 TCP | 原 UUID 与真实 IP 到达 Rust，流量只记一次 |
| 多用户并发 | 每个连接绑定正确用户，不共享 UUID |
| 伪造身份头 | 签名/绑定失败，Rust 拒绝 |
| 伪造 CF-Connecting-IP | 网关拒绝或使用 Cloudflare Access 已验证值 |
| nonce 重放 | 第二次失败 |
| 用户撤销 | sidecar 与 Rust 新连接均失败 |
| UDP | 原生 command=2 或受限 mux 适配成功，且计费不重复 |
| sidecar 重启 | 不改变 Rust 已建立连接；新连接使用新快照 |
| 身份快照版本不一致 | 失败关闭 |

## 决策

- 拒绝共享 UUID 方案。
- 纯 Xray 每用户 outbound 仅用于单用户/小规模 PoC。
- 生产候选采用轻量元数据网关 + 独立 HMAC 身份断言 + Rust 唯一记账。
- 当前 P2 保持 **No-Go**，直到身份、真实 IP、撤销一致性、UDP 和唯一记账全部通过。
