# 能力令牌灰度发布 Runbook

## 前置条件

- 服务端、客户端、面板代码均通过质量门禁。
- 节点 API 已切换为每节点独立 token，或明确接受旧全局 token 的迁移风险。
- 自研客户端已支持能力令牌，secret 不进入 profile 明文。
- 通用 Clash/Xray 客户端继续使用 optional/off 入口。

## 发布顺序

1. **代码合并**
   - 服务端 capability 默认 `off`。
   - 客户端未收到 capability 配置时行为不变。
   - 面板通用订阅不包含 secret。

2. **面板准备**
   - 为 Node 1 生成 current/previous 秘密。
   - 确认私有订阅通道返回 secret，通用订阅不返回。
   - 确认管理列表掩码。

3. **节点部署**
   - 备份二进制与配置。
   - 部署支持 capability 的二进制，模式保持 `off`。
   - 验证服务、监听、现有 WS 客户端无回归。

4. **客户端发布**
   - 发布支持 capability 的 McloudClient。
   - 采集有效令牌请求比例。

5. **optional 灰度**
   - Node 1 切 `optional`。
   - 旧客户端无令牌正常；新客户端有效令牌正常；无效令牌拒绝。

6. **required 灰度**
   - Node 1 切 `required`。
   - 验证无令牌、错令牌、过期、重放、跨 Host/path、改 WebSocket Key 均无 101。
   - 观察 24 小时。

7. **逐台推广**
   - Node 3 → Node 10 → Node 30。
   - 每台重复备份、部署、负向测试、观察。

## 回滚

- 节点切回 `optional` 或 `off`。
- 恢复 previous 密钥。
- 客户端切回上一版本。
- 已建立连接不受配置切换影响，等待自然结束或按维护窗口排空。

## 记录

每台节点必须记录：

- 二进制 SHA-256；
- 配置快照与版本；
- 面板 capability 版本；
- 服务状态；
- 负向测试结果；
- 拒绝率与合法连接失败率；
- 回滚命令与备份路径。
