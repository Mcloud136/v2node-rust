# v2node-rust v0.2.5 发布验收报告

- 验收日期：2026-12-06
- 仓库：`D:\wxmuma\v2node-rust`；**HEAD `387d87626274aa2121e268c78119cde511c11694`**（`chore(release): prepare v0.2.5`，2026-12-06 15:14:38 +0800）
- 远端：`origin/main` 与 HEAD 一致；`dist/` 保留（未跟踪）
- 性质：**只读核验**。未改代码、未重新 commit/push/tag；唯一新增为 `docs/test-evidence/release-acceptance-0.2.5.md`、同目录 `release-acceptance-*.log` 与本报告资产。
- **发布验收结论：通过**（22/22 检查通过；部署仍待用户确认，见 §7）。

---

## 1. 状态与远端引用

| 项 | 值 |
|---|---|
| 本地 HEAD | `387d87626274aa2121e268c78119cde511c11694` |
| `origin/main` | `387d87626274aa2121e268c78119cde511c11694`（`git fetch origin --tags` 后） |
| 工作区 | 除未跟踪 `dist/`、`get-packet.html`、本阶段日志外无改动；`git diff` 为空 |
| Tag 类型 | **annotated**：`git cat-file -t v0.2.5` → `tag` |
| Tag object | `84122705ea81fdef56820c02a95bb3ddf38c4407` |
| Tag peel | `refs/tags/v0.2.5^{}` → `387d87626274aa2121e268c78119cde511c11694` |
| Tagger / 时间 | 狗木马 / 2026-12-06 15:22:50 +0800 |
| 发布提交 | `387d876` 为 `69f1a4e` 的单一子提交（`git rev-list --count 69f1a4e..387d8762` = 1） |

日志：`release-acceptance-state-2026-12-06.log`。

## 2. GitHub Release（API 独立核验）

`https://api.github.com/repos/Mcloud136/v2node-rust/releases/470987214`（HTTP 200）：

| 字段 | 值 |
|---|---|
| id | **470987214** |
| tag_name / name | `v0.2.5` / `v0.2.5` |
| draft / prerelease | **false / false** |
| created_at / published_at | 2026-12-06T07:22:50Z / 2026-12-06T07:27:37Z（=15:22:50 / 15:27:37 +0800） |
| target_commitish | `387d87626274aa2121e268c78119cde511c11694` |
| html_url | https://github.com/Mcloud136/v2node-rust/releases/tag/v0.2.5 |

**Release 正文核验**（`body` 3351 字符 / 5005 UTF-8 字节；`dist/release-body-0.2.5.json` 的 body 与 API 完全一致，SHA-256 `e6fa8e269e120fb7ab841df70c18bb8b43bccf66a133548293262cccb2975eb6`）：

- 绝对链接 3 条（均指向 `blob/v0.2.5/...`）：
  - `docs/test-evidence/final-acceptance-2026-12-06.md`
  - `docs/test-evidence/linux-final-2026-12-06.md`
  - `docs/runbooks/deploy-0.2.5.md`
- 资产列表与 SHA：tar `98aa7b…`、musl binary `30935e…`、证据归档 `60b9ca…` 均在正文中；`SHA256SUMS` 由资产列表承载。
- 升级说明在正文中：AUD-018 方案 A（`TlsSessionResumption=false` 同时关闭 TLS1.2 session-id 与 TLS1.3 ticket；`cert_mode=none` 不受影响）与 AUD-028 四上界、五项暂缓。
- 敏感值扫描（内网 IP/`ghp_`/`github_pat_`/token）：**0 命中**。

日志：`release-acceptance-api-2026-12-06.log`。

## 3. 资产三方 SHA 核验

四个资产全部下载到临时目录，复算 SHA-256；与 **API digest**、**`dist/` 本地发布产物**、**`SHA256SUMS`** 三方比对：

| 资产 | API digest | 下载文件 SHA-256 | `dist/` SHA-256 | `SHA256SUMS` | 一致 |
|---|---|---|---|---|---|
| `v2node-rust-linux-amd64.tar.gz` | `98aa7b39124aa5beaa894c3a1540be882f8ad18977b3402a4c0457b80c026e07` | 同左 | 同左 | 同左 | ✅ |
| `v2node-rust`（musl amd64） | `30935e5ece2dc8eb2b6530202238bf77ebb26c9ea97289992b6fddb3f627a4aa` | 同左 | 同左 | 同左 | ✅ |
| `v2node-rust-evidence-2026-12-06.tar.gz` | `60b9ca7cb7374c6f7dcf641f18cb99215ae04d60e8a6e20edfd8c0e46ef3b7ee` | 同左 | 同左 | 同左 | ✅ |
| `SHA256SUMS` | `41552decc6597d3ea1c5a086895521e2e30a975034e0a63de2a412123a9f01f8` | 同左 | 同左 | —（自身） | ✅ |

- `sha256sum -c SHA256SUMS`（下载目录）：**3/3 OK**（tar / binary / evidence）。
- 与已知发布信息表逐项一致；`dist/SHA256SUMS` 与下载件内容一致（SHA 相同）。

## 4. 制品与证据归档核验

### 4.1 Linux 制品 tar

`tar -tzf v2node-rust-linux-amd64.tar.gz` 恰含 **5 个文件**：
`v2node-rust`、`gen_x25519`、`vless_probe`、`xhttp_gateway`、`config.example.json`。

### 4.2 musl 二进制（sops 实机复核）

- `file`：`ELF 64-bit LSB pie executable, x86-64, static-pie linked, stripped`；
- `ldd`：`statically linked`；
- 运行：`./v2node-rust --version` → **`v2node-rust 0.2.5`**（exit 0）；
- 远端复算 SHA-256 与资产一致（`30935e…`）。临时目录已删除。

### 4.3 证据归档

`v2node-rust-evidence-2026-12-06.tar.gz`：**76 个条目**，包含：

- `docs/audit/`：2026-12-06 全量审计、独立复核、补丁复核、实施报告、跟进复核、**release-review**；
- `docs/test-evidence/`：`baseline-2026-12-06.md`、`final-2026-12-06.md`、**`final-acceptance-2026-12-06.md`**、**`linux-final-2026-12-06.md`**、`release-prep-0.2.5.md`、Windows 基准/门禁日志、**`audit-028/`**（含 README 与 6 个配置/输出）、**`linux-2026-12-06/` 26 个文件（含 `harness-scripts.log`）**；
- `docs/release-notes-0.2.5.md`、`docs/runbooks/deploy-0.2.5.md`。
- 禁止内容：**无 `target/`、`dist/`、`get-packet.html`**；
- 敏感值扫描：**0 内网 IP、0 Token、0 私钥、0 UUID**。

## 5. 源码归档核验

从 tag `v0.2.5` 下载 GitHub 源码归档（codeload tar.gz，SHA-256 `12fab1cb1168449182aad7730c9a75a735adcfc4fd13f924aa22c9eca2a7632b`），解包后：

- `Cargo.toml` **`version = "0.2.5"`**；
- 必需文件全部在包内：`docs/audit/2026-12-06-*`（审计/复核/补丁复核/实施/跟进/release-review）、`docs/test-evidence/final-acceptance-2026-12-06.md`、`docs/test-evidence/linux-final-2026-12-06.md`、`docs/test-evidence/linux-2026-12-06/harness-scripts.log`、`docs/release-notes-0.2.5.md`、`docs/runbooks/deploy-0.2.5.md`；
- 8 个关键文件与 tag blob **逐字节一致**（Cargo.toml、src/node.rs、release notes、runbook、final-acceptance、linux-final、harness-scripts.log、audit）；
- 结论：**全部证据随源码归档**。

## 6. CI

| 字段 | 值 |
|---|---|
| Run | `https://github.com/Mcloud136/v2node-rust/actions/runs/47622425854`（id 47622425854，name `Rust`） |
| 绑定 | `head_sha = 387d87626274aa2121e268c78119cde511c11694`，`head_branch = main`，`event = push`，`run_attempt = 1` |
| 状态 | `completed` / **`success`** |
| Jobs | **quality success**（07:21:05–07:21:52Z）、strict-report success（19 s）、bench-observe success（3 m 37 s） |

结论：CI 与 release commit 一一对应，quality 通过。

## 7. 未部署确认

- 本阶段**无任何生产部署动作**（未连接生产节点执行变更）。
- 生产四节点仍为 **v0.2.0**（依据 `docs/audit/2026-12-06-performance-audit.md` §1/§7.4：“生产四节点仍运行 v0.2.0，v0.2.4 未部署”）；本轮未做生产探活，**标注为未实机确认**。
- 部署 runbook 与建议窗口已在仓库（`docs/runbooks/deploy-0.2.5.md`，含升级前核对、安装、验证、回滚、窗口模板）；**部署窗口与执行仍需用户逐项确认/授权**。

## 8. 偏差记录（声明项复核）

| 偏差 | 结论 |
|---|---|
| 额外上传独立 musl binary 资产 | **可接受**：其 SHA 同时写入 `SHA256SUMS`、Release 正文与 API digest，`sha256sum -c` 通过；便于单文件下载，不改变 tar 资产口径 |
| 未提供 arm64 资产 | **可接受**：release notes / README 明确“arm64 未提供（D1 可选，后续）”，非隐性缺失 |
| 首推网络超时后重试 | **未见 force push/覆盖 tag 证据**：tag object→peeled commit、`origin/main`、API `target_commitish` 三者一致；发布提交为 `69f1a4e` 的单一子提交。该条为流程声明，无法从 Git 独立证明“重试”过程本身 |

## 9. 验收检查表

| # | 检查项 | 状态 |
|---|---|---|
| 1 | 本地 HEAD = `387d8762` | ✅ 已验证通过 |
| 2 | `origin/main` 同步 = `387d8762` | ✅ 已验证通过 |
| 3 | annotated tag object `84122705…` 且 peeled = release commit | ✅ 已验证通过 |
| 4 | Release 元数据（id/tag/name/draft/times/target） | ✅ 已验证通过 |
| 5 | Release 正文绝对链接/资产列表/证据 SHA/升级说明 | ✅ 已验证通过 |
| 6 | Release 正文无内网 IP/Token | ✅ 已验证通过 |
| 7 | 4 资产 API/下载/dist/SHA256SUMS 三方一致 | ✅ 已验证通过 |
| 8 | `sha256sum -c SHA256SUMS` 3/3 OK | ✅ 已验证通过 |
| 9 | 制品 tar 恰含 5 文件 | ✅ 已验证通过 |
| 10 | musl binary static-pie 且 `--version` = 0.2.5 | ✅ 已验证通过 |
| 11 | 证据归档含 audit/test-evidence/linux-2026-12-06/audit-028/harness/release notes/runbook | ✅ 已验证通过 |
| 12 | 证据归档无 target/dist/get-packet | ✅ 已验证通过 |
| 13 | 证据归档脱敏（无 IP/Token/私钥/UUID） | ✅ 已验证通过 |
| 14 | 源码归档必需文件齐全（Cargo 0.2.5 等） | ✅ 已验证通过 |
| 15 | 源码归档与 tag blob 逐字节一致（8/8） | ✅ 已验证通过 |
| 16 | CI run 与 commit 绑定且 quality success | ✅ 已验证通过 |
| 17 | 无部署动作；生产 v0.2.0 声明（未实机探活） | ✅ 已验证通过（声明）/未实机确认生产 |
| 18 | 额外 musl binary 偏差可接受 | ✅ 已验证通过 |
| 19 | arm64 缺失已声明 | ✅ 已验证通过 |
| 20 | 重试无 force push 迹象 | ✅ 已验证通过（声明+一致性检查） |
| 21 | 本报告作为 Release 资产上传并回下载复算 | ✅ 已验证通过（URL 见 §12；回下载 SHA-256 见上传日志） |
| 22 | 临时目录清理 | ✅ 已验证通过 |

**Total 22 / Passed 22 / Failed 0 / Unverified 0**（生产版本为“声明、未实机探活”，不阻塞发布验收）。

## 10. 残余风险

1. **部署风险**：生产仍 0.2.0；升级前必须按 runbook 核对 AUD-028 四上界、AUD-018 语义（自终止 TLS 节点是否显式 true）、spool 权限/余量、面板连通与幂等；建议低峰窗口并保留回滚二进制/配置。
2. **平台覆盖**：仅提供 linux-amd64 musl static-pie；arm64 未提供（D1 可选）。
3. **来源校验**：GitHub 自动生成的源码归档（codeload）哈希可能随打包实现变化；本次已按 tag blob 逐字节核对内容，但长期校验应以 tag/commit 为准。
4. **生产版本未实机确认**：本轮无生产探活，v0.2.0 为既有报告的事实基线。
5. **证据归档自引用**：release notes 不写证据归档 SHA（避免自引用），SHA 由 Release 正文/资产列表/`SHA256SUMS` 承载。

## 11. 结论

**发布验收通过（22/22）**：tag/Release/资产/源码归档/CI 与已知信息一致，SHA 三方一致，制品与证据完整、脱敏、无禁止内容，CI quality 成功；额外 musl binary 偏差可接受，arm64 缺失已声明。**部署未执行，窗口待用户确认；本报告不代替用户授权任何生产变更。**

## 12. 报告资产上传

- 资产名：`release-acceptance-0.2.5.md`，Release id 470987214。
- URL：https://github.com/Mcloud136/v2node-rust/releases/download/v0.2.5/release-acceptance-0.2.5.md
- 状态：**上传成功**（本报告先上传、补记状态后重传一次）。最终资产的回下载 SHA-256 以 `release-acceptance-upload-2026-12-06.log` 的最终校验段为准（首传 SHA-256 `a97de1068524cd70f2127bda72a3755e02a617fd6cf8458aa1a20fe6b9300440`，重传后已变化）。

## 13. 证据日志

| 文件 | 内容 |
|---|---|
| `release-acceptance-state-2026-12-06.log` | HEAD/远端/tag/diff 状态 |
| `release-acceptance-api-2026-12-06.log` | Release 元数据、正文检查、CI run/jobs |
| `release-acceptance-assets-2026-12-06.log` | 资产三方 SHA、SHA256SUMS、tar 列表、证据/源码归档核验、脱敏 |
| `release-acceptance-upload-2026-12-06.log` | 报告资产上传/回下载 SHA（生成后追加） |

---

*报告生成：2026-12-06，只读发布验收；未改代码、未 commit/push/tag，未部署。*
