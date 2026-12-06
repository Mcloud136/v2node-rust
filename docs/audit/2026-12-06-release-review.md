# v2node-rust v0.2.5 发布集独立评审报告

- 评审日期：2026-12-06
- 代码基线：HEAD `69f1a4e` + 未提交发布准备改动（12 个已跟踪文件，+1096/−106；外加拟入库/排除的未跟踪文件）
- 目标版本：**v0.2.5**
- 评审性质：**只读**。未修改任何文件、未 commit/push/tag/Release、未部署。唯一新增文件为本报告。
- 评审依据：`docs/test-evidence/release-prep-0.2.5.md`、`docs/release-notes-0.2.5.md`、`docs/runbooks/deploy-0.2.5.md`、`CHANGELOG.md`、`README.md`、`Cargo.toml`/`Cargo.lock`、`git diff`/`git status --porcelain`、2026-12-06 审计/验收报告及 Linux 证据。
- 独立环境：Windows 11 x64，rustc/cargo 1.100.0；Linux 数据引用既有 `docs/test-evidence/linux-final-2026-12-06.md`，本阶段未远程复跑。

---

## 1. 结论总表

| # | 评审项 | 结论 | 关键证据 |
|---|---|---|---|
| 1 | 版本一致性 | **通过** | `Cargo.toml:30` 0.2.5；`Cargo.lock:3211-3212` 仅 `v2node-rust` 0.2.5；`v2node-proto` 0.1.0；`crunchy`/`module-lattice` 0.2.4；`target/release/v2node-rust --version` = `v2node-rust 0.2.5`。 |
| 2 | 升级说明准确性 | **通过** | CHANGELOG §v0.2.5 与 release notes 均覆盖 AUD-018 方案 A、AUD-028 四上界/0、AUD-001/002 P1 副作用、五项暂缓；表述与代码/用户决策一致，不会误导为“必须升级”。 |
| 3 | Runbook 完整性 | **通过** | `docs/runbooks/deploy-0.2.5.md` 覆盖升级前核对（AUD-028/018/spool/面板/备份）、安装/升级、升级后验证（TLS `New/Reused`、SIGTERM、spool）、回滚、窗口模板；“未授权不得部署”明确。 |
| 4 | 证据与脱敏 | **需修正** | `docs/test-evidence/release-prep-0.2.5.md:78` 仍含字面内网地址；`harness-scripts.log` 被排除但被 Linux 最终验收引用 3 处；其余无 UUID/私钥/真实 Token/密码（扫描见 §3.4）。 |
| 5 | harness 日志裁定 | **需修正** | `harness-scripts.log`（1153 行）不应静默排除；应入库（建议）或作为 Release 证据资产并更新引用；内容无敏感值，仅 `test-only`/localhost。 |
| 6 | 范围纪律 | **通过** | 12 个已跟踪文件与预期一致；无 Cargo 依赖变更、无协议格式改动、无额外重构；`git diff --cached` 为空（index clean）。 |
| 7 | 独立验证 | **通过** | fmt/clippy/test 220/0/1/build 全 0；release 二进制 0.2.5；`git diff --check` 0。 |
| 8 | 发布执行可行性 | **部分通过** | SHA 占位清晰；但当前无 Linux 0.2.5 musl amd64/arm64 制品证据（Linux 验收版本为 0.2.4），arm64 承诺需核实；release notes 相对链接建议改绝对 URL。 |

**计数**：通过 5；部分通过 1；需修正 2。

---

## 2. 逐项详述

### 2.1 版本一致性（通过）

- 根包：`Cargo.toml:30 version = "0.2.5"`；`Cargo.lock:3211-3212` 仅 `v2node-rust` 从 0.2.4→0.2.5，diff 为 1 行；其他包未变。
- `v2node-proto`：`crates/v2node-proto/Cargo.toml:3 version = "0.1.0"`，符合要求。
- `crunchy` 0.2.4（`Cargo.lock:642-643`）、`module-lattice` 0.2.4（`:1582-1583`）保持，符合要求。
- README：顶层“当前发布 v0.2.5”、Release 链接、`script/install.sh 0.2.5`、`v2node-rust update 0.2.5`、版本策略示例均为 0.2.5；`README:9` 的“已实现（M1 / v0.2.4）”为历史能力标题，prep 已声明保留，不构成版本号不一致（可考虑下一版改为“M1（v0.2.4 能力，v0.2.5 修复）”）。
- CHANGELOG 顶部 `## v0.2.5 - 2026-12-06`；release notes 与 CHANGELOG 的修复列表、升级说明、上界、暂缓项、验证数字一致，无矛盾。
- `./target/release/v2node-rust --version` 独立复跑：`v2node-rust 0.2.5`。

### 2.2 升级说明准确性（通过）

CHANGELOG/release notes 均明确：

- **AUD-018 方案 A**：`TlsSessionResumption=false`（默认）同时关闭 TLS1.3 ticket 与 TLS1.2 session-id；`true` 两者开启；`cert_mode=none`（Cloudflare 终止 TLS）不受影响；file/self/remote/dns/http 自终止 TLS 节点会增加完整握手 CPU/延迟，但不会连接失败；TLS1.3 0-RTT 随 ticket 关闭；开关不是吊销，false→true 旧缓存可能重新可用，强制失效需重启。
- **AUD-028**：relay 1 MiB / header 64 KiB / WS message 16 MiB / MaxConnections 1,000,000；`0` 不限制；超界配置启动/热更新拒绝；升级前核对。
- **AUD-001/002**：明确为 v0.2.4 引入的 P1 副作用；修复描述与代码一致。
- **AUD-005/016/021/025/030**：明确暂缓，未包含本版本。

未发现会让运维误以为“必须升级”或遗漏 AUD-018/AUD-028 决策的表述。**建议**：release notes 的 e2e “14/14”可补一句 resilience 2/3 轮、首轮为 harness 计时异常的说明（Linux 最终验收已诚实记录），避免读者误解为 14 个脚本均一次通过。

### 2.3 Runbook 完整性（通过）

`docs/runbooks/deploy-0.2.5.md`：

- §1 升级前核对：AUD-028 四上界（含 `0` 语义）、AUD-018 TLS 恢复决策、spool 权限、面板/幂等、备份；给出只读 Python 上界检查。
- §2 安装/升级：GitHub Release、`--local` tarball/目录、版本与 `systemctl status` 校验。
- §3 升级后检查：服务/日志、面板上报与 spool、TLS `New/Reused`、连接上限、SIGTERM 排水、回滚（二进制/config 备份、v0.2.4 tag）。
- §4 窗口模板：低峰、逐节点、观察 2 个推送窗口/30 分钟、回滚窗口 7 天。
- “未获授权不得执行任何节点部署”在开头和 §4 明确。

**小建议**：上界检查脚本硬编码 `/etc/v2node-rust/config.json`，与正文“或 `V2NODE_RUST_CONFIG`”不完全一致；可把路径做成参数，避免自定义路径节点误判。另建议在 §1 增加 systemd 核对：`systemctl show -p TimeoutStopSec` 必须大于 `DrainTimeoutSecs + 2s`，并核对 `LimitNOFILE`/`somaxconn` 与连接上限匹配（README 已有口径，runbook 可显式化）。

### 2.4 证据与脱敏（需修正）

**未通过项：内网地址字面值未清零。**

- `grep -RIn "192\\.168\\." docs/audit docs/test-evidence README.md CHANGELOG.md docs/release-notes-0.2.5.md docs/runbooks` 仅命中：
  `docs/test-evidence/release-prep-0.2.5.md:78`：
  “`docs/test-evidence/linux-final-2026-12-06.md` | 原内网地址 → `build-host`；保留 `sops` 别名”。
  即使是“脱敏说明”，字面 IP 仍会被提交；应改为“原地址已脱敏，不记录”或仅保留 `build-host`/`sops` 别名。
- 其他扫描结果：
  - **私钥块 / SSH 私钥**：0 命中；
  - **UUID**：docs/audit + docs/test-evidence 0 命中（harness 使用 `UUID=$(python3 ...)` 生成变量，无实际值）；
  - **Token/密码/凭据**：仅 `audit-028` 的 `ApiKey: audit-test-only`（README 明确 TEST-ONLY）、`docs/test-evidence/final/redact-selftest.txt` 的 `<redacted>` 样例、harness 的 `ApiKey: test-only`（本地 mock 面板）；无真实凭据；
  - **`get-packet.html`**：未跟踪且不在 prep 拟入库清单；但未被 `.gitignore` 忽略，commit 时必须显式 add 清单，避免 `git add -A` 误入；
  - **`target/`**：未出现在 status，已忽略；临时 harness/远端目录已清理（Linux 报告 §11）。
- **拟入库数量**：prep §4 为 12 已跟踪 + 71 新增 = 83；评审开始时 `git ls-files --others --exclude-standard` 为 73：71 个拟入库 + `harness-scripts.log`（当前排除）+ `get-packet.html`（排除）。本报告（`2026-12-06-release-review.md`）是评审新增的第 74 个未跟踪文件，不在 prep §4 的 71 个清单中；若随发布归档，prep 需再 +1（并且若 harness 入库再 +1）。

**AUD-028 夹具**：`docs/test-evidence/audit-028/README.md` 明确 “TEST-ONLY”，`ApiKey: audit-test-only`，`ApiHost` 为 `127.0.0.1:9`；`config-oversize.out.log` 标注为修复前历史复现。符合脱敏要求。

### 2.5 harness 日志裁定（需修正）

**文件**：`docs/test-evidence/linux-2026-12-06/harness-scripts.log`（1153 行，T1/T2/T3/AUD-018/024 的完整复现脚本与命令）。

**现状问题**：

- prep §3.2 将其排除（“临时脚本/harness 不入库”），但 `docs/test-evidence/linux-final-2026-12-06.md` 在 3 处引用它：
  - `:69` “harness 见 `harness-scripts.log`”；
  - `:111` “脚本见 `harness-scripts.log`”；
  - `:227`/`:255` “完整脚本见/临时 harness 全文”。
  排除后仓库内引用悬空，无法按报告复现 T1/T2/T3/AUD-018/024；用户明确要求“保留 Linux 证据与验收报告随发布归档”，静默排除不满足。

**敏感值核对**：

- 无 `BEGIN * PRIVATE KEY`、SSH 私钥、UUID 实际值、Bearer/Token URL、真实密码、Cloudflare/面板凭据；
- 仅含 `ApiKey: "test-only"`、`127.0.0.1:$PANEL`、`/tmp`/`/opt/v2node-rust-acceptance-2026-12-06` 本地路径，以及 `UUID=$(python3 ...)` 生成表达式；
- `grep` 未发现内网 IP 字面值、`sops`/ssh/scp 主机地址或真实凭据。

**裁定**：

1. **首选：入库**（`docs/test-evidence/linux-2026-12-06/harness-scripts.log`），在文件头加 `TEST-ONLY / no real credentials` 标注；更新 prep 的 71→72、83→84，并保留 Linux 最终验收的引用。理由：仓库已包含 24 个 Linux 日志，harness 是唯一完整复现；无敏感值；引用闭环。
2. **次选：仅入 GitHub Release 证据资产**（脱敏后），但必须把 Linux 最终验收中的 3 处相对引用改为 Release 资产绝对 URL，并在 prep 中说明；否则同样悬空。
3. **不接受静默排除**：它直接违反用户“保留 Linux 证据”的要求，并使验收报告引用不可用。

### 2.6 范围纪律（通过）

- `git diff --name-only` 12 文件：`Cargo.toml`、`Cargo.lock`、`CHANGELOG.md`、`README.md`、`crates/v2node-proto/src/encryption.rs`、`docs/optimization-plan-2026-12-04.md`、`src/config.rs`、`src/listener.rs`、`src/node.rs`、`src/panel.rs`、`src/tls.rs`、`src/vless.rs`；全部为版本/文档/既定 10 项修复，无不相关重构。
- 无 Cargo 依赖变更（`Cargo.lock` 仅 `v2node-rust` 版本 1 行；`Cargo.toml` 仅版本 1 行）；无协议线格式改动；未实施 AUD-005/016/021/025/030。
- `git diff --cached` 为空，index clean；未 `git add`。
- 未修改既有审计/复核/补丁评审/基线/最终验收报告；新增 `release-notes`/`runbook`/`release-prep` 属发布文档。
- **排除项**：`get-packet.html` 未跟踪但不在拟入库清单；`target/` 未出现；harness 见 §2.5（当前排除，建议修正）。

### 2.7 独立验证（通过）

| 命令 | 退出码 | 结果 |
|---|---:|---|
| `cargo fmt --all -- --check` | 0 | 无输出 |
| `cargo clippy --workspace --all-targets -- -D warnings` | 0 | 0 warning / 0 error |
| `cargo test --workspace` | 0 | **220 passed / 0 failed / 1 ignored** |
| `cargo build --release --workspace` | 0 | 通过 |
| `./target/release/v2node-rust --version` | 0 | **v2node-rust 0.2.5** |
| `git diff --check` | 0 | 无 whitespace error（仅 CRLF 提示） |

计数明细：proto lib 12、契约 9、rust lib 17、main 174（1 ignored）、gateway 5、doc 3 = **220**，与 prep/release notes 的 Windows 数字一致。Linux 222/0/1 与 e2e 14/14 引用 `docs/test-evidence/linux-final-2026-12-06.md`，本阶段未远程复跑（不冒充独立结果）。

### 2.8 发布执行可行性（部分通过）

- **SHA 占位**：release notes 四项 `<发布阶段填写>` 清晰，未伪造；符合发布前回填流程。
- **musl/arm64**：
  - 发布 notes/README 承诺 `v2node-rust-linux-amd64.tar.gz` 与 `arm64.tar.gz`；
  - 当前仓库证据中的 Linux 最终验收 `--version` 是 **0.2.4**（`:16`，质量门禁阶段 `:31` 222 测试），`release-prep` 明确“musl amd64/arm64 制品与 SHA 尚未生成/回填”；
  - **没有 amd64/arm64 musl 0.2.5 构建或 `rustup target list` 证据**。用户口头/任务说明“musl 目标在 sops 可用”需在发布阶段实际验证：`rustup target list --installed` + 两次 cross build + `--version`；若 arm64 不可用，必须从 release notes/README/Release 资产中移除 arm64 承诺或标注 unsupported。
- **Release 正文链接**：`docs/release-notes-0.2.5.md` 使用 `test-evidence/...`、`runbooks/...` 相对路径；在仓库内从 `docs/` 解析正确，但作为 GitHub Release 正文时相对链接可能解析到 Release 页面而非仓库 tag。建议改为绝对 URL：
  `https://github.com/Mcloud136/v2node-rust/blob/v0.2.5/docs/...`，并在创建 Release 后点击验证。
- **CI**：`.github/workflows/rust.yml` 会在 push main 执行 fmt/clippy/build/test + capability vector；本次代码已有 Linux 222 证据，**只读判断不会因本次提交失败**。CI 不构建 musl/Release，故不覆盖发布资产；action 版本（checkout@v4、rust-cache@v2）可按仓库规范再评估，不构成本次阻塞。
- **tag/commit**：尚未创建，符合 prep；index clean。

---

## 3. 必须修正项（发布前）

1. **删除 `docs/test-evidence/release-prep-0.2.5.md:78` 的内网地址字面值**（改为“原地址已脱敏/不记录”）。这是唯一命中的私网 IP，当前“已清零”声明不成立。
2. **harness 日志处置**：按 §2.5 首选入库并加 `TEST-ONLY` 标注，更新 prep 的 71→72/83→84；或作为 Release 证据资产并更新 Linux 最终验收 3 处引用。不得静默排除。
3. **Linux 0.2.5 制品**：在 sops 生成/验证 musl `amd64` 与 `arm64`（或移除 arm64 承诺），跑 `--version` 为 `v2node-rust 0.2.5`，回填 release notes 四项 SHA；当前 Linux 验收为 0.2.4 标签，不能直接作为 0.2.5 资产证据。
4. **Release 正文链接**：将 `test-evidence/...`/`runbooks/...` 改为绝对 tag URL，或在创建 Release 后逐项验证；否则证据链接可能在 Release 页面 404。
5. **提交清单**：使用显式 `git add` 清单，排除 `get-packet.html`、`target/` 与（若最终决定排除的）harness；当前无 staged 文件，保持 index clean。

## 4. 建议项（非阻塞）

- `README:9` 的“已实现（M1 / v0.2.4）”历史标题可在 v0.2.5 后更新为“M1（v0.2.4 能力，v0.2.5 修复）”，避免读者误以为 README 未更新。
- Runbook 的 AUD-028 Python 检查把配置路径参数化，覆盖 `V2NODE_RUST_CONFIG`。
- Release notes 的 e2e “14/14”加一句 resilience 2/3 轮、首轮 harness 计时异常说明（Linux 最终验收已诚实记录）。
- CI action 版本按仓库“最新稳定”规范复核；不阻塞本次发布。
- 发布后核对 `script/install.sh 0.2.5` 的 GitHub Release 资产名与 SHA，确保 amd64/arm64 命名一致。

## 5. 是否建议进入 release-publish

**暂不建议直接进入 release-publish。** 版本/升级说明/runbook/范围/质量门禁均已通过，但存在三个发布前硬项：

1. 内网地址字面值未清零（脱敏声明与实际不符）；
2. harness 日志处置导致 Linux 验收引用悬空，且与用户“保留 Linux 证据”要求冲突；
3. Linux 0.2.5 musl amd64/arm64 制品与 SHA 未生成；arm64 承诺未核实。

完成上述 3 项（以及 Release 正文链接验证）后，可进入 release-publish；CI 只读判断不会因本次提交失败。**在生产部署前仍需按 runbook 获取逐项授权**。

---

*评审报告结束。未修改任何文件；未 commit/push/tag/Release；未部署。*

---

## 第二轮复核跟进（2026-12-06）

> 范围：只核上轮 3 个硬项（IP、harness、arm64/SHA）与发布集完整性、绝对链接、门禁、SHA 循环依赖/发布顺序。保留上轮结论与 ID，不改历史。

### 1. 硬项结论

| # | 上轮硬项 | 结论 | 证据 |
|---|---|---|---|
| 1 | 内网地址清零 | **已关闭** | 全仓 grep 该内网地址字面值（排除 `.git`/`target`，含 `dist`/`get-packet`）**0 命中**；`release-prep`、`release-review`、`linux-final` 均已改为“原内网地址/已脱敏”，无字面值。 |
| 2 | harness 入库/引用/脱敏 | **已关闭（84 集内）** | `docs/test-evidence/linux-2026-12-06/harness-scripts.log` 首行 `# TEST-ONLY ... no real credentials`；prep §4.7 已含 25 个 Linux 日志（含 harness），`linux-final` 的 `:69/:111/:227/:255` 引用不再悬空；正文无真实 Token/私钥/密码/UUID 字面值，仅 `ApiKey: test-only`、localhost、`/opt/...` 本地路径与 `UUID=$(python3 ...)` 生成表达式。 |
| 3 | arm64 与 SHA | **已关闭** | release notes 明确“**arm64 未提供**（D1 可选，后续）”，无 arm64 SHA 占位；`sha256sum` 实测：amd64 tar `98aa7b39…026e07`、musl 二进制 `30935e5e…27a4aa`，与 `dist/SHA256SUMS`/release notes 一致；`tar -tzf` = 5 文件（`v2node-rust`、`gen_x25519`、`vless_probe`、`xhttp_gateway`、`config.example.json`）；`file` = `ELF 64-bit ... static-pie linked, stripped`；在 `dist/` 内 `sha256sum -c SHA256SUMS` 通过。 |
| 4 | Release 正文绝对链接 | **已关闭** | release notes 的最终验收、Linux 最终验收、runbook 三处均为 `https://github.com/Mcloud136/v2node-rust/blob/v0.2.5/docs/...`；三个目标文件均在发布集（final-acceptance/linux-final/runbook）；tag 未创建前 404 属预期。 |
| 5 | 发布集清单/84→85 | **已裁定，需同步计数** | prep 当前 §4/§5 为 **84**（12 已跟踪 + 72 新增，含 harness）；§4.8 显式 add 注释写 **85**，正文清单未含 `release-review`，存在 84/85 不一致。`git add -n`（prep 原清单）匹配 **84**；加入 `docs/audit/2026-12-06-release-review.md` 后匹配 **85**（已实测），`git diff --cached` 仍为 0。 |
| 6 | 质量门禁 | **已关闭** | `cargo fmt --all -- --check` 0；`clippy -D warnings` 0；`cargo test --workspace` **220 passed / 0 failed / 1 ignored**；`cargo build --release --workspace` 0；`./target/release/v2node-rust --version` = **v2node-rust 0.2.5**；`git diff --check` 0。 |
| 7 | 证据 SHA 循环/发布顺序 | **仍需修正（流程）** | release notes 末条“源码/证据归档 SHA-256：待 release-publish 阶段生成后填写”若填回**已提交** release notes，会导致源码/证据归档（包含该文件）的 SHA 自引用；源码/证据归档 SHA 应写入 GitHub Release 正文/资产列表，不写入已提交 release notes。prep 的 `e95b7…` 与 `linux-final` 的 `5ce69…` 是验收阶段源码 tar 的历史快照，不能当作最终证据归档 SHA。发布顺序应补“CI green 后再 tag/Release”。 |

**硬项关闭计数：6/7 已关闭**（1–6）；**第 7 项为发布执行流程修正**，不属于代码/制品阻塞。

### 2. `release-review` 报告入库裁定

**同意入库。** 理由：

- `docs/audit/2026-12-06-release-review.md` 是审计链的一部分（性能审计→复核→补丁复核→followup→release review），记录了发布前硬项、IP 脱敏裁定与 harness 裁定；不入库会断链。
- 文件已无该内网地址字面值，无真实 Token/私钥/密码/UUID；仅包含本地路径与测试别名。
- 若入库，最终发布集为 **12 已跟踪 + 72 新增 + 1 release-review = 85 文件**；prep §4/§5 的 84 与 §4.8 的 `#85` 必须统一为 85，显式 add 清单加入 `docs/audit/2026-12-06-release-review.md`。
- 该文件不包含源码/证据归档 SHA，不引入新的循环依赖。

### 3. 发布集最终计数

- 当前 prep 清单（不含 release-review）：**84**；`git add -n` 实测 84。
- 本轮裁定后（含 release-review）：**85**；`git add -n` 实测 85，`git diff --cached` 0，index clean。
- 排除：`get-packet.html`、`target/`、`dist/` 与临时文件；未改变。
- `harness-scripts.log` 已在 84/85 中（Linux 25 个日志）；`release-review` 为唯一 +1。

### 4. 仍需修正/发布执行注意

1. **prep 计数/清单同步**：将 `docs/test-evidence/release-prep-0.2.5.md` §4 的 84 与 §5 `git add -n` 的 84 更新为 **85**，并在 §4.2/§4.8 加入 `docs/audit/2026-12-06-release-review.md`。不修改 prep 也可由 publish 显式 add 该文件，但必须保证实际入库 85 与报告一致。
2. **源码/证据归档 SHA 不入已提交 release notes**：release notes 末条占位应改为“源码/证据归档 SHA 见 Release 资产列表/SHA256SUMS”，或在 Release 正文中填写；**不要**把最终归档 SHA 写回已提交的 docs/release-notes。二进制/tar SHA 不构成循环，可保留。prep/Linux 报告中的 `e95b7…`、`5ce69…` 是验收阶段历史 tar 快照，建议加“历史快照，不是最终证据归档”注解。
3. **发布顺序**：commit → push main → 等 CI `quality` 绿→ 打 tag `v0.2.5`（tag 同一 commit）→ push tag → 创建 Release；当前 prep 的 commit→push→tag 顺序未显式写“等 CI”，建议补上。CI 只读判断不会因本次提交失败。
4. **README arm64**：README 的发布资产命名约定仍列 arm64；本版本 release notes 已明确不提供 arm64，建议在 README 当前发布/资产段加一句“v0.2.5 仅发布 amd64”，避免 arm64 用户按约定寻找不存在的资产。
5. **可选**：将 release notes 的 e2e 14/14 补一句 resilience 2/3 轮、首轮 harness 计时异常（Linux 最终验收已记录），避免误解为一次全过。

### 5. 独立复跑（第二轮）

| 命令 | 退出码 | 结果 |
|---|---:|---|
| `cargo fmt --all -- --check` | 0 | 无输出 |
| `cargo clippy --workspace --all-targets -- -D warnings` | 0 | 0 warning / 0 error |
| `cargo test --workspace` | 0 | **220 passed / 0 failed / 1 ignored** |
| `cargo build --release --workspace` | 0 | 通过 |
| `./target/release/v2node-rust --version` | 0 | **v2node-rust 0.2.5** |
| `git diff --check` | 0 | 无 whitespace error（仅 CRLF 提示） |
| `sha256sum -c dist/SHA256SUMS`（在 `dist/`） | 0 | 2 文件 OK |
| `git add -n`（prep 原清单/含 release-review） | — | 84 / **85** |
| `git diff --cached --name-only` | 0 行 | index clean |

### 6. 是否建议进入 release-publish

**条件性建议进入 release-publish。** 硬项 1–6 已关闭，无代码/制品阻塞；执行前只需完成：

1. prep 清单 84→85（加入 `release-review`），保证实际 85 与报告一致；
2. 源码/证据归档 SHA 只写入 Release 正文/资产列表，不写回已提交 release notes；prep/Linux 历史 tar SHA 标注为历史快照；
3. push 后等 CI quality 绿再打 tag/创建 Release。

完成上述 3 个发布执行项后即可进入 release-publish；生产部署仍需按 runbook 单独授权。

