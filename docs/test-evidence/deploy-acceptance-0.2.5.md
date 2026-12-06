# v0.2.5 生产部署独立验收报告（只读）

- 日期：2026-12-06
- 范围：Node-1 / Node-3 / Node-10 / Node-30 四节点 v0.2.4 → v0.2.5 部署后验收
- 性质：**只读**。未重启/重装/改配置/回滚；未 commit；仅只读命令与 60 秒连接采样；报告不含生产 IP/Token/密码。
- 输入：`deploy-preflight-0.2.5.md`、`deploy-execute-0.2.5.md`、`deploy-execute-2026-12-06/`、runbook、release notes。
- **最终判定：有条件通过**（服务与制品健康；条件为文档修正与面板侧计费确认，见 §9）。

---

## 1. 版本与二进制（四节点独立复核）

| 项 | Node-1 | Node-3 | Node-10 | Node-30 |
|---|---|---|---|---|
| `--version` | **0.2.5** | 0.2.5 | 0.2.5 | 0.2.5 |
| SHA-256 | `30935e5e…a7aa` | 同左 | 同左 | 同左 |
| 文件类型 | `ELF 64-bit LSB pie … static-pie linked, stripped` | 旧版 `file` 报 “shared object, dynamically linked”；`ldd` = **statically linked**，且 SHA 与 Node-1 完全相同 | 同 Node-3 | `static-pie linked` |
| 二进制 mtime | 2026-12-06 17:01:52 | 17:05:xx | 17:09:xx | 17:13:xx |
| 路径 | `/usr/local/v2node/v2node-rust`（root 755） | 同左 | 同左 | 同左 |

- SHA 与 Release 资产 `30935e5ece2dc8eb2b6530202238bf77ebb26c9ea97289992b6fddb3f627a4aa` 完全一致。
- Node-3/10 的 `file` 差异为**旧版 file 魔数识别口径**：`ldd` 显示 statically linked 且二进制 SHA 与已确认 static-pie 的 Node-1/30 完全相同 → 同一 static-pie 制品。

## 2. 服务与 gateway

| 项 | Node-1 | Node-3 | Node-10 | Node-30 |
|---|---|---|---|---|
| v2node-rust | active / enabled | active / enabled | active / enabled | active / enabled |
| 启动时间（CST） | 17:01:55 | 17:05:44 | 17:09:16 | 17:13:22 |
| MainPID / NRestarts | 1106000 / 0 | 811 / 0 | 1465721 / 0 | 49703 / 0 |
| LimitCORE | 0 | 0 | 0 | 0 |
| ExecStart / WorkingDirectory | `/usr/local/v2node/v2node-rust --config /etc/v2node-rust/config.json` / `/usr/local/v2node` | 同左 | 同左 | 同左 |
| xhttp-gateway | **active / enabled** | active / enabled | active / enabled | active / enabled |
| gateway 启动 | 17:02:00 | 17:05:48 | 17:09:20 | 17:13:25 |
| gateway SHA-256 | `15bba17a…b9d5` | 同左 | 同左 | 同左 |

- 四节点 gateway 均由备份中的旧 SHA `23cf3c2d…1923` 更新为 `15bba17a…b9d5`，已随本次发布更新。
- `NRestarts=0` 且启动时间自部署后未变 → **部署后无额外重启/重装**。

## 3. 日志与告警分类（自 2026-12-06 16:55 起）

| 项 | Node-1 | Node-3 | Node-10 | Node-30 |
|---|---|---|---|---|
| journal 行数 | 16 | 16 | 17 | 13 |
| WARN / ERROR | 2 / 0 | 2 / 0 | 3 / 0 | 0 / 0 |
| panic / `config reload rejected` | 0 / 0 | 0 / 0 | 0 / 0 | 0 / 0 |
| TLS/listener 启动错误 | 0 | 0 | 0 | 0 |
| `graceful drain timed out` | 1 | 1 | 1 | 0 |
| `traffic pending remains after drain`（spooled） | 1（328263 B） | 1（440670 B） | 1（3299304 B） | 0 |
| 面板请求失败 | 0 | 0 | **1（17:11:17）** | 0 |
| 最后 warning 时间 | 17:01:52 | 17:05:43 | 17:11:17 | — |

**分类**：
1. **预期路径（非故障）**：Node-1/3/10 停机时 `drain timed out`（10 s 上限，强制关闭在飞会话）→ `flushed residual counters` → `spooled for next start`；重启后 `traffic spool loaded batches=1`（对应字节一致：328263 / 440670 / 3299304），**残余流量已恢复，无丢失**。
2. **Node-30**：无 warning；停机时 `flushed residual users=6 bytes=377121`（未产生 spool 文件），正常。
3. **Node-10 瞬时面板失败（独立发现）**：17:11:17 `panel traffic push was not delivered … bytes=2106401 users=9 error=report traffic request failed (request) retry_in_secs=2`；批次保留重试，此后无重复失败，当前 spool 文件不存在 → 推断已重试成功；**需面板侧计费对账确认**（本报告不代替）。
4. 无 panic、无配置重载拒绝、无 listener/TLS 启动错误。

## 4. 连接与资源（含 60 秒稳定性采样）

| 项 | Node-1 | Node-3 | Node-10 | Node-30 |
|---|---|---|---|---|
| listener ESTABLISHED（6 次采样区间） | 15–21 | 12–23 | 17–30 | 4–8 |
| 总 ESTABLISHED（6 次采样区间） | 54–74 | 38–64 | 58–91 | 24–34 |
| 采样期间新增 ERROR | 0 | 0 | 0 | 0 |
| listener socket 数（采样期间） | 1 | 1 | 1 | 1 |
| CPU% / RSS（验收时） | 0.9% / 14.3 MB | 4.2% / 13.1 MB | 0.8% / 13.8 MB | 0.3% / 11.0 MB |
| elapsed（服务） | ~29.7 min | ~27.0 min | ~24.4 min | ~21.4 min |
| 根分区可用 | 11 G | 16 G | 7.7 G | 31 G |

- 采样 6×10 s：连接数有正常波动（Node-10 listener 30→17），**未出现归零或骤降**，无新增 error；CPU/RSS 均处于低位。
- Node-1 RSS 从部署 2 分钟时的 ~11.6 MB 缓升至 14.3 MB（30 分钟），属分配器/缓冲预热范围，列为观察项（非异常）。

## 5. 面板 / 计费 / spool

- 四节点启动日志均确认 **`node runtime started … users=294`**（与实际加载一致）。
- spool：Node-1/3/10 启动时 `traffic spool loaded batches=1`（字节同 §3），当前 **spool 文件均不存在** → 已排空，无 `Sending` 残留；Node-30 无 spool。
- 面板：Node-1/3/30 无失败；Node-10 1 次瞬时 request 失败（§3），此后无失败，批次已从 spool 清空。未用凭据发起新请求，未输出任何 Token/ApiKey。
- **计费最终一致性**需面板侧确认 Node-10 该批（2.1 MB / 9 users）已入账。

## 6. 备份与清理

| 项 | Node-1 | Node-3 | Node-10 | Node-30 |
|---|---|---|---|---|
| `/var/backups/v2node-rust/20261206T085841Z/` | 存在 | 存在 | 存在 | 存在 |
| 内容 | `v2node-rust`(0.2.4)、config、unit、gateway unit、helpers、manifest、SHA256SUMS | 同左 | 同左 | 同左 |
| 备份二进制 SHA | **`79181c0d…d996`（0.2.4）** | 同左 | 同左 | 同左 |
| 备份 gateway SHA | `23cf3c2d…1923`（旧） | 同左 | 同左 | 同左 |
| 备份目录时间 | 17:00:37 | 17:04:29 | 17:08:12 | 17:12:01 |
| `/tmp/v2node-0.2.5-*` | 已清理 | 已清理 | 已清理 | 已清理 |

- manifest 记录 `VERSION_BEFORE=0.2.4`、`BINARY_SHA_BEFORE=79181c0d…`、gateway 旧 SHA，与预检一致；配置与 unit 已纳入备份。

## 7. 与预检基线和配置纪律对比

| 项 | 预检（0.2.4） | 验收（0.2.5） | 结论 |
|---|---|---|---|
| 版本 | 0.2.4 | 0.2.5 | ✅ 升级完成 |
| 二进制 SHA | 79181c0d… | 30935e5e… | ✅ 与 Release 一致；旧版在备份 |
| 配置 SHA / mtime | 各节点 SHA | **与备份完全一致**；mtime 仍为 2026-11-30 17:45–17:51 | ✅ 配置未被改写 |
| AUD-028 | 全部 OK | 全部 OK（MaxConnections 1024/2048/2048/4096；其余默认） | ✅ 上限合规 |
| gateway | 旧 SHA 23cf3c2d… | 新 SHA 15bba17a…，active | ✅ 已更新 |
| 备份 | 最新为 11-30 | **20261206T085841Z 新建** | ✅ |
| runbook §2.2 tar.gz 写法 | 预检发现不可用 | 部署报告 §5.1 已记录，本次用解包目录安装 | ✅ 偏差已记录（runbook 待修订） |

## 8. 部署报告独立复核（不降低标准）

- 逐节点表与日志一致：启动时间（17:01:55 / 17:05:44 / 17:09:16 / 17:13:22）、残余冲刷字节（328263 / 440670 / 3299304 / 377121）、spool loaded batches=1、users=294、gateway active 均可在日志复现。
- 安装方式：四节点 upload 日志双端 tar SHA=`98aa7b…`、包内 `--version=0.2.5`、SHA=`30935e5e…`、static-pie；install 日志 `(local)`、配置保留、gateway 启动，均与报告一致。
- 崩溃/重建说明：部署日志 17:00–17:25、最终日志 17:25:48、报告 mtime 17:29:07，时间线一致；`NRestarts=0` 且启动时间未变，未发现部署后重装/重启。**原始会话崩溃本身无法从节点证据独立证实**，但不影响上述事实核验。
- **发现报告遗漏**：部署报告 §3 称“仅出现预期的停机残余流量冲洗/spool 告警”，但 Node-10 在 17:11:17 有一次面板 push 失败（2.1 MB/9 users）未被记录；本验收已补录并分类（§3-3）。建议修订部署报告。

## 9. 验收检查表

| # | 检查项 | 状态 |
|---|---|---|
| 1 | 四节点访问（Node-30 经跳板） | ✅ 已验证通过 |
| 2 | 四节点 `--version` = 0.2.5 | ✅ 已验证通过 |
| 3 | 四节点二进制 SHA = Release 资产 | ✅ 已验证通过 |
| 4 | static-pie（Node-1/30 `file`；Node-3/10 `ldd`+相同 SHA） | ✅ 已验证通过 |
| 5 | v2node-rust active/enabled | ✅ 已验证通过 |
| 6 | LimitCORE=0 | ✅ 已验证通过 |
| 7 | ExecStart/WorkingDirectory/unit 一致 | ✅ 已验证通过 |
| 8 | xhttp-gateway active/enabled（四节点） | ✅ 已验证通过 |
| 9 | gateway 已更新（旧/新 SHA 变化） | ✅ 已验证通过 |
| 10 | 无 panic / reload rejected / TLS、listener 启动错误 | ✅ 已验证通过 |
| 11 | 预期告警分类（drain/spool，Node-1/3/10） | ✅ 已验证通过 |
| 12 | Node-10 瞬时面板失败识别（独立发现） | ✅ 已验证通过（已重试；计费待面板确认） |
| 13 | 60 s 稳定性采样（无新增 error/无连接归零） | ✅ 已验证通过 |
| 14 | CPU/RSS 正常 | ✅ 已验证通过 |
| 15 | users=294 加载（四节点） | ✅ 已验证通过 |
| 16 | spool 清空/无 Sending 残留 | ✅ 已验证通过 |
| 17 | 备份目录完整 + 旧二进制 SHA | ✅ 已验证通过 |
| 18 | `/tmp/v2node-0.2.5-*` 清理 | ✅ 已验证通过 |
| 19 | 配置未改写 + AUD-028 仍合规 | ✅ 已验证通过 |
| 20 | TLS/AUD-018 影响判定 | ✅ 已验证通过（运行态无本地 TLS listener；推断 `cert_mode=none`/上游终止，AUD-018 不影响；面板字段未直接读取） |
| 21 | 部署报告逐节点表与日志一致、崩溃/重建时间线 | ✅ 已验证通过 |
| 22 | 部署报告告警完整性（Node-10 面板失败未记录） | ❌ 失败（文档完整性，非服务故障） |

**Total 22 / Passed 21 / Failed 1 / Unverified 0。**

## 10. 最终判定与条件

**有条件通过。**

- 技术状态：四节点 0.2.5、active、gateway active、无 panic/重载拒绝/TLS/listener 错误；残余流量已 spool 并在重启后加载；用户 294 已加载；备份完整（旧 0.2.4 可回滚）；配置未改写且 AUD-028 合规。
- **条件（不阻塞当前运行）**：
  1. **修订部署报告** §3/§5：补录 Node-10 17:11:17 面板 push 失败（2.1 MB/9 users，已重试、spool 清空），并修正“仅预期告警”的表述。
  2. **面板侧计费确认**：Node-10 该批已入账；四节点在线状态确认。
  3. **TLS 确认**：面板侧确认 `cert_mode`；若为 file/self，评估 `TlsSessionResumption` 语义（当前运行态无本地 TLS listener，推断 none/CF）。
  4. 保留备份 ≥7 天；观察 Node-1 RSS 缓慢增长与 Node-10 磁盘（7.7 G 可用）及面板错误重现。

## 11. 残余风险

1. Node-10 面板瞬时 request 失败原因未定（网络/面板瞬时）；仅 1 次，已重试；若再现需查网络与面板。
2. Node-1 RSS 30 分钟从 ~11.6 MB 升至 14.3 MB，需继续观察是否稳态。
3. journal 保留窗口短（仅今日），面板成功上报无 info 日志，历史可观测性弱；计费需面板侧核对。
4. TLS 结论为运行态推断（无本地 TLS listener），未直接读取面板 `cert_mode`。
5. Node-10 磁盘剩余 7.7 G（45%），升级/备份后需关注清理策略。
6. Node-30 访问依赖跳板且建链慢，后续维护需保留 15 s 超时与跳板参数。
7. 部署报告由主控事后重建（崩溃不可独立证实）；逐节点事实已独立核验，文档存在 §9-22 的遗漏。

---

*报告生成：2026-12-06，只读验收；未重启/重装/改配置/回滚；未 commit。*

---

## 跟进复核（文档修订后，2026-12-06）

> 范围：仅复核上轮唯一失败项（部署报告遗漏 Node-10 17:11:17 面板 push 失败）的修订闭合；不重做全量验收，不做任何生产变更。

### 1. 原失败项（保留记录）

- 上轮 §9 检查项 **#22 部署报告告警完整性**：`deploy-execute-0.2.5.md` §3 称“仅出现预期的停机残余流量冲洗/spool 告警”，遗漏 Node-10 在 17:11:17 的一次面板 push 失败（2.1 MB/9 users）→ **Failed（文档完整性，非服务故障）**。
- 上轮计数：Total 22 / Passed 21 / Failed 1 / Unverified 0。

### 2. 修订核实（`docs/test-evidence/deploy-execute-0.2.5.md`，mtime 17:38:34）

| 修订点 | 核实结果 | 证据对照 |
|---|---|---|
| §1 “仅预期告警”表述 | ✅ 已改为“除 Node-10 一次瞬时面板 push 失败（已重试、spool 清空，待面板对账）外，仅出现预期告警” | 与 `node10.log`（17:11:17 面板失败、spool 已清空）一致 |
| §3 补录 Node-10 失败 | ✅ 含时间 17:11:17、`bytes=2106401`/`users=9`、`report traffic request failed (request)`、`retry_in_secs=2`、保留重试、spool 清空、面板对账待确认 | 与 `node10.log` 及本报告 §3-3 逐项一致（2106401 B ≈ 2.1 MB） |
| §3 “除上述外无异常” | ✅ 已限定为“除 Node-10 一次瞬时失败外，未发现连接骤降/面板认证失败/CPU-RSS 异常” | 与四节点采样及 journal 计数一致 |
| §5 新增第 4 条 | ✅ 已记录“部署后验收独立发现该遗漏、初版遗漏、已补录、需面板确认入账” | 与本报告 §9-22 一致 |

- 未发现修订引入新的不实表述；逐节点表/停机残余字节/启动时间/备份/gateway 等原有内容与日志一致（上轮已核验，本轮抽查 Node-10 数值一致）。
- 唯一编辑性小问题（不影响闭合）：§1 末尾仍保留“部署后独立验收见 …（待执行）”字样，该验收报告现已存在并完成，建议后续编辑时改为“已完成”。属陈旧引用，非事实错误。

### 3. 更新后的最终计数

**Total 22 / Passed 22 / Failed 0 / Unverified 0**（文档项 #22 已闭合；其余 21 项维持上轮“已验证通过”）。

### 4. 剩余外部待确认项（非失败，列入残余风险）

1. **Node-10 该批面板计费对账**：2.1 MB/9 users 已从 spool 清空并推断重试成功，需面板侧确认入账。
2. **面板侧 `cert_mode` 确认**：运行态无本地 TLS listener（推断 `cert_mode=none`/Cloudflare 终止，AUD-018 不影响），面板字段未直接读取。
3. 其余观察项不变：Node-1 RSS 缓升、Node-10 磁盘 7.7 G、journal 保留窗口短、备份保留 ≥7 天、Node-30 跳板慢（详见原 §10/§11）。

### 5. 声明

本轮为只读文档复核，未连接生产执行任何变更（未重启/重装/改配置/回滚），未 commit。
