# 部署 Runbook：v2node-rust v0.2.5

- 适用版本：v0.2.5（2026-12-06 正式 semver）
- 性质：发布准备文档。**部署窗口与生产变更需用户逐项确认；未获授权不得执行任何节点部署。**
- 关联：[发布说明](../release-notes-0.2.5.md)、[变更日志](../../CHANGELOG.md)、[最终验收报告](../test-evidence/final-acceptance-2026-12-06.md)

## 1. 升级前核对（全部通过才进入部署窗口）

### 1.1 配置上界（AUD-028）

逐节点读取 `/etc/v2node-rust/config.json`（或 `V2NODE_RUST_CONFIG` 指定路径），确认：

| 字段 | 允许上界 | 默认值 |
|---|---:|---:|
| `Runtime.RelayBufferSize` | 1 MiB（1048576） | 32768 |
| `Runtime.WsMaxHeaderBytes` | 64 KiB（65536） | 8192 |
| `Runtime.WsMaxMessageBytes` | 16 MiB（16777216） | 1048576 |
| `Runtime.MaxConnections` | 1,000,000（`0` 为不限制） | 4096 |

> 超界配置在 v0.2.5 启动或热更新时会被拒绝。若现网存在超界值，先按容量目标下调，得到用户确认后再升级。

可选静态检查（不会启动服务）：

```bash
sudo python3 - <<'PY'
import json
p="/etc/v2node-rust/config.json"
rt=json.load(open(p)).get("Runtime",{})
limits={"RelayBufferSize":1048576,"WsMaxHeaderBytes":65536,"WsMaxMessageBytes":16777216,"MaxConnections":1000000}
for k,limit in limits.items():
    v=rt.get(k)
    if v is not None:
        print(f"{k}={v} limit={limit} {'OK' if v <= limit else 'REJECT'}")
PY
```

### 1.2 TLS 会话恢复（AUD-018 方案 A）

- `Runtime.TlsSessionResumption=false`（默认）在 v0.2.5 中**同时关闭** TLS1.3 ticket 与 TLS1.2 session-id。
- `cert_mode=none`（Cloudflare 等上游终止 TLS）不受影响，可保持 false。
- `cert_mode=file/self/remote/dns/http` 且希望保留重连恢复的节点，必须显式设为 `true`；否则 TLS1.2 客户端每次完整握手，握手 CPU/延迟上升（不会连接失败）。
- 结合客户端矩阵确认（Xray/MClash/Clash Verge 等）。若不确定，先按节点现有配置记录，升级后观察握手延迟与 CPU。

### 1.3 spool 与权限

- 若配置 `Runtime.TrafficSpoolPath`：
  - 目录存在、运行用户可写；建议 `/var/lib/v2node-rust/`，属主与 `v2node-rust` 运行用户一致。
  - 文件权限 `0600`、目录 `0700`；避免 NFS/CIFS。
  - 确认磁盘余量可容纳当前积压（`ls -lh <spool>`）。
- 未配置 spool 时，发送前强落盘屏障不生效（仅内存队列）。

### 1.4 面板与幂等

- 面板 API 可达（HTTPS/证书/Token 有效）；确认 `X-V2Node-Batch-Id` 支持情况与 `Runtime.PushIdempotency` 取值一致。
- 面板侧 token/节点 ID 与当前节点匹配；避免与 Go 版 `v2node` 同时运行同一节点。

### 1.5 备份

```bash
sudo cp -a /usr/local/v2node/v2node-rust /usr/local/v2node/v2node-rust.pre-0.2.5
sudo cp -a /etc/v2node-rust/config.json /etc/v2node-rust/config.json.pre-0.2.5
# 记录当前版本与 tag
/usr/local/v2node/v2node-rust --version
```

## 2. 安装 / 升级

### 2.1 GitHub Release

```bash
sudo -E bash script/install.sh 0.2.5
# 或
sudo v2node-rust update 0.2.5
```

### 2.2 本地 tarball / 目录（离线/灰度）

> 实测（2026-12-06）：`install.sh --local` 只接受二进制或**解包目录**，不接受 tar.gz。

```bash
# 1) 先解包
mkdir -p /tmp/v2node-0.2.5
tar -xzf /path/to/v2node-rust-linux-amd64.tar.gz -C /tmp/v2node-0.2.5

# 2) 从解包目录安装；仅当节点已启用 xhttp-gateway 时追加 --with-gateway
sudo bash script/install.sh --local /tmp/v2node-0.2.5
# sudo bash script/install.sh --local /tmp/v2node-0.2.5 --with-gateway
```

本地目录安装（包含 `v2node-rust`、`gen_x25519`、`vless_probe`、`xhttp_gateway`）：

```bash
sudo bash script/install.sh --local /path/to/release-dir
```

### 2.3 校验

```bash
/usr/local/v2node/v2node-rust --version
# 期望输出包含 0.2.5
systemctl status v2node-rust --no-pager
```

## 3. 升级后检查（每节点）

1. **服务与日志**
   ```bash
   systemctl status v2node-rust --no-pager
   journalctl -u v2node-rust -n 100 --no-pager
   ```
   确认无 `config reload rejected`、`traffic spool`、listener/TLS 启动错误。
2. **面板上报与计费**
   - 面板节点在线、用户列表拉取正常。
   - 观察 1–2 个推送窗口的流量增长；`PushIdempotency=true` 时确认批次 ID 去重生效。
   - 若配置 spool，确认文件大小不持续增长、无 `Sending` 残留（重启后不应重放已确认批）。
3. **TLS 握手与恢复**（自终止 TLS 节点）
   ```bash
   openssl s_client -connect 127.0.0.1:<port> -servername <server_name> -tls1_2 -reconnect </dev/null 2>/dev/null | grep -E '^(New|Reused),'
   openssl s_client -connect 127.0.0.1:<port> -servername <server_name> -tls1_3 -reconnect </dev/null 2>/dev/null | grep -E '^(New|Reused),'
   ```
   - `TlsSessionResumption=false`：全部 `New`。
   - `TlsSessionResumption=true`：首条 `New`，后续 `Reused`。
   - 确认客户端实际握手成功（非仅 TCP 可达）。
4. **连接上限**
   - 观察启动日志 `connection buffer capacity estimate` 与 `ConnectionLimiter` 指标。
   - `MaxConnections` 热更新后新接入受限、已有连接不被强制断开。
5. **SIGTERM 排水**
   ```bash
   sudo systemctl restart v2node-rust
   journalctl -u v2node-rust -n 80 --no-pager
   ```
   确认在 `DrainTimeoutSecs + 约 2 s` 内退出，流量 counters 冲洗进上报/spool，重启后无 `Sending` 残留。
6. **回滚**
   - 若出现阻塞性异常：
     ```bash
     sudo systemctl stop v2node-rust
     sudo cp -a /usr/local/v2node/v2node-rust.pre-0.2.5 /usr/local/v2node/v2node-rust
     sudo cp -a /etc/v2node-rust/config.json.pre-0.2.5 /etc/v2node-rust/config.json
     sudo systemctl start v2node-rust
     ```
   - 或按 tag 回退：`v0.2.4`（上一正式版本）。回滚后确认面板计费与 spool 状态。

## 4. 部署窗口

- **部署窗口需用户确认；未获授权不得执行。**
- 建议模板（低峰维护窗）：
  - 时间：业务低峰（如凌晨 02:00–04:00，避开结算/批量任务）；
  - 范围：逐节点串行，单节点预估 5–10 分钟（含重启与检查）；
  - 变更前：完成 §1 全部核对与备份；
  - 变更中：每节点执行 §2–§3，异常立即停止并按 §3.6 回滚；
  - 变更后：观察至少 2 个推送窗口与 30 分钟错误日志，记录版本、SHA、面板计费对比；
  - 回滚窗口：保留上一版本二进制与配置至少 7 天。
