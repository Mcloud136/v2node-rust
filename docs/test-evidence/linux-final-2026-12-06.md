# v2node-rust Linux 最终验收报告（sops 构建机）

- 日期：2026-12-06
- 仓库：`D:\wxmuma\v2node-rust`，HEAD `69f1a4ef5f0f7501e6984b100fa173fefb06210d`（v0.2.4 + 未提交改动）
- 被验改动：**9 个已跟踪文件，+1045 / −100**（相对上一轮新增 `src/tls.rs` 方案 A 与 `node.rs` 的 `apply_outcome` 返回值测试）
- 验收主机：`sops`（`build-host`，root），Linux 7.0.0-27-generic x86_64，32 vCPU（Xeon E5-2690 v4 @2.6GHz），7 GiB RAM，Python 3.14.4，OpenSSL 3.5.5，git 2.53.0，rustc/cargo **1.100.1**
- 性质：只在 Linux 构建/运行/取证；未改生产代码、未提交/推送；临时目录、进程、lo 别名、iptables、netns 已全部清理（见 §11）
- 结论：**A–H 全部有明确结论；本阶段 Linux 验收通过**（详见各项；残余风险见 §10）

---

## 1. 源码同步与完整性

| 项 | 结果 |
|---|---|
| 工作树打包 | `tar --exclude=.git --exclude=target --exclude='*.tar.gz'` → `v2node-src-2026-12-06.tar.gz`，SHA-256 `5ce69f03b51cbc8bc86f0002e99ffe9d4f5a809845815dd8dd3e2e4d2e99ae1b`（验收阶段历史快照，非最终证据归档 SHA） |
| 基线导出 | `git archive 69f1a4e` → `v2node-baseline-69f1a4e.tar.gz`，SHA-256 `fe9fc5952779529b381270652811b2f71b54262f78cef8efcc549f0a935a3731` |
| 传输核对 | 远端复算两个 SHA-256 **完全一致**；独立目录 `/opt/v2node-rust-acceptance-2026-12-06/{patched,baseline}`（未覆盖既有 /opt 项目） |
| 9 文件抽查 | 远端 `sha256sum -c` 全部 OK（README、optimization-plan、encryption.rs、config.rs、listener.rs、node.rs、panel.rs、tls.rs、vless.rs），与 Windows 工作树逐文件一致 |
| 基线身份 | `baseline/src/node.rs` 仍含 `MAX_SEND_BATCHES_PER_ROUND`（3 处）、`baseline/src/tls.rs` 无 `NoServerSessionStorage`、版本 0.2.4 → 确为 HEAD 无补丁源码 |
| 行尾 | Windows 工作树为 CRLF；远端**仅对解包后的 `tests/*.sh`、`scripts/*.py` 与临时 harness 做 `sed 's/\r$//'` 行尾归一（内容语义不变）**，否则 bash 无法解析 `set -o pipefail\r`。Rust 源码保持原样（CRLF 可编译） |

---

## 2. 质量门禁（patched，独立复跑）

| # | 命令 | 退出码 | 耗时 | 结果 | 日志 |
|---|---|---|---|---|---|
| 1 | `cargo fmt --all -- --check` | 0 | <1 s | 无格式差异 | `gates-fmt-clippy.log` |
| 2 | `cargo clippy --workspace --all-targets -- -D warnings` | 0 | 39.41 s | **0 warning / 0 error** | `gates-fmt-clippy.log` |
| 3 | `cargo test --workspace` | 0 | 59.16 s | **222 passed / 0 failed / 1 ignored** | `gates-test.log` |
| 4 | `cargo build --workspace --all-targets` | 0 | 23.65 s | debug 全 target 通过 | `gates-build-debug.log` |
| 5 | `cargo build --release --workspace` | 0 | 2 m 09.59 s | release 通过，`v2node-rust --version` = 0.2.4 | `gates-build-release.log` |

**测试计数明细（Linux）**：proto lib 12、`handshake_contract` 9、rust lib 17、main bin **176**（1 ignored）、`xhttp_gateway` 5、doc-tests 3 → **222**。
与 Windows 220 的差异 = **+2 个 `cfg(unix)` 测试**：`node::tests::spool_files_are_private_and_leave_no_temp_file`、`tls::tests::existing_private_key_permissions_are_corrected`（文件权限断言仅在 Unix 编译）。唯一 ignored：`xray_api::tests::live_xray_api_smoke`（需回环 Xray）。

---

## 3. 既有 e2e 回归（新构建 debug 二进制）

`BIN=/opt/v2node-rust-acceptance-2026-12-06/patched/target/debug`；`PANEL=28080`（18080/8080 被无关 `weed` pid 64619 占用，全程未触碰）。

| # | 脚本 | 结果 | 关键输出 | 备注 |
|---|---|---|---|---|
| 1 | `tests/e2e.sh` | **PASS** | `E2E_PASS pid=… requests=20 reports=4` | 9.8 s |
| 2 | `tests/e2e_tls.sh` | **PASS** | `TLS_E2E_PASS pid=… requests=36` | 证书热更新路径 |
| 3 | `tests/e2e_limits.sh` | **PASS** | `LIMITS_E2E_PASS elapsed_ms=1102 reports=4` | |
| 4 | `tests/e2e_config.sh` | **PASS** | `CONFIG_E2E_PASS pid=… log2=110` | `ss` 校验 backlog 2048 |
| 5 | `tests/e2e_report.sh` | **PASS** | `REPORT_E2E_PASS total=36000 pushes=3 alive=7` | 429 重试/歧义结果 |
| 6 | `tests/e2e_encryption.sh` | **PASS** | `ENC_E2E_PASS pid=…` | |
| 7 | `tests/e2e_acme.sh` | **PASS** | `ACME_E2E_PASS http_cert=2063 dns_cert=2067 cf_calls=3` | Pebble + mock Cloudflare 可用 |
| 8 | `tests/xhttp_gateway_e2e.sh` | **PASS** | `XHTTP_GATEWAY_PASS` | Xray 26.11.9 |
| 9 | `tests/xhttp_two_user.sh` | **PASS** | `XHTTP_TWO_USER_PASS mode=packet-up` | |
| 10 | `tests/xhttp_scale.sh` | **PASS** | `XHTTP_SCALE_PASS levels=100 1000 5000 restart=0 rust_restart=0 batch=0` | |
| 11 | `tests/interop_xray.sh` | **PASS** | `INTEROP_ALL_PASS`（native/xorpub/random × RS/XS） | |
| 12 | `tests/xhttp_real_ip.sh` | **PASS** | `XHTTP_REAL_IP_FAIL_CLOSED_OK` + `XHTTP_REAL_IP_PASS mode=stream-up tls=0` | 负向 fail-closed 为预期 |
| 13 | `tests/xhttp_loopback_smoke.sh`（`SKIP_UDP=1`） | **PASS ×3** | packet-up / stream-up / stream-one 均 `XHTTP_LOOPBACK_SMOKE_PASS udp=skipped` | 默认 UDP 为已知 No-Go，未计为新失败 |
| 14 | `tests/e2e_resilience.sh`（root） | **PASS（2/3 轮；首轮 harness 计时异常）** | `BILLING_OK accepted=1 bytes=20000`；`RESILIENCE_E2E_DNS_PASS elapsed_ms=549/565`；`RESILIENCE_E2E_PASS dns=pass`；`DNS_MODE=iptables` | 见下注 |

**e2e_resilience 说明（诚实记录）**：第 1 轮在 DNS 竞速断言失败，脚本报 `elapsed=2ms`；但节点日志显示黑障地址 55.138 → 可用地址 **55.439（精确 301 ms 分级）**，与失败文案矛盾。第 2/3 轮复跑分别 `elapsed_ms=549 / 565` 并通过（DNS 分级 300 ms + 连接/探针开销）。判定：**被测行为正确（响应分级 301 ms），失败为测试脚本在该主机上的偶发计时测量异常，不是产品回退**；脚本自带的 SIGTERM 排空、429 补报与 spool 断言在通过轮均成立。

**统计：14/14 脚本通过（其中 resilience 2/3 轮通过并附节点日志反证）；产品失败 0；未验证 0（默认 UDP smoke 为既有 No-Go，不在本轮范围）。**

---

## 4. T1（AUD-001）：非法 VLESS 头提前释放连接 —— **PASS**

方法：真实 node 进程 + mock 面板（日志 `t1-aud001.log`，harness 见 `harness-scripts.log`）。客户端完成 WS Upgrade 后发送 **version=1 的 26 B 掩码帧**（22 B 固定头 + IPv4 地址），**不回 Close、不关 socket**，测量服务端 TCP 关闭时间，并检查连接残留。

| 证据 | 值 |
|---|---|
| `T1_CLOSE_MS` | **251.7 ms**（期望 <1000；= 250 ms Close 窗口 + 调度开销） |
| 服务端是否关闭 TCP | `closed=True` |
| 关闭后 `ss` ESTABLISHED（sport=20031） | **0** |
| 节点日志 | `unsupported VLESS version 1` 与 `connection closed with error` 均存在 |

结论：修复生效，认证失败路径不再等待 10 s 排空；连接 permit 及时释放。

---

## 5. T2（AUD-002）：5000 用户真实进程批次与 spool —— **PASS**

方法：真实 node 进程 + mock 面板 + 5000 个随机 TEST-ONLY UUID；5000 条真实 WS+VLESS TCP 会话经本地 echo 源产生上下行各 100 B；`PushInterval=20s→15s` 窗口内一次排空；spool 指向临时文件（日志 `t2-aud002.log`）。

| 阶段 | 观测 | 期望 | 结果 |
|---|---|---|---|
| Phase 1 健康面板 | 5000 会话全部成功（`ok=5000 fail=0`）；**10 次 `/push`**；10 个请求体覆盖 **5000 个唯一 uid**；spool 文件不存在（已清空删除） | 10 批一次排空 | **PASS** |
| Phase 2 全 429 | 新增流量后该 pass **仅 +1 次 `/push`**（首个可重试失败即停）；spool 内容 `10:not_sent`（10 批全部保留、状态 not_sent、带退避） | 1 请求、NotSent 保留 | **PASS** |
| Phase 3 恢复 | 移除 429 后 **+10 次 `/push`**，spool 文件删除 | 保留的 10 批继续发送 | **PASS** |

- 复核：mock `requests.log` 中确有且仅有 **1 条** `POST /api/v1/server/UniProxy/push 429`（harness 打印用的正则少了双空格，显示 0，属展示问题；直接复核为 1）。
- 结论：8 批硬上限导致 >4000 用户积压的问题在**真实进程 + 真实数据面**下修复；spool 不随窗口增长，429 时失败请求不放大。

---

## 6. T3（AUD-003）：4096 唯一域名 + DNS 阻塞（隔离 netns） —— **PASS**

隔离方案：`unshare -nm` 新建 **net+mount namespace**；`lo` up；`mount --bind` 临时 `resolv.conf`（`nameserver 127.0.0.1, timeout:1 attempts:1`）仅在本命名空间生效；临时 UDP DNS 先丢弃查询，后经 flag 切换为应答 `A=127.0.0.1`。**未对宿主机 53 端口、iptables、resolv.conf 做任何全局修改**（事后复核见 §11）。

| 指标 | 值 | 说明 |
|---|---|---|
| 风暴规模 | 4096 个唯一域名，`issued=4096 closed=4096 errors=0` | 1024 并发 WS+VLESS |
| 节点线程基线 | **34**（main + 32 workers + 1 早期按需线程） | `/proc/<pid>/status Threads` |
| 峰值线程 | **104**（Δ=+70） | 64 个解析许可 + 少量辅助线程；远低于未修复时最多 +512 |
| DNS 查询/超时 | 查询 **2816** 次；`DNS lookup timeout` 3822 次 | 64 并发、1 s 解析超时 |
| 风暴后 12 s | 线程回落 **39** | blocking 线程空闲回收 |
| 取消后许可释放 | DNS 切换应答后 `release-check.t3.test` 经节点解析→连接→echo：`T3_RELEASE echo_bytes=27 ok=True` | 无许可泄漏，blocking 池未被拖垮 |

- harness 说明：首轮因节点/客户端继承 `ulimit -n 1024` 出现 EMFILE（accept 失败），提升到 65536 后复跑全通过；第二轮脚本在打印 `T3_HARNESS_PASS` 后因 cleanup 中的 `kill 0` 误发进程组信号以 143 退出（进程/命名空间均已清理，结果不受影响）。
- 结论：Semaphore(64) 真正封顶 OS 解析线程；取消后许可按设计释放；隔离环境可复现（脚本见 `harness-scripts.log`）。

---

## 7. AUD-018 方案 A：TlsSessionResumption 语义 —— **PASS**（含 s_client 工具限制说明）

真实 TLS 监听（`cert_mode=file`，自签 RSA-2048/CN=example.com），`openssl s_client` 对同一监听复连；`false`/`true` 两套 Runtime 配置。

| 配置 | 协议/方法 | New | Reused | 结论 |
|---|---|---:|---:|---|
| `TlsSessionResumption=false` | TLS1.2 `-reconnect` | **6** | **0** | 1.2 session-id 恢复已关闭 |
| `false` | TLS1.3 `-reconnect` | **6** | **0** | 1.3 ticket 关闭 |
| `false` | TLS1.2 / TLS1.3 `-sess_out` | — | sink 文件 **未生成** | 无可恢复会话 |
| `true` | TLS1.2 `-reconnect` | 1 | **5** | 1.2 恢复开启 |
| `true` | TLS1.2 `-sess_out/-sess_in` | — | **Reused, TLSv1.2** | 同上 |
| `true` | TLS1.3 `-sess_out/-sess_in` | — | **Reused, TLSv1.3** | 1.3 ticket 恢复开启 |
| `true` | TLS1.3 `-reconnect` | 6 | 0 | **OpenSSL s_client 对 TLS1.3 `-reconnect` 不复用会话（工具限制）**；`sess_in` 已证明服务端可用 |

日志：`aud018-schemeA.log`、`aud018-sess-supplement.log`。结论：方案 A 实现正确——开关 false 时 **TLS1.2 session-id 与 TLS1.3 ticket 同时关闭**，true 时两者均可用；单元测试 `session_resumption_switch_controls_tls12_session_storage` 亦随全量 222 通过。

---

## 8. AUD-024：证书周期读取/解析在 blocking 线程 —— **PASS**

方法：`CertReloadIntervalSecs=1` + 自签证书；`strace -f -tt -e trace=openat -p <pid>` 抓 8 s（24 次 cert/key open）；用线程 `starttime`（`/proc/<pid>/task/<tid>/stat` 第 22 字段）区分启动线程与 `spawn_blocking` 按需线程。

| 证据 | 值 |
|---|---|
| 启动线程簇 | **33**（main + 32 tokio workers，starttime 相同=min+0/1 ticks） |
| 证书 open 的线程 | 1 个：start_delta = **8 ticks（~80 ms）**，晚于全部 worker → **blocking-on-demand** |
| 证书 open 次数 | 24（每秒 cert+key 读取，符合 1 s reload 周期） |
| 线程名 | `tokio-rt-worker`（tokio 默认所有线程同名，故用 starttime 判定） |

结论：周期性 `fs::read`/X.509 解析确实在 `spawn_blocking` 线程执行，async worker 未承担证书 IO。日志：`aud024-strace-run3.log`（首轮阈值误判记录在 `aud024-strace.log`，方法修正后通过）。

---

## 9. AUD-019：加密泵 flush 阈值（L2 A/B） —— **PASS（无吞吐回退证据；syscall 收益由单测证明）**

- 单元测试 `pump_coalesces_two_full_frames_into_one_write` 在 Linux 随 12 个 proto lib 测试通过：16 KiB 明文（两帧 16426 B）→ **恰好 1 次 `poll_write`**。
- L2 A/B：baseline 与 patched 各 **5 轮**，交错执行（B/P/B/P…），1 MiB 载荷、5 轮内部中位；同机同构建配置。

| 指标（5 轮） | baseline 中位（区间） | patched 中位（区间） | 中位差 | 标准差（base/patch） |
|---|---:|---:|---:|---:|
| W7 握手 | 881.6 µs (830–1361) | 1008.7 µs (796–1236) | +14.4%（区间重叠，未改路径无归因） | — |
| W9 单会话 1 MiB | 3.10 ms (2.23–3.62) / 323 MiB/s | 3.16 ms (2.87–3.61) / 317 MiB/s | **+1.9% / −2.0%** | 0.46 / 0.31 ms |
| W10 1 worker | 26.94 ms (25.8–31.6) | 26.03 ms (23.5–27.9) | −3.4% | — |
| W10 2 workers | 13.45 ms (13.1–15.1) | 14.93 ms (12.8–18.0) | +11.0% | — |
| W10 4 workers | 7.10 ms (6.67–8.01) | 7.03 ms (6.58–7.42) | −1.0% | — |
| W10 8 workers | **3.10 ms (2.54–4.33) / 2580 MiB/s** | **3.18 ms (2.50–3.99) / 2513 MiB/s** | **+2.6% / −2.6%** | 0.63 / 0.52 ms |

- **结论：无一致回退**；中位差 −3.4%~+14.4%，但轮间区间高度重叠（8-worker 单侧波动达 ±30%），W7（补丁不影响握手）同样 +14% → 噪声主导。sops 为 E5-2690 v4 老平台，绝对值约为 Windows i9 的 1/5，仅同机 A/B 有意义。
- `strace -c -e write,writev`：baseline 40 次 / patched 65 次，但 L2 数据面是**进程内 DuplexStream（无 socket syscall）**，计数只反映 stdout 打印，不能作为 flush 收益度量；生产 socket 级差异需 L3 基准，未在本轮范围。flush 合并收益已由计数 `poll_write` 单测直接证明。

---

## 10. 失败 / 未验证 / 阻塞 / 残余风险

- **产品失败：0。阻塞：0。**
- **未验证：0（A–H 均有本机结论）**。范围外/既有已知项：
  - `xhttp_loopback_smoke.sh` 默认 UDP 模式为 2026-11-30 记录的已知 No-Go（`unsupported VLESS address type 0`），按任务只跑 `SKIP_UDP=1` 三模式，**不重复计为新失败**。
  - `e2e_acme_real.sh`、`cloudflare_fallback_e2e.sh` 需真实 Let's Encrypt/Cloudflare 凭据与网络，未运行（不在本轮清单）。
  - 生产规模（>5000 用户/窗口）与真实面板压测未做；T2 为本地 mock 真实进程 5000 用户。
- **残余风险**：
  1. AUD-001 的 250 ms 关闭窗口作用于所有 `serve` Err（含认证后错误），e2e 仅验证非法头路径；长响应尾部场景建议观察。
  2. AUD-002 健康面板单轮请求数随 backlog 线性（deadline 约束），极端积压需产品定级。
  3. AUD-007 强落盘屏障仅在配置 `TrafficSpoolPath` 时生效；快照克隆仍在锁内（已记录）。
  4. AUD-028 上界为“拒绝面”，现网配置升级前需核对（产品已确认数值，需运维核对）。
  5. AUD-018 方案 A 已实施；若产品后续倾向“保留 1.2 恢复”，需回退此改动（语义决策已转向 A）。
  6. sops 为共享老平台（7 GiB RAM、load 0.9–2.3），L2 绝对值不可与生产/Windows 比较。

---

## 11. 清理记录（sops）

| 项 | 结果 |
|---|---|
| 独立目录 | `/opt/v2node-rust-acceptance-2026-12-06/`（含 patched/baseline 与两个 tar）已删除 |
| 临时目录 | 今日创建的 `/tmp/v2node-e2e*`、`t1/t2/t3*`、`aud018/024`、`l2strace`、`interop`、`xhttp-*` 全部删除；仅保留 **2026-11-30 既有的** `v2node-capability-e2e/`、`v2node-capability-src.tar.gz`（非本轮产物，未触碰） |
| 进程 | `v2node-rust`、`mock_panel.py`、`t3_dns.py`、`t3_client.py` 无残留 |
| 网络状态 | `lo` 无 `198.18.*` 别名；`iptables -S OUTPUT` 无 198.18 规则；20001–20035/28080–28090 等测试端口空闲；netns 随 `unshare` 退出销毁 |
| 宿主机 resolv.conf | 仍为 `nameserver 127.0.0.53`（未被 bind mount 影响） |
| 无关服务 | `weed` pid **64619** 仍在，9 个监听端口（含 8080/18080）与开工前一致，未被影响 |

（一次性失误：首条清理命令用 `pkill -f` 误杀了承载命令的 ssh shell，随后改用精确进程检查并完成清理；未影响任何服务。）

---

## 12. 复现命令

```bash
# 同步（Windows）
tar --exclude=.git --exclude=target --exclude='*.tar.gz' -czf v2node-src.tar.gz .
git archive --format=tar.gz -o v2node-baseline.tar.gz 69f1a4e
scp v2node-src.tar.gz v2node-baseline.tar.gz sops:/opt/v2node-rust-acceptance-2026-12-06/
# 远端解包后（仅测试脚本）：find tests script -name '*.sh' -o -name '*.py' | xargs sed -i 's/\r$//'

# 质量门禁
source $HOME/.cargo/env && cd patched
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo build --workspace --all-targets && cargo build --release --workspace

# e2e（Xray 26.11.9；PANEL=28080 避开 weed）
export BIN=$PWD/target/debug XRAY=/opt/xray-test/xray
PANEL=28080 bash tests/e2e.sh
bash tests/e2e_tls.sh; bash tests/e2e_limits.sh; bash tests/e2e_config.sh
bash tests/e2e_report.sh; bash tests/e2e_encryption.sh; bash tests/e2e_acme.sh
bash tests/xhttp_gateway_e2e.sh; bash tests/xhttp_two_user.sh; bash tests/xhttp_scale.sh
bash tests/interop_xray.sh; bash tests/xhttp_real_ip.sh
MODE=packet-up SKIP_UDP=1 bash tests/xhttp_loopback_smoke.sh
MODE=stream-up SKIP_UDP=1 bash tests/xhttp_loopback_smoke.sh
MODE=stream-one SKIP_UDP=1 bash tests/xhttp_loopback_smoke.sh
bash tests/e2e_resilience.sh   # root；自带 lo 别名/iptables 清理

# T1/T2/T3/AUD-018/AUD-024 临时 harness（完整脚本见 harness-scripts.log）
bash t1_harness.sh
bash t2_harness.sh
unshare -nm bash t3_harness.sh          # 隔离 netns；须 ulimit -n 65536
bash aud018_harness.sh                  # 补 sess_in 见 aud018-sess-supplement.log
bash aud024_harness.sh                  # strace + 线程 starttime 判定

# AUD-019 L2 A/B
(cd baseline && cargo build --release --example bench_l2_pump)
(cd patched  && cargo build --release --example bench_l2_pump)
for i in 1 2 3 4 5; do baseline/target/release/examples/bench_l2_pump; patched/target/release/examples/bench_l2_pump; done
```

---

## 13. 证据日志索引（`docs/test-evidence/linux-2026-12-06/`，已脱敏）

| 文件 | 内容 |
|---|---|
| `gates-fmt-clippy.log` / `gates-test.log` / `gates-build-debug.log` / `gates-build-release.log` | 质量门禁与构建（222/0/1） |
| `e2e-main.log` / `e2e-core.log` / `e2e-acme.log` / `e2e-xhttp-interop.log` / `e2e-xhttp-smoke.log` | 14 个 e2e 通过记录 |
| `e2e-resilience.log`（run1 计时异常）/ `e2e-resilience-run2.log` / `e2e-resilience-run3.log` | resilience 三轮（549/565 ms 通过） |
| `t1-aud001.log` | T1：251.7 ms 关闭、无残留连接 |
| `t2-aud002.log` | T2：10 / +1 / +10 推送、spool 10:not_sent→删除 |
| `t3-aud003.log` / `t3-aud003-run2.log` | T3：4096 风暴、峰值 104 线程、2816 DNS 查询、release-check |
| `aud018-schemeA.log` / `aud018-sess-supplement.log` | AUD-018 false/true × TLS1.2/1.3 复用证据 |
| `aud024-strace-run3.log`（+ `aud024-strace.log`） | AUD-024 证书 IO 在按需 blocking 线程 |
| `aud019-l2-ab.log` / `aud019-baseline-build.log` / `aud019-patched-build.log` | AUD-019 L2 5+5 轮 A/B 与构建 |
| `harness-scripts.log` | T1/T2/T3/AUD-018/AUD-024 临时 harness 全文（复现用） |

---

*报告生成：2026-12-06，sops Linux 构建机验收；未修改生产代码/测试/既有报告，未 commit/push；测试夹具与远端目录已清理，日志无 UUID/Token/密码。*
