# v2node-rust fix-followups 独立复核报告

- 复核日期：2026-12-06
- 代码基线：HEAD `69f1a4e`（`v0.2.4`）+ 未提交工作区改动（9 文件，+1045/−100）
- 输入：当前 `git diff`、`docs/audit/2026-12-06-implementation-report.md`（含 2026-12-06 用户决策）、`docs/audit/2026-12-06-patch-review.md`
- 用户已确认决策：AUD-018 采用方案 A；AUD-028 当前四个上界；AUD-002 生产 4000–8000 记 P1；AUD-005/016/021/025/030 暂缓
- 复核性质：**只读**。未改代码、测试、脚本或其他报告；未 commit/push。唯一新增文件为本报告。
- 复核环境：Windows 11 x64，rustc/cargo 1.100.0；Windows 结果不作为 Linux 生产验收（`docs/benchmark-spec.md` §8）。

---

## 1. 逐项结论总表

| 复核项 | 结论 | 关键证据 | 备注 |
|---|---|---|---|
| 1. AUD-018 方案 A 运行时 | **通过** | `src/tls.rs:266-289`：true 分支设置复用 `session_storage` + `ticketer`；false 分支 `NoServerSessionStorage`，ticketer 保持 rustls 默认 `NeverProducesTickets`（`rustls-0.23.46/src/server/builder.rs:116`）。`TlsManager::new` 的缓存为 256（`src/tls.rs:111`）。 | 真实 TLS1.2/1.3 握手未跑；Linux 验证列为最终验收前置。 |
| 2. AUD-002 分支单测 | **通过** | `src/node.rs:2733-2770`：成功→false；permanent 4xx→false；`definitely_not_sent`→true + NotSent/退避；5xx/unknown + idempotency=true→true + Unknown 保留；idempotency=false→true + 丢弃。 | 报告措辞已统一为“是否应结束本轮”；旧说法仅在对比句中出现。 |
| 3. 报告更新 | **通过** | AUD-028 已确认（日期/四值/0 语义）；AUD-002 P1（4000–8000）；AUD-005/016/021/025/030 暂缓；测试 220/0/1；9 文件 +1045/−100，均与实际一致。 | 唯一小瑕疵：§1 “10/10 … 无暂缓项”未限定“10 项范围内”，易与范围外 5 项暂缓混淆，建议加限定语。 |
| 4. 范围纪律 | **通过** | `git diff --name-only` = 9 文件；无 `Cargo.toml`/`Cargo.lock`/版本号/`CHANGELOG`；无排除项代码；无协议线格式改动；未触碰既有审计/复核/补丁评审/基线/最终验收报告。 | README/config.rs/optimization-plan 的改动属 AUD-018 文档；实现报告属本轮交付文件。 |
| 5. 风险（AUD-018 默认行为变化） | **部分通过** | 默认 `TlsSessionResumption=false` 从“仅关 TLS1.3 ticket、TLS1.2 session-id 仍开”变为“两者都关”；TLS 客户端仍可全握手，不构成连接失败，但 file/self 节点会多完整握手。 | 需在发布/升级说明显著标注（当前范围不改 CHANGELOG）；建议 Linux 抓 `New/Reused` 验证。 |

**计数**：通过 4；部分通过 1（风险项）；需修正 0。

---

## 2. AUD-018 方案 A 运行时

### 2.1 代码事实

`src/tls.rs:250-292`：

```rust
let mut config = ServerConfig::builder_with_provider(provider)
    .with_protocol_versions(&versions)?
    .with_no_client_auth()
    .with_cert_resolver(self.resolver.clone());
config.alpn_protocols = ...;
if runtime.tls_session_resumption {
    config.session_storage = self.session_storage.clone(); // 256 条内存缓存
    let mut cached = self.ticketer.lock();
    if cached.is_none() {
        let ticketer = rustls::crypto::aws_lc_rs::Ticketer::new()?;
        *cached = Some(ticketer);
    }
    config.ticketer = cached.clone().ok_or_else(...)?;
} else {
    config.session_storage = Arc::new(rustls::server::NoServerSessionStorage {});
}
```

- **false**：`NoServerSessionStorage` 的 `can_cache()` 为 false、`put` 返回 false、`get/take` 为 None；ticketer 未被赋值，保持 `ServerConfig` 默认 `NeverProducesTickets`（本机 rustls 0.23.46 `src/server/builder.rs:116`；既有 `session_resumption_is_disabled_by_default` 断言 `!enabled`）。因此 TLS1.2 session-id 与 TLS1.3 ticket 都关闭。
- **true**：`self.session_storage` 是 `ServerSessionMemoryCache::new(256)`（`src/tls.rs:111`），ticketer 按需创建/复用；两者都生效。`Ticketer::new` 失败只可能发生在 true 分支，返回 `anyhow` 错误；false 分支没有新增错误点。
- **赋值顺序/借用**：`session_storage` 在 if/else 两个分支都赋值；ticketer 的 `parking_lot` guard 只保护创建/复用，不与 `config` 冲突；`with_single_cert` 未使用，证书由 `with_cert_resolver` 提供，ALPN/SNI/版本选择均在此之前完成，无冲突。`cargo clippy -D warnings` 通过。
- **默认 false**：`RuntimeConfig::default` 未改（`tls_session_resumption: false`）；现在默认确实关闭两种恢复。注意这是**行为变化**：旧实现 false 仍保留 `session_storage`（TLS1.2 session-id 恢复），新实现不再保留。

### 2.2 测试

- `session_resumption_is_disabled_by_default`（`src/tls.rs:488-499`）：默认 `!ticketer.enabled()` + `!session_storage.can_cache()`。
- `session_resumption_switch_controls_tls12_session_storage`（`src/tls.rs:503-519`）：
  - false：`can_cache=false`、`put` false、`get` None；
  - true：`can_cache=true`、`put` true、`get`/`take` 返回原值、`take` 后 `get` None。
- `session_resumption_issues_usable_tickets_when_enabled`（`src/tls.rs:522-540`）：true 时 ticketer enabled/lifetime/encrypt/decrypt、重建复用、`session_storage.can_cache()`；false 的 ticketer 由默认测试覆盖。
- **独立负面验证**：在临时副本中把 false 分支改回“始终 `self.session_storage.clone()`”（旧行为），`session_resumption_is_disabled_by_default` 与 `session_resumption_switch_controls_tls12_session_storage` **均失败**（`!can_cache` 断言失败），证明测试能捕获回退。
- **未验证**：真实 TLS1.2 session-id 复用与 TLS1.3 ticket 复用未跑；实施报告 §6 已给出 `openssl s_client -tls1_2/-tls1_3 -reconnect` 建议。单测只证明 `session_storage`/ticketer 配置语义，不证明 rustls 握手实际复用。

### 2.3 文档一致性

- `README.md:138`：改为“恢复总开关；true 同时启用 TLS1.3 ticket 与 TLS1.2 session-id 缓存，false 两者都禁用；cert_mode=none 无作用”。
- `src/config.rs:112-115`：字段注释改为 true/false 双机制语义。
- `docs/optimization-plan-2026-12-04.md:263`：补充 2026-12-06 产品确认方案 A。
- `config.example.json` 仅布尔值，JSON 无注释，未改；三处文档与运行时代码一致。

---

## 3. AUD-002 分支单测与报告措辞

`src/node.rs:2733-2770` `apply_outcome_reports_whether_to_stop_the_pass` 逐分支断言：

| 分支 | 输入 | 返回 | 状态断言 |
|---|---|---|---|
| 成功 | `Ok(())` | `false` | 批次移除 |
| permanent 4xx | `report_error(false, true)` | `false` | 批次移除 |
| 429/连接失败 | `report_error(true, false)` | `true` | NotSent + `next_attempt_unix > now` |
| 5xx/unknown + idempotency=true | `report_error(false, false)` | `true` | Unknown 保留 |
| 5xx/unknown + idempotency=false | `report_error(false, false)` | `true` | 批次丢弃（避免重复计费），但仍结束本轮 |

- 覆盖需求；“连接失败”与 429 同属 `definitely_not_sent` 路径，合成用例覆盖该 bool 语义。
- 报告措辞已统一：`docs/audit/2026-12-06-implementation-report.md:55` 与 `:246` 均写“是否应结束本轮”；旧“该批是否仍可重试”仅出现在“而不是”对比句中，无作为结论的旧表述。
- 该单测不涉及网络/时间，确定性好。

---

## 4. 报告更新与范围纪律

### 4.1 报告更新

- **AUD-028**：`src/config.rs` 注释改为 “confirmed by product on 2026-12-06”；报告 §4.2 记录四个上界（1 MiB/64 KiB/16 MiB/1,000,000）与 `0` 不限制；`runtime_buffer_and_connection_upper_bounds_are_enforced` 覆盖边界。
- **AUD-002**：报告 §4.2 记录生产 4000–8000、按 P1；失败感知上界与 `apply_outcome` 单测已落盘。
- **AUD-005/016/021/025/030**：报告 §4.2 明确暂缓，代码未实施。
- **计数**：报告 220 passed / 0 failed / 1 ignored；9 文件 +1045/−100；与独立复跑一致（§5）。
- **小瑕疵**：§1 “10/10 已实施…无暂缓项”未限定“10 项范围内”，而 §4.2 有 5 个范围外暂缓项。建议改为“10 项范围内无暂缓；范围外 AUD-005/016/021/025/030 按 §4.2 暂缓”。不影响代码/验收判断。

### 4.2 范围纪律

- `git diff --name-only` 仅 9 文件：`README.md`、`crates/v2node-proto/src/encryption.rs`、`docs/optimization-plan-2026-12-04.md`、`src/config.rs`、`src/listener.rs`、`src/node.rs`、`src/panel.rs`、`src/tls.rs`、`src/vless.rs`。
- 未改 `Cargo.toml`/`Cargo.lock`/版本号/`CHANGELOG.md`；未改协议线格式；未实施 AUD-005/016/021/025/030（`ws_max_message_bytes` 默认、出站 keepalive、网关 SIGTERM、日志通道、构建实验均无代码变化）。
- 未触碰既有 `docs/audit/2026-12-06-performance-audit.md`、`performance-audit-review.md`、`patch-review.md`、`docs/test-evidence/baseline-2026-12-06.md` 或最终验收报告；实施报告为本轮交付文件。
- `README.md`/`optimization-plan` 的改动是 AUD-018 文档同步，不是无关重构。

---

## 5. 独立复跑结果

| 命令 | 退出码 | 结果 |
|---|---:|---|
| `cargo fmt --all -- --check` | 0 | 无输出 |
| `cargo clippy --workspace --all-targets -- -D warnings` | 0 | 0 warning / 0 error（0.24 s，缓存命中） |
| `cargo test --workspace` | 0 | **220 passed / 0 failed / 1 ignored** |
| `git diff --check` | 0 | 仅 README/plan 的 CRLF 提示，无 whitespace error |
| `cargo build --release --workspace` | 0 | 通过（0.17 s，缓存命中） |

计数明细：proto lib 12、契约 9、rust lib 17、main **174**（1 ignored）、gateway 5、doc 3 = **220**；与实施报告一致。目标测试单独复跑：

- `tls::tests::session_resumption_switch_controls_tls12_session_storage`：ok
- `tls::tests::session_resumption_is_disabled_by_default`：ok
- `tls::tests::session_resumption_issues_usable_tickets_when_enabled`：ok
- `node::tests::apply_outcome_reports_whether_to_stop_the_pass`：ok
- 负面验证（临时副本恢复旧 false 分支）：上述两个 TLS 测试失败（`!can_cache`），证明测试可捕获回退。

**未执行**：真实 TLS1.2/1.3 握手复用、Linux T1/T2/T3、AUD-024 strace、AUD-019 T10、AUD-026 H2 兼容。

---

## 6. 风险与验收建议

### 6.1 AUD-018 默认行为变化（主要风险）

- 旧实现：`TlsSessionResumption=false` 只关 TLS1.3 ticket，TLS1.2 session-id 恢复仍开启。
- 新实现：false 同时关闭 TLS1.2 session-id 与 TLS1.3 ticket；默认值仍是 false。
- **影响**：`cert_mode=none`（Cloudflare 终止 TLS）不受影响；`cert_mode=file/self` 等自终止 TLS 节点上，TLS1.2 客户端将每次完整握手，握手 CPU/延迟上升；不会导致连接失败。TLS1.3 0-RTT 也随 ticket 一起关闭，客户端会回退到完整握手。
- **需要**：发布/升级说明显著标注“默认 false 现在真正关闭 TLS1.2 恢复；如需恢复需显式 true”；当前范围不允许改 CHANGELOG，故列为发布前置文档项，不是代码阻塞。
- **低概率语义**：若运行中先 true 后 false 再 true，`self.session_storage`/`ticketer` 未清空，旧的会话/票据可能重新可用；若产品希望 false 作为“永久失效”手段，需要额外清理。当前 flag 语义是“开关”，不是“吊销”，可不改但应知悉。
- **必须验证**：Linux 上 `openssl s_client -tls1_2/-tls1_3 -reconnect`：false 全部 `New`，true 首条 `New`、后续 `Reused`（实施报告 §6 已给出）。

### 6.2 其他风险

- **AUD-002**：生产 4000–8000 已确认按 P1；健康面板 8–16 批/轮，失败感知 break 已封顶 429/5xx；健康极端 backlog 的 O(B) 成功请求仍属有意排空，需 PushInterval/容量治理而非恢复 8 批。
- **AUD-028**：四上界已由产品确认；超界配置升级会被拒绝，属预期拒绝面。
- **AUD-005/016/021/025/030**：按用户决策暂缓，无代码变化；后续需产品/客户端矩阵决定。
- **AUD-024/AUD-019 T10/AUD-026 H2**：仍为未验证项，见 §5。

### 6.3 是否建议进入最终验收

**建议进入“Linux 最终验收执行阶段”，但暂不建议直接判定最终验收通过/发布。** 代码、单测、文档与范围纪律本轮均通过（4 通过 / 1 部分 / 0 需修正）；剩余门禁：

1. Linux T1（AUD-001）、T2（AUD-002 健康 + 全 429）、T3（AUD-003）；
2. AUD-018 真实 TLS1.2/1.3 握手 `New/Reused`（本报告 §6.1）；
3. AUD-024 strace/tokio-console 或慢文件系统；
4. AUD-019 T10、AUD-026 H2 决策；
5. 发布说明显著标注 AUD-018 默认行为变化；AUD-028 数值/暂停项已由用户确认，无需再改代码。

在上述证据齐备前，最终验收结论保持“未关闭”。

---

*复核报告结束。未修改代码；未 commit/push。*
