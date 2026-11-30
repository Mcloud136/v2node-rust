# 能力令牌密钥轮换 Runbook

## 适用范围

本 Runbook 适用于 v2node-rust 的每节点独立 HMAC 能力令牌。秘密为对称凭据，不是 V2Board 通讯密钥，也不是公钥。

## 轮换原则

- 每节点独立 `current/previous` 双密钥。
- 重叠期默认 24 小时，覆盖最大 TTL、时钟偏差和配置传播延迟。
- 客户端刷新订阅后切换到 `current`。
- 节点同时验证 `current` 与 `previous`。
- 紧急撤销优先于 previous key 宽限期。

## 常规轮换

1. 在面板为节点生成新的 32 字节 CSPRNG 秘密与 `kid`。
2. 将旧 current 写入 previous，新秘密写入 current。
3. 刷新节点配置缓存，确认节点热更新成功且旧密钥仍被接受。
4. 发布/刷新自研客户端订阅。
5. 观察 `capability_requests_total`，确认新 kid 占比上升、旧 kid 占比下降。
6. 24 小时后删除 previous。
7. 记录配置版本、节点状态、拒绝率和回滚路径。

## 紧急撤销

1. 将受影响节点 `capability.mode` 切回 `optional` 或 `off`，优先恢复业务。
2. 删除被泄露的 current/previous 秘密。
3. 生成新秘密并刷新节点。
4. 发布新订阅，强制客户端更新。
5. 观察无有效令牌请求是否被拒绝。
6. 如需彻底阻断，再将模式切回 `required`。

## 回滚

- 常规轮换失败：恢复上一组 `current/previous`，刷新节点配置。
- 客户端批量失败：节点切回 `optional`，再排查订阅刷新与秘密下发。
- 节点配置异常：保留最后一个有效配置；不要删除旧 listener。

## 禁止事项

- 不得把秘密写入日志、指标、截图、工单或聊天。
- 不得将秘密放入 URL query。
- 不得在通用 ClashMeta/Singbox 订阅中输出秘密。
- 不得使用 V2Board API key 作为 HMAC 秘密。
- 不得在未确认客户端覆盖率前切 `required`。
