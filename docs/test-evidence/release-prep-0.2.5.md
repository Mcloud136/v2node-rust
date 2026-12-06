# v2node-rust v0.2.5 发布准备报告

- 日期：2026-12-06
- 基线：HEAD `69f1a4e`（v0.2.4）+ 未提交审计修复改动
- 目标版本：**v0.2.5**（正式 semver）
- 性质：**只做发布准备与验证**；本阶段未 commit / push / tag / 创建 Release / 部署
- 输入：`docs/test-evidence/final-acceptance-2026-12-06.md`、`docs/audit/2026-12-06-followup-review.md`、`docs/audit/2026-12-06-implementation-report.md`、`docs/audit/2026-12-06-release-review.md`、`CHANGELOG.md`、`README.md`、`docs/runbooks/`、`script/install.sh`

---

## 0. 本轮关闭的发布评审硬项

| 硬项 | 处置 | 证据 |
|---|---|---|
| 内网 IP 残留 | 删除 prep 报告与评审正文中的字面地址；全仓 grep 该内网地址字面值为 0 | `grep` 退出 1（见 §3.1） |
| harness 日志 | `docs/test-evidence/linux-2026-12-06/harness-scripts.log` 纳入发布集，文件首行加 `TEST-ONLY`；复核无真实 Token/私钥/密码/UUID | 文件头测试标注；Linux 最终验收引用不再悬空 |
| Linux 制品/arm64 | sops 构建 amd64 musl；`v2node-rust 0.2.5`、static-pie；arm64 明确未提供 | `dist/v2node-rust-linux-amd64.tar.gz`、`dist/v2node-rust`、`dist/SHA256SUMS` |

---

## 1. 版本一致性

| 项 | 结果 |
|---|---|
| `Cargo.toml` 根包 | `0.2.5` |
| `Cargo.lock` `v2node-rust` | `0.2.5`（仅此包版本变更） |
| `v2node-proto` | 保持 `0.1.0` |
| `crunchy` / `module-lattice` | 保持依赖版本 `0.2.4`，未修改 |
| release 二进制 | `./target/release/v2node-rust --version` → `v2node-rust 0.2.5` |
| README 顶部/安装/更新/版本策略示例 | 均为 `0.2.5` |
| 历史内容 | `README` 的“已实现（M1 / v0.2.4）”能力标题与 `CHANGELOG` v0.2.4 历史章节未改写 |

---

## 2. 文档变更

### 2.1 CHANGELOG

`CHANGELOG.md` 顶部新增 `## v0.2.5 - 2026-12-06`，包含：

- 概述：10 项审计修复；AUD-001/002 为 v0.2.4 引入的 P1 副作用；
- 修复列表：AUD-001、002、003、006、007、019、024、026、028、018（方案 A）；
- 显著升级说明：`TlsSessionResumption=false` 同时关闭 TLS1.2 session-id 与 TLS1.3 ticket；需要恢复显式设 `true`；`cert_mode=none` 不受影响；file/self 等自终止 TLS 节点增加完整握手开销；
- 配置上界表：relay 1 MiB / header 64 KiB / WS message 16 MiB / MaxConnections 1,000,000（0 不限制）；
- 暂缓项：AUD-005/016/021/025/030；
- 验证：Windows 220/0/1、Linux 222/0/1、e2e 14/14、T1/T2/T3/AUD-018/024/019，链接到证据报告。

### 2.2 Release 正文

新增 `docs/release-notes-0.2.5.md`（中文 GitHub Release 正文），包含概述、修复、升级说明、配置上界、暂缓项、绝对 URL 证据链接，以及：

- `v2node-rust-linux-amd64.tar.gz` SHA-256（已回填）：`98aa7b39124aa5beaa894c3a1540be882f8ad18977b3402a4c0457b80c026e07`
- `v2node-rust`（musl amd64）SHA-256（已回填）：`30935e5ece2dc8eb2b6530202238bf77ebb26c9ea97289992b6fddb3f627a4aa`
- **arm64 未提供**（D1 可选，后续）；不再承诺 `v2node-rust-linux-arm64.tar.gz`
- 源码/证据归档 SHA-256：留待 release-publish 阶段生成后填写

### 2.3 README

- 顶部“当前发布”与 GitHub Release 链接改为 `v0.2.5`（2026-12-06）。
- 安装示例 `script/install.sh 0.2.5`；管理命令 `v2node-rust update 0.2.5`。
- 版本策略示例改为 `0.2.5`。
- 历史 `M1 / v0.2.4` 能力标题与 v0.2.3/v0.2.4 性能历史保留，未伪造成新版本。

### 2.4 部署 Runbook

新增 `docs/runbooks/deploy-0.2.5.md`，覆盖：

- 升级前核对：AUD-028 四上界 vs 现网配置；`TlsSessionResumption` 与客户端矩阵；spool 路径/权限；面板连通与幂等；备份二进制/配置；
- 安装：`script/install.sh 0.2.5`、本地 tarball、`--local` 目录；`--version` 校验；
- 升级后检查：systemd/日志、面板上报与计费、TLS1.2/1.3 握手与恢复、连接上限、SIGTERM 排水；
- 回滚：上一版本二进制/配置与 tag `v0.2.4`；
- 明确“部署窗口需用户确认，未获授权不得执行”，并给出低峰维护窗模板。

### 2.5 实施报告措辞

`docs/audit/2026-12-06-implementation-report.md` §1 已限定为：

> 10 项采纳范围内 10/10 已实施；范围外 AUD-005/016/021/025/030 按 2026-12-06 决策暂缓。

---

## 3. 脱敏与排除

### 3.1 脱敏记录

| 文件 | 处理 |
|---|---|
| `docs/test-evidence/linux-final-2026-12-06.md` | 原内网地址已脱敏，不记录具体地址；仅保留 `build-host`/`sops` 别名 |
| `docs/audit/2026-12-06-release-review.md` | 评审正文中引用的内网地址字面值同步脱敏为“原内网地址”，保持全仓 grep 为 0 |
| `docs/test-evidence/audit-028/` | 新增 `README.md`，明确 `ApiKey: audit-test-only` 为 **TEST-ONLY** 假值；`config-oversize.out.log` 标注为修复前历史复现 |

扫描范围：`docs/audit/`、`docs/test-evidence/`。

- 未发现 `BEGIN * PRIVATE KEY`、SSH 私钥、UUID、Bearer/Token URL、真实密码或 Cloudflare/面板凭据。
- 保留的 IP 均为测试/文档地址：`127.0.0.1`、`198.18.255.x`（benchmark 测试网段）、`203.0.113.10`（TEST-NET-3）、`127.0.0.53`（systemd-resolved）。
- 长十六进制串均为 git commit / tar SHA-256 或 diff hash，无凭据。

### 3.2 排除项

- `get-packet.html`（未跟踪的临时抓包页面）。
- `target/`、构建产物、临时 tar/解包目录。
- `docs/test-evidence/linux-2026-12-06/harness-scripts.log`：**已纳入发布集**（按 2026-12-06 发布评审裁定），文件头已加 `TEST-ONLY` 标注；内容复核无真实 Token/私钥/密码/UUID 字面值。
- 任何含真实凭据的文件（扫描未发现）。

---

## 4. 拟入库文件清单

**合计 85 个文件：12 个已跟踪修改 + 73 个新增文件。**

### 4.1 已跟踪修改（12）

```text
Cargo.toml
Cargo.lock
CHANGELOG.md
README.md
crates/v2node-proto/src/encryption.rs
docs/optimization-plan-2026-12-04.md
src/config.rs
src/listener.rs
src/node.rs
src/panel.rs
src/tls.rs
src/vless.rs
```

### 4.2 新增：审计与复核（6）

```text
docs/audit/2026-12-06-performance-audit.md
docs/audit/2026-12-06-performance-audit-review.md
docs/audit/2026-12-06-patch-review.md
docs/audit/2026-12-06-followup-review.md
docs/audit/2026-12-06-implementation-report.md
docs/audit/2026-12-06-release-review.md
```

### 4.3 新增：发布文档（3）

```text
docs/release-notes-0.2.5.md
docs/runbooks/deploy-0.2.5.md
docs/test-evidence/release-prep-0.2.5.md
```

### 4.4 新增：验收报告（4）

```text
docs/test-evidence/baseline-2026-12-06.md
docs/test-evidence/final-2026-12-06.md
docs/test-evidence/final-acceptance-2026-12-06.md
docs/test-evidence/linux-final-2026-12-06.md
```

### 4.5 新增：AUD-028 夹具（7）

```text
docs/test-evidence/audit-028/README.md
docs/test-evidence/audit-028/config-backlog.json
docs/test-evidence/audit-028/config-backlog.out.log
docs/test-evidence/audit-028/config-lowbound.json
docs/test-evidence/audit-028/config-lowbound.out.log
docs/test-evidence/audit-028/config-oversize.json
docs/test-evidence/audit-028/config-oversize.out.log
```

### 4.6 新增：Windows 证据日志（28）

```text
docs/test-evidence/bench-l2-pump-2026-12-06.log
docs/test-evidence/bench-proto-2026-12-06.log
docs/test-evidence/build-debug-2026-12-06.log
docs/test-evidence/build-release-2026-12-06.log
docs/test-evidence/cargo-test-2026-12-06.log
docs/test-evidence/clippy-2026-12-06.log
docs/test-evidence/final-acceptance-build-release-2026-12-06.log
docs/test-evidence/final-acceptance-build-release-fresh-2026-12-06.log
docs/test-evidence/final-acceptance-clippy-2026-12-06.log
docs/test-evidence/final-acceptance-fmt-2026-12-06.log
docs/test-evidence/final-acceptance-targeted-tests-2026-12-06.log
docs/test-evidence/final-acceptance-test-2026-12-06.log
docs/test-evidence/final-aud-028-dynamic-2026-12-06.log
docs/test-evidence/final-bench-l2-pump-2026-12-06.log
docs/test-evidence/final-bench-l2-pump-run4-2026-12-06.log
docs/test-evidence/final-bench-l2-pump-runs-2026-12-06.log
docs/test-evidence/final-bench-proto-2026-12-06.log
docs/test-evidence/final-bench-proto-run2-2026-12-06.log
docs/test-evidence/final-build-debug-2026-12-06.log
docs/test-evidence/final-build-release-2026-12-06.log
docs/test-evidence/final-build-release-fresh-2026-12-06.log
docs/test-evidence/final-cargo-test-2026-12-06.log
docs/test-evidence/final-clippy-2026-12-06.log
docs/test-evidence/final-fmt-2026-12-06.log
docs/test-evidence/final-git-diff-check-2026-12-06.log
docs/test-evidence/final-targeted-tests-rounds-2026-12-06.log
docs/test-evidence/final-targeted-tests-rounds2-2026-12-06.log
docs/test-evidence/fmt-2026-12-06.log
```

### 4.7 新增：Linux 证据日志（25，已脱敏）

```text
docs/test-evidence/linux-2026-12-06/aud018-schemeA.log
docs/test-evidence/linux-2026-12-06/aud018-sess-supplement.log
docs/test-evidence/linux-2026-12-06/aud019-baseline-build.log
docs/test-evidence/linux-2026-12-06/aud019-l2-ab.log
docs/test-evidence/linux-2026-12-06/aud019-patched-build.log
docs/test-evidence/linux-2026-12-06/aud024-strace-run2.log
docs/test-evidence/linux-2026-12-06/aud024-strace-run3.log
docs/test-evidence/linux-2026-12-06/aud024-strace.log
docs/test-evidence/linux-2026-12-06/e2e-acme.log
docs/test-evidence/linux-2026-12-06/e2e-core.log
docs/test-evidence/linux-2026-12-06/e2e-main.log
docs/test-evidence/linux-2026-12-06/e2e-resilience-run2.log
docs/test-evidence/linux-2026-12-06/e2e-resilience-run3.log
docs/test-evidence/linux-2026-12-06/e2e-resilience.log
docs/test-evidence/linux-2026-12-06/e2e-xhttp-interop.log
docs/test-evidence/linux-2026-12-06/e2e-xhttp-smoke.log
docs/test-evidence/linux-2026-12-06/gates-build-debug.log
docs/test-evidence/linux-2026-12-06/gates-build-release.log
docs/test-evidence/linux-2026-12-06/gates-fmt-clippy.log
docs/test-evidence/linux-2026-12-06/gates-test.log
docs/test-evidence/linux-2026-12-06/harness-scripts.log
docs/test-evidence/linux-2026-12-06/t1-aud001.log
docs/test-evidence/linux-2026-12-06/t2-aud002.log
docs/test-evidence/linux-2026-12-06/t3-aud003-run2.log
docs/test-evidence/linux-2026-12-06/t3-aud003.log
```

### 4.8 最终显式 `git add` 清单

发布阶段按以下清单显式暂存；**禁止 `git add .` / `git add -A`**：

```bash
git add \
  Cargo.toml Cargo.lock CHANGELOG.md README.md \
  crates/v2node-proto/src/encryption.rs \
  docs/optimization-plan-2026-12-04.md \
  src/config.rs src/listener.rs src/node.rs src/panel.rs src/tls.rs src/vless.rs \
  docs/audit/2026-12-06-performance-audit.md \
  docs/audit/2026-12-06-performance-audit-review.md \
  docs/audit/2026-12-06-patch-review.md \
  docs/audit/2026-12-06-followup-review.md \
  docs/audit/2026-12-06-implementation-report.md \
  docs/audit/2026-12-06-release-review.md \
  docs/release-notes-0.2.5.md \
  docs/runbooks/deploy-0.2.5.md \
  docs/test-evidence/release-prep-0.2.5.md \
  docs/test-evidence/baseline-2026-12-06.md \
  docs/test-evidence/final-2026-12-06.md \
  docs/test-evidence/final-acceptance-2026-12-06.md \
  docs/test-evidence/linux-final-2026-12-06.md \
  docs/test-evidence/audit-028 \
  docs/test-evidence/*-2026-12-06.log \
  docs/test-evidence/linux-2026-12-06
```

明确排除（不得暂存）：

- `get-packet.html`
- `target/`
- `dist/`（本地制品与 `SHA256SUMS`，不入库）
- 任何临时 tar/解包目录、真实凭据文件。

暂存后核对：

```bash
git diff --cached --name-only | wc -l   # 85
git status --porcelain | grep -E '^\?\?'  # 仅应剩 get-packet.html 与 dist/
```

---

## 5. 验证结果

| 命令 | 退出码 | 结果 |
|---|---:|---|
| `cargo fmt --all` / `cargo fmt --all -- --check` | 0 | 无格式差异 |
| `cargo clippy --workspace --all-targets -- -D warnings` | 0 | 0 warning / 0 error |
| `cargo test --workspace` | 0 | **220 passed / 0 failed / 1 ignored** |
| `cargo build --release --workspace` | 0 | release 构建通过（1m 04s） |
| `./target/release/v2node-rust --version` | 0 | `v2node-rust 0.2.5` |
| `git diff --stat` | — | **12 files changed, 1098 insertions(+), 106 deletions(-)** |
| `git status --porcelain` | — | 12 个已跟踪修改；`dist/` 为本地制品（不入库）；其余未跟踪文件按 §4 清单管理 |
| `git add -n`（§4.8 显式清单） | 0 | 匹配 **85** 个文件；`git diff --cached --name-only` 为 0（index clean） |
| sops 源码 tar SHA-256（本地/远端一致；验收阶段历史快照，非最终证据归档 SHA） | 0 | `e95b7ceb0646190bd2821e45b3938644a7a7d442b2fe37ace2401d96bdf93ce6` |
| sops `cargo build --release --workspace --target x86_64-unknown-linux-musl` | 0 | 2m 07s；`v2node-rust 0.2.5` |
| musl 二进制检查 | 0 | `static-pie linked, stripped`；`ldd` → `statically linked` |
| amd64 tar SHA-256（sops + Windows 复算一致） | 0 | `98aa7b39124aa5beaa894c3a1540be882f8ad18977b3402a4c0457b80c026e07` |
| musl `v2node-rust` SHA-256（sops + Windows 复算一致） | 0 | `30935e5ece2dc8eb2b6530202238bf77ebb26c9ea97289992b6fddb3f627a4aa` |
| Windows `target/release/v2node-rust` SHA-256 | — | `f8097cb648d04efd0ea8687d64121e899de21f9bb5f1112536ed5d48ea95a8a3`（非 Linux 资产） |

制品（`dist/`，不入库）：

| 文件 | 大小 |
|---|---:|
| `dist/v2node-rust-linux-amd64.tar.gz` | 10M |
| `dist/v2node-rust` | 12M |
| `dist/SHA256SUMS` | 175 B |

Linux 验收数据引用既有证据，不在本阶段重跑：

- Linux 质量门禁 **222 passed / 0 failed / 1 ignored**（+2 个 `cfg(unix)` 测试）；
- e2e **14/14**；
- T1 `251.7 ms` 关闭、无残留；T2 `10 / +1 / +10` 推送与 spool 状态；T3 峰值 104 线程 / 2816 查询；
- AUD-018 false 双协议全 `New`、true TLS1.2/1.3 `Reused`；AUD-024 证书 IO 在 blocking 线程；AUD-019 L2 5+5 轮无回退。

详见 `docs/test-evidence/final-acceptance-2026-12-06.md` 与 `docs/test-evidence/linux-final-2026-12-06.md`。

---

## 6. 发布阶段注意事项

1. **本阶段不执行发布动作**：未 commit / push / tag / Release / 部署。
2. 后续获授权后的建议顺序：
   - 复核拟入库清单（§4），确认仅排除 `get-packet.html`、`target/`、`dist/` 与临时文件；`harness-scripts.log` 已按评审裁定纳入；
   - commit → push main → 等 CI `quality` 绿 → 打 annotated tag `v0.2.5` → push tag → 创建 GitHub Release；
   - amd64 musl 制品已在 sops 生成并回填 SHA；**arm64 未提供**（D1 可选，后续）；
   - 以 `docs/release-notes-0.2.5.md` 为正文创建 GitHub Release，上传 `dist/v2node-rust-linux-amd64.tar.gz`、`dist/v2node-rust` 与 `SHA256SUMS`；
   - 校验 Release 资产与 `script/install.sh 0.2.5` 安装路径。
3. **制品命名**：`script/install.sh` 使用 `v2node-rust-linux-${ARCH}.tar.gz`；本版本只提供 `amd64`。
4. **Windows release 二进制不是 Linux 发布资产**：正式制品为 sops 上的 musl static-pie；Windows `target/release/v2node-rust` 仅用于本机验证。
5. **部署需单独授权**：`docs/runbooks/deploy-0.2.5.md` 的窗口模板不构成部署授权；生产变更需用户逐项确认。
6. **AUD-018 升级风险**：发布说明已在 CHANGELOG/release notes/runbook 显著标注；`cert_mode=none` 不受影响，file/self 等自终止 TLS 节点默认会失去 TLS1.2 恢复。

---

## 7. 遗留阻塞项

1. 发布动作（commit/push/tag/Release）需用户对下一阶段的明确执行授权；本阶段未执行。
2. 源码/证据归档 SHA-256 需在 release-publish 阶段生成后填写；amd64 tar 与 musl 二进制 SHA 已回填。
3. 生产部署未授权；部署窗口需用户确认。
4. **arm64 未提供**（D1 可选，后续）；README 的命名约定保留但本版本不发布 arm64 资产。
5. 无代码/测试阻塞项；Windows 220/0/1 与 Linux 222/0/1、e2e 14/14 证据齐备。

---

*报告生成：2026-12-06；未 commit/push/tag/Release/部署。*
