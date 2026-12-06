# AUD-028 配置上界测试夹具（TEST-ONLY）

本目录为 2026-12-06 审计修复的配置上界复现证据。

- 所有 `ApiHost` 均指向 `127.0.0.1:9`（不可达），`ApiKey` 固定为 `audit-test-only`。
- 该凭据是**纯测试假值（TEST-ONLY）**，不属于任何真实面板、节点或环境，不可用于任何部署。
- `config-oversize.out.log` 是修复前的历史复现（超界配置被接受后因面板不可达而超时），不代表 v0.2.5 行为；v0.2.5 会在启动时拒绝超界配置。
- `config-lowbound.*`、`config-backlog.*` 为下界/backlog 对照。
