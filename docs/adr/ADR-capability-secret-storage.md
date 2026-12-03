# ADR: 能力令牌秘密存储与注入边界

- 状态：Accepted
- 日期：2026-11-30
- 范围：MClash GUI（用户会话）、client-core 内核（session 0）、V2Board 下发通道
- 决策：静态存储使用每用户 Windows Credential Manager，运行时经受控命名管道临时注入内核；内核仅内存持有，面板仅私有订阅下发

## 背景

能力令牌 secret 是节点级对称凭据，用于在 WebSocket Upgrade 前证明客户端持有该节点入口秘密（见 [能力令牌 ADR](ADR-capability-token.md)）。它不是 VLESS UUID，也不是 V2Board 控制面 token。它的泄露影响该节点全部入口，处置方式是整节点轮换。

存储约束来自三处已确认事实：

- MClash 的 `managed-profile.json` 可被导出、同步或被第三方配置读取，不能承载 secret。
- `Proxy` 等结构派生 `Debug/Serialize`，secret 进入这些路径会经日志或序列化泄露。
- 内核运行在 Windows session 0，无法解密用户态 DPAPI blob；GUI 与内核必须跨会话边界传递 secret。

## 决策

| 层 | 决策 |
|---|---|
| GUI 静态存储 | 每用户 Windows Credential Manager（`keyring::Entry`），由用户 DPAPI 保护 |
| GUI → 内核 | 命名管道 IPC `capability.injectSecrets`，仅启动与配置变更时注入 |
| 内核持有 | 仅内存能力快照；`Zeroizing`/显式 `zeroize`；不实现 `Debug/Serialize` |
| 管道 ACL | `D:P(A;;GA;;;SY)(A;;GA;;;IU)(A;;GA;;;{sid})`，不含 `BA`、`AU`、`EU`、`Everyone` |
| 启动顺序 | `config.setup → capability.injectSecrets → listener.start`，先注入后监听 |
| 面板下发 | 自研客户端私有订阅包含 secret；通用 ClashMeta/Singbox 订阅不包含；响应 `Cache-Control: no-store` |
| 管理端展示 | 仅 `kid`、状态、创建/轮换时间与掩码 |
| 服务端 | secret 仅驻留内存；`LimitCORE=0` 禁止核心转储 |

## 备选与取舍

| 方案 | 结论 | 原因 |
|---|---|---|
| secret 写入 `managed-profile.json`/普通 profile | 拒绝 | 明文落盘、可导出、进入 `Debug/Serialize` 与第三方订阅 |
| LocalSystem 服务 + 机器 DPAPI | 拒绝 | 机器范围可解密，管理员或提权进程可直接读取，扩大泄露面 |
| 纯内存、每次启动由用户重输 | 拒绝 | 无法自动连接，运维不可用 |
| 每用户 Credential Manager + 受控 IPC | 采纳 | 保持用户边界、可自动连接、内核不落盘 |
| 每订阅/每设备 credential 体系 | 拒绝（P0） | 与已批准的每节点 HMAC 决策冲突，运营复杂度高 |

## 已实现证据

- GUI：`D:\workspace\MClash\gui\lib\common\capability.dart` 的 `CapabilitySecretStore`；平台实现 `D:\workspace\MClash\gui\plugins\rust_api\rust\src\api\capability.rs` 使用 `keyring::Entry`（Windows Credential Manager）。
- 内核：`D:\workspace\MClash\crates\client-core\src\capability.rs` 对 secret/kid 做 `zeroize`；`crates\client-core\src\flclash\methods.rs` 分派 `capability.injectSecrets`。
- 管道 ACL：`D:\workspace\MClash\crates\client-core\src\ipc_transport\acl.rs` 精确 SDDL；单测断言字符串不含 `BA`；2026-11-30 提权与非提权真实管道连接均成功。
- 启动顺序：`gui\lib\providers\actions\setup.dart` 串行执行；`gui\test\providers\setup_action_test.dart` 覆盖 changed/unchanged 两条路径。
- 面板：`D:\workspace\v2board\app\Services\ServerService.php` 仅在 `includeCapabilitySecrets` 为真时返回 secret；通用协议路径不读取。
- 服务端：Node-1/3/10/30 的 `v2node-rust.service` 实测 `LimitCORE=0`。
- 质量门禁：285 项 client-core、43 项 client-panel 测试、`cargo fmt`、`cargo clippy --workspace --all-targets -- -D warnings`、`flutter analyze` 全绿；安装包/内核的夹具与秘密扫描为 0。

## 后果与残余风险

- 已接受的残余风险：用户会话被攻破、恶意程序以该用户身份运行、管理员调试内核内存时，secret 可被读取。缓解是整节点轮换，而非单用户吊销。
- 多用户同时运行同一安装、跨会话并发注入不在本期验收范围；内核能力快照以最近一次成功注入为准。
- 更换 Windows 用户或清除凭据后需重新登录面板同步私有订阅。
- 该 ADR 只覆盖秘密存储与传递，不改变令牌协议本身；协议细节与威胁模型见 [能力令牌 ADR](ADR-capability-token.md)。

## 参考

- `docs/runbooks/capability-secret-storage.md`
- `docs/runbooks/capability-key-rotation.md`
- `docs/adr/ADR-capability-token.md`
