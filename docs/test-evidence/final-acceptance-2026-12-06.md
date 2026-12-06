# v2node-rust 最终验收报告（Windows + Linux 证据汇总与独立核验）

- 日期：2026-12-06
- 仓库：`D:\wxmuma\v2node-rust`，HEAD `69f1a4ef5f0f7501e6984b100fa173fefb06210d`（v0.2.4 + 未提交改动）
- 验收性质：**只读核验与汇总**。未修改代码/测试/既有报告；未 commit/push；本阶段仅新增 `docs/test-evidence/final-acceptance-2026-12-06.md` 与 `final-acceptance-*.log`。
- 输入：`docs/audit/2026-12-06-performance-audit.md`（已勘误）、`…-performance-audit-review.md`、`…-implementation-report.md`、`…-patch-review.md`（含第二轮）、`…-followup-review.md`、`docs/test-evidence/baseline-2026-12-06.md`、`final-2026-12-06.md`、`linux-final-2026-12-06.md` 与 `linux-2026-12-06/` 日志。
- **最终判定：有条件通过（技术验收通过；发布待前置项，见 §9）。**

---

## 1. 状态绑定与范围纪律

| 项 | 值 |
|---|---|
| HEAD | `69f1a4ef5f0f7501e6984b100fa173fefb06210d` |
| `git diff --stat` | **9 files changed, 1045 insertions(+), 100 deletions(-)**（与任务一致） |
| `git diff \| sha256sum` | **`458941c246371ca0b43c0b598abc5c0489d089de56ccae0cafe9a221a9e081e2`** |
| 改动文件 | `README.md`、`crates/v2node-proto/src/encryption.rs`、`docs/optimization-plan-2026-12-04.md`、`src/config.rs`、`src/listener.rs`、`src/node.rs`、`src/panel.rs`、`src/tls.rs`、`src/vless.rs` |
| 未改动 | `Cargo.toml`、`Cargo.lock`、`CHANGELOG.md`、`config.example.json`、`src/logging.rs`、`src/buffers.rs`、`src/state.rs`、`src/bin/xhttp_gateway.rs`、`benches/proto_bench.rs`、`tests/`（`git status` 为空） |
| 版本/协议 | 版本仍 0.2.4；`encryption.rs` 仅 `flush_limit +64` 与计数 `poll_write` 测试，无帧格式/字段/握手顺序改动；spool 格式版本未变 |
| 暂缓项未实施 | AUD-005（`ws_max_message_bytes` 默认仍 1048576）、AUD-016（无 keepalive 代码；diff 中 keepalive 仅上下文行）、AUD-021（网关文件未动）、AUD-025（logging.rs 未动）、AUD-030（Cargo/构建配置未动）均无实现 |
| 未跟踪文件 | `docs/audit/` 5 份、`docs/test-evidence/` 既有证据与本阶段产物、`get-packet.html`；无额外临时文件 |

> 说明：`docs/test-evidence/final-2026-12-06.md` 是 **8 文件/+969/−97、218 passed** 时的 Windows 阶段快照；当前权威状态为 **9 文件/+1045/−100、Windows 220 / Linux 222**（后续实施 `src/tls.rs` 方案 A 与 `apply_outcome` 测试）。两者差异属快照时效，不是矛盾。

---

## 2. Windows 独立复跑

| # | 命令 | 退出码 | 耗时 | 结果 | 日志 |
|---|---|---|---|---|---|
| 1 | `cargo fmt --all -- --check` | 0 | 0.22 s | 无格式差异 | `final-acceptance-fmt-2026-12-06.log` |
| 2 | `cargo clippy --workspace --all-targets -- -D warnings` | 0 | 0.35 s（缓存命中） | **0 warning / 0 error** | `final-acceptance-clippy-2026-12-06.log` |
| 3 | `cargo test --workspace` | 0 | 7.70 s | **220 passed / 0 failed / 1 ignored** | `final-acceptance-test-2026-12-06.log` |
| 4 | `cargo build --release --workspace` | 0 | 57.60 s（mtime 触发真实重编） | release 通过，`--version` = 0.2.4 | `final-acceptance-build-release-fresh-2026-12-06.log` |

- 测试明细：proto lib 12、`handshake_contract` 9、rust lib 17、main bin **174**（1 ignored）、`xhttp_gateway` 5、doc 3 = **220**；唯一 ignored `xray_api::tests::live_xray_api_smoke`。
- clippy 为缓存命中（源码与 followup 复核时一致，git 无改动，指纹有效）；release 首次 0.26 s 命中缓存，随后对 7 个改动 `.rs` 做**仅 mtime** touch（内容不变，diff 哈希仍为 `458941c2…`）后 57.60 s 真实重建。
- 任务预期 220/0/1：**一致**。

### 2.1 抽查 10 项关键测试（各 1 次，全部通过）

| 对应 | 测试 | 结果 |
|---|---|---|
| AUD-001 | `listener::tests::invalid_vless_header_releases_the_connection_before_drain_timeout` | ok（0.26 s） |
| AUD-002 | `node::tests::delivery_drains_five_thousand_users_in_one_pass` | ok（0.03 s） |
| AUD-003 | `vless::tests::cancelled_dns_lookup_keeps_its_permit_until_lookup_finishes` | ok（0.10 s） |
| AUD-006 | `listener::tests::xff_warning_is_rate_limited_but_first_line_is_kept` | ok（0.45 s） |
| AUD-007 | `node::tests::spool_write_failure_blocks_the_send` | ok |
| AUD-019 | `encryption::tests::pump_coalesces_two_full_frames_into_one_write` | ok |
| AUD-026 | `panel::tests::retry_consumes_error_body_and_reuses_the_connection` | ok |
| AUD-028 | `config::tests::runtime_buffer_and_connection_upper_bounds_are_enforced` | ok |
| AUD-018 | `tls::tests::session_resumption_switch_controls_tls12_session_storage` | ok（0.02 s） |
| AUD-002 分支 | `node::tests::apply_outcome_reports_whether_to_stop_the_pass` | ok |

日志：`final-acceptance-targeted-tests-2026-12-06.log`（10/10 `1 passed`）。

---

## 3. Linux 证据核验（只读，不重跑重型 e2e）

`docs/test-evidence/linux-final-2026-12-06.md`（259 行）与 `linux-2026-12-06/` **25 个日志文件**均存在。逐项抽查与报告一致：

| 项 | 报告值 | 日志核验结果 | 一致 |
|---|---|---|---|
| 源码/基线 SHA | `5ce69f03…e99ae1b` / `fe9fc595…35a3731` | 本机重算两个 tar 完全一致 | ✅ |
| Linux 构建/测试 | fmt/clippy 0；**222/0/1**；debug 23.65 s、release 2 m 09.59 s | `gates-*` 日志：9 个 `test result: ok` 求和 **222**，退出码 0 | ✅ |
| 220 vs 222 | +2 个 `cfg(unix)` | 差异为 `spool_files_are_private_and_leave_no_temp_file`、`existing_private_key_permissions_are_corrected`（Linux main 176 = Windows 174 + 2） | ✅ |
| e2e | **14/14 脚本通过** | 日志中 17 条 PASS 标记（12 脚本 + 3 loopback 模式 + 2 resilience 复跑） | ✅ |
| resilience 首轮异常 | `elapsed=2ms`，节点日志 301 ms 分级，复跑 549/565 ms | `e2e-resilience.log` 首行保留失败原文；run2/run3 `RESILIENCE_E2E_DNS_PASS` + `PASS` | ✅ |
| T1（AUD-001） | 251.7 ms 关闭、无残留 | `T1_CLOSE_MS=251.7 closed=True`；`ESTABLISHED_AFTER_CLOSE=0`；`T1_HARNESS_PASS` | ✅ |
| T2（AUD-002） | 10 / +1 / +10 推送；spool 10:not_sent | `T2_PHASE1 pushes=10 body=10/5000`；`PHASE2 +1 spool=10:not_sent`；`PHASE3 +10 spool=absent`；`T2_HARNESS_PASS` | ✅ |
| T3（AUD-003） | 峰值 104、2816 查询、release-check | `T3_BASELINE threads=34`、`T3_PEAK threads=104`、`T3_DNS_QUERIES=2816`、`T3_RELEASE ok=True`、`T3_HARNESS_PASS` | ✅ |
| AUD-018 | false 6 New/0 Reused（双协议）；true TLS1.2 5 Reused、TLS1.3 sess_in Reused | `aud018-schemeA.log`：false 1.2/1.3 均 `new=6 reused=0`；true 1.2 `new=1 reused=5`；`aud018-sess-supplement.log`：TLS1.3/1.2 均 `Reused`，false 无 sess 文件 | ✅ |
| AUD-024 | 证书 IO 在按需 blocking 线程 | `start_delta_ticks=8 class=blocking-on-demand`、`CERT_OPENS=24`、`AUD024_HARNESS_PASS` | ✅ |
| AUD-019 | 5+5 轮 A/B，W9 +1.9%、8w +2.6%（无回退） | `aud019-l2-ab.log`：`### ROUND`×5、BASELINE×5、PATCHED×5；中位/区间与报告一致 | ✅ |

### 3.1 sops 清理只读复核（可达）

| 检查 | 结果 |
|---|---|
| `ss -ltnp` weed | pid **64619** 存活；9 个唯一监听端口（含 8080/18080），与开工前一致 |
| `/opt/v2node-rust-acceptance-2026-12-06` | **不存在** |
| v2node/mock/DNS 进程 | **0** |
| `lo` 198.18 别名 | **0** |
| iptables OUTPUT 198.18 规则 | **0** |

未触碰任何服务；仅执行只读命令。

---

## 4. 脱敏检查

扫描 `linux-2026-12-06/` 全部 25 个日志与 `linux-final-2026-12-06.md`：

- UUID 正则（`8-4-4-4-12`）：**0 命中**；
- 私钥块/`password`/`api_token`/`secret_key`/`CLOUDFLARE_API|DNS`：**0 命中**；
- 测试配置仅含 `test-only`/`test` 占位；T2 的 5000 用户 UUID 为运行时随机生成，未写入日志或仓库。

结论：**脱敏通过**，无需修正。

---

## 5. 报告一致性与发布文档

| 检查 | 结论 |
|---|---|
| 实施报告 §1 “10/10 … 无暂缓项” | **应限定为“10 项（§5.1 采纳范围）内”**；范围外 AUD-005/016/021/025/030 已由用户决策暂缓。followup 复核已指出该措辞小瑕疵，当前报告文本仍是旧句 → **文档小修（非阻塞）** |
| AUD-018 默认 false 行为变化的升级说明 | **尚未落盘**：`README.md` 字段描述已更新为“开启同时启用 1.3 ticket 与 1.2 session-id、关闭两者都禁用”，但 `CHANGELOG.md` 无本轮条目、无独立升级说明。默认 false 的语义由“仅关 1.3 ticket”变为“两者都关”，自终止 TLS 节点（file/self）升级后 TLS1.2 客户端将每次完整握手（不失败、CPU/延迟上升）→ **发布前置文档项** |
| Windows `final-2026-12-06.md` | 8 文件/218 快照，已被本轮 9 文件/220（Linux 222）取代；已在 §1 说明，不作为最终证据 |
| Linux 报告自身 | 与 25 个日志逐项一致（§3） |

---

## 6. 验收检查表

| # | 检查项 | 状态 |
|---|---|---|
| 1 | HEAD / `git diff` SHA-256 / diff stat 绑定 | ✅ 已验证通过 |
| 2 | diff 恰为 9 文件 +1045/−100 | ✅ 已验证通过 |
| 3 | 无 Cargo/lock/版本/CHANGELOG 改动 | ✅ 已验证通过 |
| 4 | 无协议线格式改动（仅 flush 阈值+测试） | ✅ 已验证通过 |
| 5 | 暂缓项（AUD-005/016/021/025/030）未实施 | ✅ 已验证通过 |
| 6 | Windows `cargo fmt --check` | ✅ 已验证通过 |
| 7 | Windows clippy `-D warnings`（0 warning） | ✅ 已验证通过 |
| 8 | Windows 测试 220/0/1 | ✅ 已验证通过 |
| 9 | Windows release 构建（真实重编） | ✅ 已验证通过 |
| 10 | Windows 抽查 10 项关键测试 | ✅ 已验证通过 |
| 11 | Linux fmt/clippy 证据一致 | ✅ 已验证通过 |
| 12 | Linux 测试 222/0/1 与 +2 cfg(unix) 解释 | ✅ 已验证通过 |
| 13 | Linux debug/release 构建证据 | ✅ 已验证通过 |
| 14 | e2e 14/14（含 resilience 首轮异常如实记录） | ✅ 已验证通过 |
| 15 | T1（AUD-001）251.7 ms / 无残留 | ✅ 已验证通过 |
| 16 | T2（AUD-002）10/1/10 + spool 状态 | ✅ 已验证通过 |
| 17 | T3（AUD-003）峰值 104 / 2816 查询 / 许可释放 | ✅ 已验证通过 |
| 18 | AUD-018 方案 A（false 双关、true 双开） | ✅ 已验证通过 |
| 19 | AUD-024 证书 IO 在 blocking 线程 | ✅ 已验证通过 |
| 20 | AUD-019 L2 5+5 轮无回退 + 单测合并写 | ✅ 已验证通过 |
| 21 | Linux 证据脱敏 | ✅ 已验证通过 |
| 22 | sops 清理状态（weed 完好、无残留） | ✅ 已验证通过 |
| 23 | 实施报告措辞限定“10 项范围内” | ❌ 失败（文档小修，非阻塞） |
| 24 | AUD-018 升级/发布说明落盘 | ❌ 失败（发布前置文档，未落盘） |

**Total 24 / Passed 22 / Failed 2 / Unverified 0**。
其中 **代码与运行验证 22/22 全通过**；2 项失败均为**文档/发布流程**项，不影响技术验收结论。

---

## 7. 发布前置项（不代替用户授权）

1. **AUD-018 升级说明**：在发布说明/CHANGELOG 显著标注“`TlsSessionResumption=false` 现同时关闭 TLS1.2 session-id 与 TLS1.3 ticket；需要恢复请显式 true；`cert_mode=none` 不受影响”。
2. **提交与发布授权**：当前 9 文件仍未提交；commit / push / tag / Release / 生产部署均需用户明确授权，本阶段未执行。
3. **文档小修（建议随发布）**：实施报告 §1 “10/10 … 无暂缓项” 限定为“10 项范围内”，避免与范围外 5 项暂缓混淆。
4. **运维核对**：AUD-028 四个上界（1 MiB / 64 KiB / 16 MiB / 1,000,000）已由产品确认；升级前核对现网配置不超过上界（超界将被拒绝启动/热更新）。

## 8. 不阻塞验收的残余风险

1. **AUD-018 语义边界**：false→true→false 时 `session_storage`/ticketer 未清空，旧会话可能在再次开启后短暂可用；flag 是“开关”不是“吊销”（产品可接受，需知悉）。
2. **AUD-002**：健康面板单轮请求数 O(backlog)（60 s deadline 约束）；生产 4000–8000 用户按 P1 监控，极端积压用 PushInterval/容量治理。
3. **AUD-007**：spool 快照仍在 reporter 锁内克隆；强落盘屏障仅在配置 `TrafficSpoolPath` 时生效。
4. **AUD-001**：250 ms 关闭窗口作用于所有 `serve` Err（含认证后错误）；已由半关闭既有测试与 T1 覆盖主要路径。
5. **AUD-024**：`spawn_blocking` 不可取消；停机不显式等待证书任务（短任务，已记录）。
6. **AUD-019**：合并写收益由 `poll_write` 计数单测证明；生产 TCP syscall/吞吐需 L3 专项，L2 为进程内 Duplex 无法度量。
7. **AUD-026 H2**：未启用，需面板/Cloudflare 兼容验证后决策。
8. **暂缓项**：AUD-005/016/021/025/030 按用户决策暂缓，维持现状。
9. **环境差异**：sops 为 E5-2690 v4/7 GiB 共享老平台，L2 绝对值不可与 Windows/生产比较，仅同机 A/B 有效；Windows clippy 与 Linux 结果均已记录。

---

## 9. 最终判定：**有条件通过**

- **技术验收通过**：状态绑定、范围纪律、Windows 门禁 220/0/1、Linux 门禁 222/0/1、e2e 14/14、T1/T2/T3、AUD-018/024/019 全部有本机证据且与报告一致；脱敏与 sops 清理通过。
- **条件（发布前完成，均不涉及代码返工）**：
  1. AUD-018 升级/发布说明落盘；
  2. 文档小修（“10 项范围内”限定）；
  3. 用户对 commit/push/tag/Release/部署的明确授权；
  4. 运维核对 AUD-028 上界与现网配置。
- 未发现阻塞性代码缺陷；未发现需要返工的功能失败；不代替用户授权发布。

---

## 10. 本阶段证据日志

| 文件 | 内容 |
|---|---|
| `final-acceptance-fmt-2026-12-06.log` | Windows fmt |
| `final-acceptance-clippy-2026-12-06.log` | Windows clippy（0 warning） |
| `final-acceptance-test-2026-12-06.log` | Windows 220/0/1 |
| `final-acceptance-build-release-2026-12-06.log` / `…-fresh…log` | release 缓存命中 / 真实重编 57.60 s |
| `final-acceptance-targeted-tests-2026-12-06.log` | 10 项关键测试 10/10 |
| `linux-2026-12-06/`（25 个） | Linux 门禁、e2e、T1/T2/T3、AUD-018/024/019、harness 全文 |

---

*报告生成：2026-12-06，Windows 本机只读汇总 + sops 只读复核；未修改代码/测试/既有报告，未 commit/push。*
