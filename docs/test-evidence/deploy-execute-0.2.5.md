# v0.2.5 生产部署执行报告（含崩溃恢复）

> 日期：2026-12-06（CST）｜ 执行：编码实现会话（17:00–17:13），收尾会话被取消后由主控依据逐节点日志与只读复核重建
> 授权：用户 2026-12-06 明确授权“现在部署、4 台串行、必要时跳板”；部署范围仅 v2node-rust（及已存在的 xhttp_gateway），不改配置、不动 Xray/cloudflared/Cloudflare

## 1. 结果摘要

- 四节点全部从 **0.2.4 升级到 0.2.5**，服务 active，二进制 SHA-256 均为 `30935e5ece2dc8eb2b6530202238bf77ebb26c9ea97289992b6fddb3f627a4aa`
- 四节点 `xhttp-gateway` 均已随同升级并保持 active
- 备份目录：`/var/backups/v2node-rust/20261206T085841Z/`（含旧二进制、config、unit、manifest；保留）
- 四节点 `/tmp/v2node-0.2.5-*` 已清理
- 无 panic、无 `config reload rejected`、无 listener/TLS 启动错误；除 Node-10 一次瞬时面板 push 失败（已重试、spool 清空，待面板对账）外，仅出现预期的停机残余流量冲洗/spool 告警
- 部署后独立验收见 `docs/test-evidence/deploy-acceptance-0.2.5.md`（待执行）

## 2. 逐节点结果

| 节点 | 升级前 | 升级后 | 启动时间（CST） | 备份 | gateway | 停机残余处理 |
|---|---|---|---|---|---|---|
| Node-1 | 0.2.4 | 0.2.5 | 17:01:55 | `20261206T085841Z` | active | flushed residual users=7 bytes=328263；spooled 328263 B → 启动 loaded batches=1 |
| Node-3 | 0.2.4 | 0.2.5 | 17:05:44 | 同上 | active | flushed residual users=7 bytes=440670；spooled 440670 B → 启动 loaded batches=1 |
| Node-10 | 0.2.4 | 0.2.5 | 17:09:16 | 同上 | active | spooled 3299304 B → 启动 loaded batches=1 |
| Node-30 | 0.2.4 | 0.2.5 | 17:13:22 | 同上 | active | flushed residual users=6 bytes=377121 |

- 四节点启动后均加载 `users=294`（Node-30 日志确认；Node-3/10 日志确认；Node-1 同批安装，postcheck 显示 runtime started）
- 安装方式：上传 `v2node-rust-linux-amd64.tar.gz` 到各节点 `/tmp`，双端 SHA 校验（`98aa7b39124aa5beaa894c3a1540be882f8ad18977b3402a4c0457b80c026e07`），解包后 `install.sh --local <dir> --with-gateway`
- 四节点升级后 `LimitCORE=0` 保持，unit ExecStart 指向 `/usr/local/v2node/v2node-rust`，配置未被改写

## 3. 观察与异常

- Node-1 停机时 `graceful drain timed out; forcing in-flight sessions closed timeout_secs=10`，随后 `flushed residual traffic counters` 并 spool；属 runbook 允许的“排水超时 + 有界关闭”路径，非故障
- Node-1/3/10 的 `traffic pending remains after drain; spooled for next start` 属 v0.2.5 停机 counters 冲洗的预期告警；对应字节已在重启后 loaded，未丢失
- Node-30 观察：active、ESTABLISHED 约 36、LimitCORE=0、无 warning 条目（自 17:13 启动）
- **Node-10 瞬时面板上报失败（部署后验收补充发现）**：17:11:17 `panel traffic push was not delivered ... bytes=2106401 users=9 error=report traffic request failed (request) retry_in_secs=2`；批次保留重试，此后无重复失败，当前 spool 已清空 → 推断重试成功；**面板侧计费对账仍待确认**
- 除上述 Node-10 一次瞬时失败外，未发现连接骤降、面板认证失败或 CPU/RSS 异常（RSS 约 11–12 MB）

## 4. 崩溃与恢复说明

- 原执行会话在 Node-30 安装完成后、最终报告落盘前中断（软件崩溃）；随后收尾会话再次被取消
- 实际停点经只读复核确认：四节点均已是 0.2.5 且 active；Node-30 观察、unit 核对与 `/tmp` 清理已由收尾会话完成；仅部署报告缺失
- 本报告依据 `docs/test-evidence/deploy-execute-2026-12-06/` 下逐节点 precheck/upload/install/postcheck/observe/final 日志与主控只读复核重建；未重新安装、未重启、未改配置

## 5. 偏差与待修正

1. runbook §2.2 的 `install.sh --local ...tar.gz` 写法不可用（`--local` 仅接受二进制或解包目录）；本次改用解包目录安装。runbook 需后续修订。
2. 预检时发现四节点实际运行 0.2.4（此前记录为 0.2.0）；本次按实际 0.2.4 → 0.2.5 升级。
3. 面板 `cert_mode` 由运行时下发，未在本地配置中体现；本次未改配置。若某节点为 file/self 且依赖 TLS1.2 恢复，v0.2.5 后完整握手增多（仅性能影响）；由验收阶段继续观察。
4. 部署后验收独立发现：Node-10 在 17:11:17 有一次瞬时面板 push 失败（2.1 MB/9 users），本报告初版遗漏；已在 §3 补录。该批保留重试、spool 已清空，需面板侧确认入账。

## 6. 证据

- 逐节点日志：`docs/test-evidence/deploy-execute-2026-12-06/`（脱敏，Node 别名）
- 预检报告：`docs/test-evidence/deploy-preflight-0.2.5.md`
- 备份：四节点 `/var/backups/v2node-rust/20261206T085841Z/`（保留至少 7 天）
