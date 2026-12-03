# Round2 Linux e2e evidence (build-host)

- Date: 2026-12-04
- Source: working tree (HEAD `c5925a4` + uncommitted round2 fixes), packaged without `.git`/`target`
- Source archive SHA-256: `4bd7ea8af523aa54e8be8182c50250f30d3251b56531cfc97860a29eb70b553b`
- Remote archive SHA-256: same value
- Host: build-host, x86_64 Linux, 32 vCPU; rustc/cargo 1.100.1; Python 3.14.4; Xray 26.11.9
- Build: `cargo build --workspace` (debug) exit 0; `v2node-rust --version` = `0.2.3-rc1`
- All scripts are repository files; `BIN=/opt/v2node-round2/target/debug`

## Commands (representative)

```bash
cd /opt/v2node-round2
export BIN=/opt/v2node-round2/target/debug
PANEL=28080 bash tests/e2e.sh
bash tests/e2e_tls.sh
bash tests/e2e_limits.sh
bash tests/e2e_config.sh
bash tests/e2e_report.sh
bash tests/e2e_encryption.sh
bash tests/e2e_acme.sh
XRAY=/opt/xray-test/xray bash tests/xhttp_gateway_e2e.sh
XRAY=/opt/xray-test/xray bash tests/xhttp_two_user.sh
XRAY=/opt/xray-test/xray bash tests/xhttp_scale.sh
XRAY=/opt/xray-test/xray bash tests/interop_xray.sh
XRAY=/opt/xray-test/xray bash tests/xhttp_real_ip.sh
MODE=packet-up SKIP_UDP=1 bash tests/xhttp_loopback_smoke.sh
MODE=stream-up SKIP_UDP=1 bash tests/xhttp_loopback_smoke.sh
MODE=stream-one SKIP_UDP=1 bash tests/xhttp_loopback_smoke.sh
bash tests/e2e_resilience.sh
runuser -u nobody -- env HOME=/tmp PATH=/usr/local/bin:/usr/bin:/bin \
  BIN=/opt/v2node-round2/target/debug bash tests/e2e_resilience.sh
```

## 12 regular e2e scripts

| Script | Result |
|---|---|
| `tests/e2e.sh` (`PANEL=28080`) | rc=0, `E2E_PASS requests=20 reports=4` |
| `tests/e2e_tls.sh` | rc=0, `TLS_E2E_PASS requests=36` |
| `tests/e2e_limits.sh` | rc=0, `LIMITS_E2E_PASS elapsed_ms=1101 reports=4` |
| `tests/e2e_config.sh` | rc=0, `CONFIG_E2E_PASS log2=100` |
| `tests/e2e_report.sh` | rc=0, `REPORT_E2E_PASS total=36000 pushes=3 alive=7` |
| `tests/e2e_encryption.sh` | rc=0, `ENC_E2E_PASS` |
| `tests/e2e_acme.sh` | rc=0, `ACME_E2E_PASS http_cert=2063 dns_cert=2067 cf_calls=3` |
| `tests/xhttp_gateway_e2e.sh` | rc=0, `XHTTP_GATEWAY_PASS` |
| `tests/xhttp_two_user.sh` | rc=0, `XHTTP_TWO_USER_PASS mode=packet-up` |
| `tests/xhttp_scale.sh` | rc=0, `XHTTP_SCALE_PASS levels=100 1000 5000 restart=0 rust_restart=0 batch=0` |
| `tests/interop_xray.sh` | rc=0, `INTEROP_ALL_PASS` |
| `tests/xhttp_real_ip.sh` | rc=0, `XHTTP_REAL_IP_FAIL_CLOSED_OK` + `XHTTP_REAL_IP_PASS mode=stream-up tls=0` |

No panic markers in the captured script logs. `REAL_IP_FAIL_CLOSED_OK` is an expected negative-security assertion.

## XHTTP loopback

| Run | Result |
|---|---|
| default (`SKIP_UDP=0`) | rc=1, UDP echo timeout; node log `unsupported VLESS address type 0`; known XUDP/mux No-Go |
| `MODE=packet-up SKIP_UDP=1` | rc=0, `XHTTP_LOOPBACK_SMOKE_PASS` |
| `MODE=stream-up SKIP_UDP=1` | rc=0, `XHTTP_LOOPBACK_SMOKE_PASS` |
| `MODE=stream-one SKIP_UDP=1` | rc=0, `XHTTP_LOOPBACK_SMOKE_PASS` |

The default UDP failure is pre-existing; round1 reproduced it on clean `c5925a4` and `docs/benchmark-results/2026-11-30-xhttp-loopback-poc.md` records the No-Go.

## `tests/e2e_resilience.sh`

### Official run as root (repository script, unmodified)

- Exit code: **1**; reached the DNS section after the first three sections passed.
- 429: `requests.log` has **4** `UniProxy/push` requests (script bound `<=8`), one `keeping it for retry` + `retry_in_secs` log, no "outcome is unknown; dropping the batch".
- SIGTERM: node log `shutdown signal received` -> `node runtime stopped` = **1.828 s** (script bound: DrainTimeoutSecs 4 + 3 = 7 s).
- WS half-close: origin `tail.hex` contains `TAIL-1234TAIL-5678-MORE` (hex match yes).
- DNS: `RESILIENCE_E2E_FAIL: DNS race connection failed (blackhole first address + usable second)`.

Root cause of DNS failure (test fixture bug):

```text
echo "198.18.1.1 127.0.0.1 $DNS_NAME # $HOSTS_TAG" >> /etc/hosts
```

`/etc/hosts` treats `198.18.1.1` as the address and `127.0.0.1` + `$DNS_NAME` as aliases. Controlled check with the same line: `getent ahosts dns-race-e2e.test` and `socket.getaddrinfo(...)` both return **only 198.18.1.1**. The script therefore dials the blackhole only; it never has a usable second address. `/etc/hosts` was restored (`HOSTS_CLEAN`) by the trap.

### Diagnostic rerun (temporary copy outside the repository; not a deliverable)

A temporary copy replaced the single hosts line with two lines (`198.18.1.1 $DNS_NAME` then `127.0.0.1 $DNS_NAME`) to check whether the product can complete the scenario:

- Exit code 0; `RESILIENCE_E2E_DNS_PASS elapsed_ms=239`; `RESILIENCE_E2E_PASS`.
- However, a separate controlled check showed `getaddrinfo` ordered the two-line result as `127.0.0.1` first, then `198.18.1.1`. The 239 ms elapsed is below the 300 ms Happy Eyeballs stagger, so this diagnostic did **not** prove blackhole-first failover; it only proved DNS resolution + loopback connect.
- Conclusion: the DNS-race e2e is **invalid as written**, and even the two-line fix needs an address order that returns the blackhole first (or a controlled resolver) plus an assertion that the first attempt was actually blackholed. Product failover remains covered only by `connect_happy_fails_over_within_one_budget` (refused first address) and `interleave_prefers_first_family_and_alternates` unit tests.

### Non-root run

- `runuser -u nobody` with the same script: exit 0.
- Output contains `RESILIENCE_E2E_SKIP: dns-race (requires root and a writable /etc/hosts)`, no `RESILIENCE_E2E_DNS_PASS`, and then the overall `RESILIENCE_E2E_PASS`.
- It does not fake a DNS PASS line, but the final overall PASS while DNS was skipped is a false-positive signal under the task's "no fake PASS" criterion. It needs a dedicated exit code or a `PASS_WITH_SKIP` summary.

## Linux cargo test

- `cargo test --workspace` on build-host: **207 passed / 0 failed / 1 ignored**.
- Windows was 205; Linux adds two `cfg(unix)` tests:
  - `node::tests::spool_files_are_private_and_leave_no_temp_file` (new)
  - `tls::tests::existing_private_key_permissions_are_corrected` (pre-existing)
- The implementation claim of "Linux 另有 1 个 cfg(unix) 测试" is accurate only if it means one *new* cfg(unix) test; the total difference is 2.

## Hygiene notes

- `/etc/hosts` was clean after all runs; no `v2node`/`dns-race`/`acme-test` entries.
- On the official resilience failure, `fail()` prints raw `node.log`, which was observed to contain a batch UUID. The new script's own UUID/payload is not printed on success, but the failure dump is not UUID-free.
- Remote test directories and logs are removed after evidence collection.
