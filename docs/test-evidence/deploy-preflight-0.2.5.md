# v0.2.5 生产升级前检查报告（Preflight，只读）

- 日期：2026-12-06
- 范围：原生产四节点（Node-1 / Node-3 / Node-10 / Node-30）升级前只读核对
- 性质：**只读**。未重启服务、未改配置/二进制、未写生产文件（仅 Node 上 `/tmp` 临时 `--help` 验证，用后即删）；未 commit/push；未部署。
- 脱敏：本报告仅使用 Node 别名，不含生产 IP、Token、ApiKey、面板凭据；原始只读输出见 `docs/test-evidence/deploy-preflight-2026-12-06/`（无 IP/凭据）。
- **结论：4/4 节点 Go（带全局前置条件），0 No-Go；可进入部署执行阶段，但须先满足 §7 的条件并取得用户授权。**

---

## 0. 重要事实纠正

| 预期（任务输入） | 实际（本轮只读核实） |
|---|---|
| 生产四节点 v0.2.0 | **四节点均运行 `v2node-rust 0.2.4`**，二进制 SHA-256 均为 `79181c0d8778bacf5838821e43127431f062079884afd2ce80ca11fc91ddd996`，服务自 **2026-12-04 05:18–05:25** 启动（restarts=0） |

→ 生产已处于 v0.2.4（存在 AUD-001/002 两项 P1 副作用）；升级到 v0.2.5 仍有必要。回滚目标应为本机当前 0.2.4 二进制（各节点 `/usr/local/v2node/rollback-0.2.4-20261204-*` 已存在）。

---

## 1. 访问矩阵

| 节点 | 路径 | 认证 | 结果 | 登录耗时（近似，跨网波动） |
|---|---|---|---|---|
| Node-1 | 直连 | root + `id_ed25519`，BatchMode | ✅ OK | ~10.4 s |
| Node-3 | 直连 | 同上 | ✅ OK（OpenSSH PQ 提示仅为警告） | ~4.4 s |
| Node-10 | SSH 别名 `srv85` 直连 | 同上 | ✅ OK | ~7.2 s |
| Node-30 | 直连（6 s 超时） | — | ❌ 超时 | — |
| Node-30 | `-J srv85`（6 s） | 同上 | ❌ banner exchange 超时 | — |
| Node-30 | **`-J srv85`（ConnectTimeout 15 s）** | 同上 | ✅ OK（经 Node-10 跳板） | ~13.4 s |

- Node-30 需经 Node-10 跳板且 SSH 建链较慢（15 s 超时可用）；后续维护/部署命令需带 `-J srv85` 与更大超时。
- 四节点均 root，BatchMode 可用；无 No-Go 访问项。

## 2. 四节点现状

| 项 | Node-1 | Node-3 | Node-10 | Node-30 |
|---|---|---|---|---|
| 版本 / SHA-256 | 0.2.4 / `79181c0d…` | 同左 | 同左 | 同左 |
| 服务状态 | active/running，enabled，restarts=0 | 同左 | 同左 | 同左 |
| 启动时间（CST） | 12-04 05:18:49 | 12-04 05:19:24 | 12-04 05:18:13 | 12-04 05:25:42 |
| 二进制路径 | `/usr/local/v2node/v2node-rust`（root 755） | 同左 | 同左 | 同左 |
| 服务配置 | User=root；WorkingDirectory=`/usr/local/v2node`；LimitCORE=0；unit=`v2node-rust.service` | 同左 | 同左 | 同左 |
| 配置文件 | `/etc/v2node-rust/config.json`（root 600） | 同左 | 同左 | 同左 |
| 内核 | 7.0.0-38 | 4.19.0-21 | 5.4.0-216 | 7.0.0-38 |
| uptime / vCPU / RAM | 52 d / 1 / 705 MB | 150 d / 1 / 987 MB | 58 d / 1 / 965 MB | 44 d / 2 / 1963 MB |
| 服务 RSS / CPU | ~22 MB / 0.6% | ~21 MB / 1.3% | ~19 MB / 0.6% | ~19 MB / 0.2% |
| 根分区可用 / 使用率 | 11 G / 28% | 16 G / 32% | **7.7 G / 45%** | 31 G / 17% |
| listener ESTABLISHED | 24 | 12 | 14 | 6 |
| 服务总连接（含出站） | 74（出站约 50） | 29（约 17） | 52（约 38） | 13（约 7） |

### 2.1 配置关键字段（本地 config，默认值按代码默认展开）

| 字段 | Node-1 | Node-3 | Node-10 | Node-30 | AUD-028 |
|---|---:|---:|---:|---:|---|
| RelayBufferSize | 32768（默认） | 默认 | 默认 | 默认 | OK |
| WsMaxHeaderBytes | 8192（默认） | 默认 | 默认 | 默认 | OK |
| WsMaxMessageBytes | 1048576（默认） | 默认 | 默认 | 默认 | OK |
| MaxConnections | **1024** | **2048** | **2048** | **4096** | OK（0=不限，未使用） |
| TlsSessionResumption | false（默认） | false | false | false | 见 §3 TLS |
| PushIdempotency | **true** | true | true | true | — |
| DrainTimeoutSecs | 10（默认） | 默认 | 默认 | 默认 | — |
| TrafficSpoolPath | 已配置文件路径 | 同左 | 同左 | 同左 | — |
| 本地 config 的 `tls_settings` | 不存在（运行态由面板下发） | 同左 | 同左 | 同左 | — |

- **AUD-028：四节点全部 OK，无 REJECT**（默认值 + MaxConnections 均在 1048576/65536/16777216/1000000 以内）。
- 本地 `Nodes[]` 仅含面板连接字段（ApiHost/NodeID/ApiKey/Timeout），**`cert_mode`/TLS 由面板运行时下发，本机只读不可得**；未读取/输出任何 ApiKey。

### 2.2 spool

- 四节点均配置 `TrafficSpoolPath`（文件路径，含扩展名）；**文件当前不存在**；父目录存在、权限 `0700`、root 可写。
- 判读：无积压时 spool 文件会在清空后被删除，文件不存在属正常；无 spool 目录缺失风险。

### 2.3 备份与回滚

- `/var/backups/v2node-rust/`：存在、可写；四节点最近备份均为 **2026-11-30 18:52–19:13（约 6 天前）**。
- 各节点 `/usr/local/v2node/rollback-0.2.4-20261204-*` 目录存在，内含 `v2node-rust`、`gen_x25519`、`vless_probe`、`xhttp_gateway` 四个二进制（0.2.4 回滚Bundle）。
- **升级前仍需新建 UTC 时间戳备份（含当前配置）**，模板见 §6。

### 2.4 日志与面板

- `StandardOutput=journal`，`Log.Level=info`，`Log.Output=stdout`；journal 当前仅保留 **2026-12-06 04:34 起**（被 vacuum），该 unit 的 info 日志极少（保留窗口内 0–2 行）；**最近一次上报成功时间无法从本机日志确认**。
- 保留窗口内：WARN/ERROR 0、`panel request failed`/`not delivered` 0；服务有活跃出站 ESTABLISHED 连接（约 50/17/38/7），间接表明面板/目标通信活跃。
- 结论：**面板连通未发现异常，但“最近成功时间”属可观测性缺口**；部署前建议在面板侧确认四节点在线，升级后立即观察上报。

### 2.5 TLS / AUD-018 影响

- 运行态 `cert_mode` 无法从本机只读信息确认（面板下发）；审计记录显示生产多数节点 `cert_mode=none`（TLS 由 Cloudflare 终止）。
- 若实际为 `cert_mode=file/self/remote/dns/http` 且 `TlsSessionResumption` 保持默认 false：v0.2.5 将**同时关闭 TLS1.2 session-id 与 TLS1.3 ticket**，TLS1.2 客户端每次完整握手（不失败，CPU/延迟上升）。
- **用户决策/操作**：升级前在面板确认各节点 `cert_mode`；需要保留会话恢复的自终止 TLS 节点须显式设 `TlsSessionResumption=true`（本阶段不得自行改配置）。

## 3. 安装方式核对

- `script/install.sh --help` 在四节点均可运行（exit 0、用法输出正常、`bash -n` 通过）；`systemctl`/`tar`/`curl`/`wget` 均在，root 权限（uid 0）。
- 安装路径与现状一致：主二进制 → `/usr/local/v2node/v2node-rust`（安装前自动生成 `.old-<时间戳>`）；`gen_x25519`/`vless_probe` → `/usr/local/v2node/`；`xhttp_gateway` → 仅 `--with-gateway` 时安装；tar 内 `config.example.json` **不会被安装器复制**（仅供参考）。
- 服务名 `v2node-rust.service`（systemd，`/etc/systemd/system/`），`systemctl restart` 需 root；四节点满足。
- **发现（需修正文档）**：runbook §2.2 的 `install.sh --local /path/to/v2node-rust-linux-amd64.tar.gz` 不可用——`--local` 只接受**二进制或解包后的目录**；传入 tar.gz 会被当作二进制执行并在版本检查处失败（尚未触碰服务即退出）。正确方式二选一：
  1. 解包后 `sudo bash script/install.sh --local /tmp/v2node-pkg`（目录，内含 v2node-rust 与 helpers）；
  2. 使用在线安装 `sudo bash script/install.sh 0.2.5`（GitHub Release 路径，runbook §2.1）。
  本次仅做 `--help` 与 `bash -n`，未执行安装。

## 4. Go / No-Go

| 节点 | 访问 | 版本 | AUD-028 | spool | 面板/磁盘/备份 | 判定 |
|---|---|---|---|---|---|---|
| Node-1 | ✅ | 0.2.4 | OK | 正常（父目录可写） | 面板间接正常；11 G 可用；备份偏旧 | **Go（带条件）** |
| Node-3 | ✅ | 0.2.4 | OK | 正常 | 同左；16 G 可用 | **Go（带条件）** |
| Node-10 | ✅ | 0.2.4 | OK | 正常 | 同左；7.7 G 可用（最低） | **Go（带条件）** |
| Node-30 | ✅（跳板） | 0.2.4 | OK | 正常 | 同左；31 G 可用；建链慢 | **Go（带条件）** |

**计数：Go 4 / No-Go 0。** 无超界配置、无不可达节点。全局条件见 §7。

## 5. 风险与待确认项

1. **安装命令文档缺陷（执行阻塞项）**：runbook 本地 tar 命令需改用“解包目录”或在线安装路径；否则部署脚本首步即失败（不会破坏服务）。
2. **TLS 语义决策**：面板确认 `cert_mode`；自终止 TLS 节点若依赖 TLS1.2 会话恢复，需显式 `TlsSessionResumption=true`，否则升级后握手开销上升（功能不受影响）。
3. **备份偏旧**：最近备份 11-30，升级前必须新建时间戳备份（二进制+配置+helpers）。
4. **可观测性缺口**：journal 仅保留今日且该 unit info 日志稀少，无法确认最近上报时间；部署前在面板确认在线，升级后观察上报与连接。
5. **Node-30 访问**：必须经 Node-10 跳板且 SSH 建链慢（>6 s）；自动化命令需 15 s 超时与跳板参数。
6. **版本事实**：生产已是 0.2.4（非 0.2.0）；回滚目标为 0.2.4 现有二进制/配置。
7. **磁盘最低节点**：Node-10 可用 7.7 G，足够（二进制 ~12 MB + 备份），但仍建议升级后清理旧 rollback/.old- 包前先确认保留策略。
8. **面板/AUD-028 升级拒绝面**：四节点配置均在上界内，升级不会因校验被拒绝；若面板热更新下发超界值将被拒绝（预期行为）。

## 6. 执行前备份命令模板（UTC 时间戳）

```bash
TS=$(date -u +%Y%m%dT%H%M%SZ)
D=/var/backups/v2node-rust/$TS
install -d -m 700 "$D"
cp -a /usr/local/v2node/v2node-rust "$D/v2node-rust"
cp -a /usr/local/v2node/gen_x25519 "$D/gen_x25519" 2>/dev/null || true
cp -a /usr/local/v2node/vless_probe "$D/vless_probe" 2>/dev/null || true
cp -a /usr/local/v2node/xhttp_gateway "$D/xhttp_gateway" 2>/dev/null || true
cp -a /etc/v2node-rust/config.json "$D/config.json"
chmod 600 "$D/config.json"
( cd "$D" && sha256sum * > SHA256SUMS )
echo "BACKUP_DIR=$D"
```

（Node-30 需在跳板命令中执行；四节点分别执行，目录名用同一 UTC 时间戳便于对账。）

## 7. 部署执行前置条件（不代替用户授权）

1. 修正 runbook §2.2 本地 tar 安装命令（解包目录或在线安装）——**执行阻塞项**。
2. 面板确认四节点运行态 `cert_mode`/`TlsSessionResumption`；按 §2.5 决策是否显式开启。
3. 四节点按 §6 新建升级前备份并记录 `BACKUP_DIR`/SHA256SUMS。
4. 用户确认部署窗口与逐节点授权；Node-30 使用跳板命令与 15 s 超时。
5. 升级后验证：`--version=0.2.5`、服务 active、面板上报恢复、TLS 握手、SIGTERM 排水、`journalctl`/面板错误为 0。

## 8. 清理与安全

- 生产节点仅写入过 `/tmp/v2node-install-preflight.sh` 与 `/tmp/v2node-install-help.out`（`--help` 验证），已删除；未触碰服务/配置/二进制/其它文件。
- 各节点 `/tmp` 中既有的 `systemd-private-*`、`v2node-rust-capability-*`、`v2node-rust.new` 等为历史遗留，**非本轮产物，未删除**。
- 未读取/输出任何 ApiKey/Token/面板凭据；报告不含生产 IP。
- 原始只读日志：`docs/test-evidence/deploy-preflight-2026-12-06/node{1,3,10,30}.log`（脚本经 SSH stdin 执行，未在节点落脚本文件）。

---

*报告生成：2026-12-06，只读预检。未重启服务、未改配置/二进制、未部署。*
